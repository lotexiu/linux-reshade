//! A parte pura do observador de profundidade (sem Vulkan): estatísticas por imagem de profundidade num quadro e
//! a escolha da candidata. Testada sem GPU.
//!
//! A heurística de escolha segue a do add-on de profundidade do ReShade (descarta as sem desenhos, as de proporção
//! diferente da tela e as multiamostradas; entre as que sobram, a de mais vértices, ou de mais chamadas quando há
//! muitos desenhos indiretos), com uma diferença: aqui os dados vêm de passes de renderização completos, com o que
//! cada passe faz com a profundidade ao começar e ao terminar.

use std::collections::HashMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LoadOp {
    #[default]
    Load,
    Clear,
    DontCare,
    None,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum StoreOp {
    #[default]
    Store,
    DontCare,
    None,
}

/// O sentido em que se veem, na imagem como ela fica guardada (linha 0 em cima), os triângulos que o descarte por face deixa passar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Winding {
    Clockwise,
    CounterClockwise,
}

/// O sentido visível, pelo que o jogo declara: `front` é o `VkFrontFace` (0 = a frente é a anti-horária, 1 = a horária) e `cull` o
/// `VkCullModeFlags` (1 = descarta a frente, 2 = descarta o verso). Só dá para saber quando uma face, e só uma, é descartada.
pub fn visible_winding(front: Option<i32>, cull: Option<u32>) -> Option<Winding> {
    use Winding::{Clockwise, CounterClockwise};
    match (front?, cull?) {
        (0, 2) | (1, 1) => Some(CounterClockwise),
        (1, 2) | (0, 1) => Some(Clockwise),
        _ => None,
    }
}

/// O voto máximo de um quadro, e o quanto é preciso somar para decidir a orientação de uma imagem.
const DECISIVE: i32 = 8;
/// Teto da soma: uma orientação já firme só muda depois de vários quadros seguidos do outro lado.
const FIRM: i32 = 8 * DECISIVE;

/// Num jogo da Unity, o que um quadro diz da orientação de uma imagem: positivo = guardada de cabeça para baixo, negativo = de pé, 0 = nada.
/// A Unity modela tudo com a frente no sentido horário e, quando desenha numa textura em vez de direto na tela, espelha a projeção: a cena
/// fica guardada de cabeça para baixo e o sentido visível se inverte. O mesmo jogo tem telas dos dois jeitos (o ATLYSS desenha a seleção de
/// personagem direto na tela e o resto em textura), e por isso uma definição fixa no preset nunca serve para todas.
pub fn unity_vote(clockwise: u32, counter_clockwise: u32) -> i32 {
    let (cw, ccw) = (i64::from(clockwise), i64::from(counter_clockwise));
    // Três quartos: há sempre alguma peça espelhada ou desenhada pelo avesso.
    if cw.max(ccw) * 4 < (cw + ccw) * 3 {
        return 0;
    }
    (ccw - cw).clamp(i64::from(-DECISIVE), i64::from(DECISIVE)) as i32
}

/// A orientação de cada imagem de profundidade (`true` = guardada de cabeça para baixo), pela soma dos votos dos quadros. Uma cena cheia
/// decide no primeiro quadro; uma tela de carregamento, com meia dúzia de objetos, em poucos.
#[derive(Debug, Default)]
pub struct Orientations {
    votes: HashMap<u64, (i32, Option<bool>)>,
    /// A da última imagem que os efeitos usaram: uma imagem nova começa com ela, e a troca de cena não pisca enquanto os votos não chegam.
    last: Option<bool>,
}

impl Orientations {
    /// Anota o voto de um quadro.
    pub fn note(&mut self, image: u64, vote: i32) {
        if vote == 0 {
            return;
        }
        let (sum, known) = self.votes.entry(image).or_default();
        *sum = (*sum + vote).clamp(-FIRM, FIRM);
        if sum.abs() >= DECISIVE {
            *known = Some(*sum > 0);
        }
    }

    /// Os efeitos usam esta imagem.
    pub fn used(&mut self, image: u64) {
        self.last = self.of(image);
    }

    pub fn of(&self, image: u64) -> Option<bool> {
        self.votes.get(&image).and_then(|(_, upside_down)| *upside_down).or(self.last)
    }

    pub fn forget(&mut self, image: u64) {
        self.votes.remove(&image);
    }
}

/// A cópia da profundidade deve sair espelhada na vertical? Só quando se sabe como a imagem está guardada e como os efeitos a esperam (a
/// definição `RESHADE_DEPTH_INPUT_IS_UPSIDE_DOWN` com que foram compilados), e os dois discordam.
pub fn flip_needed(stored_upside_down: Option<bool>, effects_expect_upside_down: Option<bool>) -> bool {
    matches!((stored_upside_down, effects_expect_upside_down), (Some(stored), Some(expected)) if stored != expected)
}

/// O que se sabe de uma imagem de profundidade desde a criação.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ImageInfo {
    pub width: u32,
    pub height: u32,
    /// `VkFormat` como número.
    pub format: i32,
    pub samples: u32,
    /// A imagem pode ser amostrada por um shader (uso `SAMPLED`, original ou acrescentado pela layer).
    pub sampled: bool,
    /// Uso ORIGINAL pedido pelo jogo (antes do acréscimo da layer): entra na assinatura.
    pub usage: u32,
    pub mip_levels: u32,
    pub array_layers: u32,
}

impl ImageInfo {
    /// A assinatura da candidata (ocorrência 1; quem publica numera as idênticas).
    pub fn signature(&self) -> ipc::DepthSignature {
        ipc::DepthSignature { width: self.width, height: self.height, format: self.format, samples: self.samples, usage: self.usage, mip_levels: self.mip_levels, array_layers: self.array_layers, occurrence: 1 }
    }
}

/// Um anexo de cor de um passe (o grafo cor↔profundidade da fase 5 começa aqui): formato, o que o
/// passe faz com ele e se ele é a imagem do swapchain (a cor vai direto à tela).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ColorAttachment {
    /// `VkFormat` como número (0 = não sei).
    pub format: i32,
    pub load: LoadOp,
    pub store: StoreOp,
    pub to_screen: bool,
    /// Anexo de resolve (MSAA resolvido neste anexo), quando a renderização dinâmica o declara.
    pub resolve: bool,
    /// A imagem do anexo (0 = não sei): diz se dois passes pintam no mesmo lugar.
    pub image: u64,
}

/// De onde veio o viewport registrado num passe.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ViewportSource {
    #[default]
    Unknown,
    /// `vkCmdSetViewport`/`vkCmdSetViewportWithCount` (estado dinâmico).
    Dynamic,
    /// `pViewportState` na criação do pipeline (estado fixo).
    Pipeline,
}

/// O viewport de um passe: origem, tamanho (altura negativa = flip, o sinal clássico de engine
/// vinda de D3D) e quantas vezes mudou dentro do passe (atlas de sombras muda por cascata).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct ViewportInfo {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
    pub source: ViewportSource,
    pub changes: u32,
}

impl ViewportInfo {
    pub fn known(&self) -> bool {
        self.source != ViewportSource::Unknown
    }
}

/// Como uma limpeza da profundidade aconteceu.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ClearKind {
    /// `loadOp=CLEAR` ao começar o passe (clássico ou dinâmico).
    #[default]
    LoadClear,
    /// `loadOp=DONT_CARE`/`NONE`: recomeço sem limpar (o conteúdo anterior é descartado).
    Restart,
    /// `vkCmdClearAttachments` dentro de um passe.
    Attachments,
    /// `vkCmdClearDepthStencilImage` fora de passe.
    DepthStencilImage,
}

/// Uma limpeza (ou recomeço) de uma imagem de profundidade, como evento certo: o que limpou, qual
/// aspecto (profundidade, estêncil ou os dois), qual retângulo/camadas e se foi parcial. Só
/// estêncil e parcial NÃO apagam a cena — registrar como limpeza comum era o D10.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct ClearRecord {
    pub image: u64,
    pub kind: ClearKind,
    pub depth: bool,
    pub stencil: bool,
    /// Retângulo limpo `(x, y, largura, altura)`; `(0,0,0,0)` = imagem/sub-recurso inteiro ou não sei.
    pub rect: (i32, i32, u32, u32),
    pub base_layer: u32,
    pub layer_count: u32,
    /// Parcial: o retângulo não cobre a área/imagem inteira, ou é só uma parte das camadas.
    pub partial: bool,
    /// Desenhos na imagem desde a limpeza anterior (preenchido na atribuição por submissão).
    pub draws_before: u32,
    /// Dá para copiar a profundidade antes dela (fora de passe, ou passe dinâmico partível).
    pub splittable: bool,
    /// Ordem dentro do command buffer (passes e limpezas na mesma sequência).
    pub seq: u32,
    /// Entra no conjunto que a regra atual de limpeza enxerga (o mesmo de antes da fase 4:
    /// recomeço dinâmico, `vkCmdClearAttachments` e `vkCmdClearDepthStencilImage`; a limpeza
    /// clássica por `loadOp` é registrada mas ainda não decide — decisão nova é a fase 5).
    pub counted: bool,
}

impl ClearRecord {
    /// Apaga a profundidade da cena? Só profundidade (não só estêncil) e não parcial.
    pub fn erases_scene(&self) -> bool {
        self.depth && !self.partial
    }
}

/// Uma transferência de imagem gravada (blit/copy/resolve/limpeza de cor) com os offsets da
/// primeira região: é onde um flip mora quando a cor não vai direto ao swapchain.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct TransferRecord {
    /// `blit`, `copy`, `resolve` ou `clear_color`.
    pub kind: &'static str,
    pub src: u64,
    pub dst: u64,
    pub src_offset: (i32, i32),
    pub dst_offset: (i32, i32),
    pub extent: (i32, i32),
    pub regions: u32,
    /// A região inverte o Y (offset final menor que o inicial num dos lados).
    pub flip_y: bool,
    pub src_is_depth: bool,
    pub dst_is_depth: bool,
    pub dst_to_screen: bool,
}

/// Um passe de renderização gravado que usa uma imagem de profundidade.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct PassRecord {
    pub image: u64,
    pub draws: u32,
    pub vertices: u64,
    /// Desenhos indiretos e execuções de command buffers secundários (não dá para contar os vértices).
    pub indirect: u32,
    pub load: LoadOp,
    pub store: StoreOp,
    /// Valor de limpeza da profundidade, se o passe a limpa.
    pub clear_depth: Option<f32>,
    pub area: (u32, u32),
    /// Desenhos feitos com comparação de profundidade "maior" (profundidade invertida) e "menor".
    pub greater: u32,
    pub less: u32,
    /// Desenhos cujos triângulos visíveis são horários e anti-horários (ver `visible_winding`).
    pub clockwise: u32,
    pub counter_clockwise: u32,
    /// O layout em que a imagem fica quando o passe termina (`VkImageLayout` como número; 0 = não sei).
    pub end_layout: i32,
    /// `render_area.offset`: onde o passe desenha dentro da imagem (atlas, viewport deslocado).
    pub area_offset: (i32, i32),
    /// Anexos de cor do passe (até 4; `color_count` diz quantos valem, `colors_truncated` se havia mais).
    pub colors: [ColorAttachment; 4],
    pub color_count: u8,
    pub colors_truncated: bool,
    /// O viewport do passe (último conhecido ao fim dele).
    pub viewport: ViewportInfo,
    /// Ordem dentro do command buffer (fim do passe).
    pub seq: u32,
}

/// Totais de uma imagem de profundidade num quadro.
#[derive(Debug, Clone, PartialEq, Default)]
struct Aggregate {
    draws: u32,
    vertices: u64,
    indirect: u32,
    passes: u32,
    /// Posição (dentro do quadro) do primeiro e do último passe que a usou.
    first_pass: u32,
    last_pass: u32,
    last: PassRecord,
    greater: u32,
    less: u32,
    clockwise: u32,
    counter_clockwise: u32,
    /// O primeiro valor com que um passe limpou a profundidade neste quadro (0 = quase sempre profundidade invertida).
    first_clear: Option<f32>,
    /// Limpezas da imagem no quadro, por tipo (só as que apagam a cena contam em `scene_clears`).
    clears: u32,
    scene_clears: u32,
    partial_clears: u32,
    stencil_only_clears: u32,
}

/// Uma candidata a "profundidade da cena", como se publica para o app de controle.
#[derive(Debug, Clone, PartialEq)]
pub struct Candidate {
    /// A imagem (handle bruto do `VkImage`).
    pub image: u64,
    pub width: u32,
    pub height: u32,
    pub format: i32,
    pub samples: u32,
    pub draws: u32,
    pub vertices: u64,
    pub passes: u32,
    pub load: LoadOp,
    pub store: StoreOp,
    /// `Some(true)` se a maioria dos desenhos compara "maior" (profundidade invertida), `Some(false)` se "menor",
    /// `None` se não deu para saber.
    pub reversed: Option<bool>,
    /// Posição do último passe dentro do quadro (onde uma cópia deveria acontecer).
    pub last_pass: u32,
    /// Em uso pelos efeitos (um pedido da pessoa e a histerese podem trocar a que a heurística escolheu).
    pub chosen: bool,
    /// A que a heurística escolheu, antes de pedido e histerese.
    pub automatic: bool,
    /// Por que não serve, se não serve (MSAA, proporção...). Vazio: serve.
    pub unusable: Option<&'static str>,
    /// Dá para amostrar a imagem original (uso `SAMPLED`)? Sem isso só uma cópia serviria.
    pub sampled: bool,
    /// O layout em que a imagem ficou depois do último envio à fila (`VkImageLayout` como número; 0 = não sei).
    pub layout: i32,
    /// A assinatura versionada (com a ocorrência entre idênticas numerada na publicação).
    pub signature: ipc::DepthSignature,
    /// Sinais que já existem para a decisão da fase 5 (hoje só diagnóstico): votos de comparação,
    /// primeiro valor de limpeza, área/offset e viewport do último passe, anexos de cor dele.
    pub greater: u32,
    pub less: u32,
    /// Votos de orientação (ver `unity_vote`).
    pub clockwise: u32,
    pub counter_clockwise: u32,
    pub first_clear: Option<f32>,
    pub area: (u32, u32),
    pub area_offset: (i32, i32),
    pub viewport: ViewportInfo,
    pub colors: [ColorAttachment; 4],
    pub color_count: u8,
    /// Limpezas no quadro: total, as que apagam a cena, parciais e só-estêncil.
    pub clears: u32,
    pub scene_clears: u32,
    pub partial_clears: u32,
    pub stencil_only_clears: u32,
}

#[derive(Debug, Default)]
pub struct FrameStats {
    /// Resumo de cada passe por imagem, na ordem em que foram enviados (para entender o que o jogo faz na profundidade).
    pass_briefs: HashMap<u64, Vec<PassRecord>>,
    images: HashMap<u64, Aggregate>,
    infos: HashMap<u64, ImageInfo>,
    passes_seen: u32,
    /// Limpezas e transferências do quadro, na ordem de execução (atribuição por submissão).
    pub clears: Vec<ClearRecord>,
    pub transfers: Vec<TransferRecord>,
    /// Desenhos por imagem desde a última limpeza, vindos de command buffers já submetidos
    /// neste quadro (a parte entre command buffers do `draws_before`).
    pending_draws: HashMap<u64, u32>,
}

impl FrameStats {
    /// As limpezas de uma imagem que a regra automática enxerga, por execução (ver `ClearRecord::counted`).
    pub fn clear_events(&self, image: u64) -> Vec<ClearEvent> {
        self.clears.iter().filter(|e| e.image == image && e.counted).map(|e| ClearEvent { draws_before: e.draws_before, splittable: e.splittable, depth: e.depth, whole: !e.partial }).collect()
    }

    pub fn is_empty(&self) -> bool {
        self.images.is_empty()
    }

    /// Soma os passes de um command buffer enviado à fila, na ordem em que foram gravados.
    pub fn merge(&mut self, passes: &[PassRecord], infos: &HashMap<u64, ImageInfo>) {
        for p in passes {
            let Some(info) = infos.get(&p.image) else { continue };
            self.infos.insert(p.image, *info);
            let ordinal = self.passes_seen;
            self.passes_seen += 1;
            let briefs = self.pass_briefs.entry(p.image).or_default();
            if briefs.len() < 64 {
                briefs.push(*p);
            }
            let a = self.images.entry(p.image).or_insert_with(|| Aggregate { first_pass: ordinal, ..Aggregate::default() });
            a.draws += p.draws;
            a.vertices += p.vertices;
            a.indirect += p.indirect;
            a.passes += 1;
            a.last_pass = ordinal;
            a.last = *p;
            a.greater += p.greater;
            a.less += p.less;
            a.clockwise += p.clockwise;
            a.counter_clockwise += p.counter_clockwise;
            if a.first_clear.is_none() {
                a.first_clear = p.clear_depth;
            }
        }
    }

    /// Soma um command buffer EXECUTADO (submetido): passes, limpezas e transferências contam
    /// por submissão, não por gravação — um command buffer pré-gravado reusado 100 quadros conta
    /// 100 vezes, sem cópia viva extra. O `draws_before` de cada limpeza é o segmento dentro do
    /// command buffer (calculado na gravação) mais os desenhos de command buffers anteriores do
    /// quadro desde a última limpeza da imagem.
    pub fn merge_submitted(&mut self, passes: &[PassRecord], clears: &[ClearRecord], transfers: &[TransferRecord], infos: &HashMap<u64, ImageInfo>) {
        let mut clears: Vec<ClearRecord> = clears.to_vec();
        let mut first_of_image: std::collections::HashSet<u64> = std::collections::HashSet::new();
        for c in clears.iter_mut() {
            if first_of_image.insert(c.image) {
                c.draws_before += self.pending_draws.get(&c.image).copied().unwrap_or(0);
            }
        }
        // Intercala passes e limpezas pela ordem do command buffer.
        let mut events: Vec<(u32, bool, usize)> = passes.iter().enumerate().map(|(i, p)| (p.seq, false, i)).chain(clears.iter().enumerate().map(|(i, c)| (c.seq, true, i))).collect();
        events.sort_by_key(|e| e.0);
        for (_, is_clear, i) in events {
            if is_clear {
                self.merge_clears(&clears[i..=i], infos);
            } else {
                self.merge(&passes[i..=i], infos);
            }
        }
        self.merge_transfers(transfers);
        // O que sobra para o próximo command buffer: os desenhos de cada imagem que nenhuma limpeza apagou.
        for p in passes {
            *self.pending_draws.entry(p.image).or_insert(0) += p.draws;
        }
        for c in &clears {
            if let Some(pending) = self.pending_draws.get_mut(&c.image) {
                *pending = pending.saturating_sub(c.draws_before);
            }
        }
    }

    /// Soma as limpezas executadas de um command buffer enviado (na ordem da submissão).
    pub fn merge_clears(&mut self, clears: &[ClearRecord], infos: &HashMap<u64, ImageInfo>) {
        for c in clears {
            if self.clears.len() < 256 {
                self.clears.push(*c);
            }
            if let Some(info) = infos.get(&c.image) {
                self.infos.entry(c.image).or_insert(*info);
                let a = self.images.entry(c.image).or_default();
                a.clears += 1;
                if c.erases_scene() {
                    a.scene_clears += 1;
                }
                if c.partial {
                    a.partial_clears += 1;
                }
                if c.stencil && !c.depth {
                    a.stencil_only_clears += 1;
                }
            }
        }
    }

    /// Soma as transferências executadas de um command buffer enviado.
    pub fn merge_transfers(&mut self, transfers: &[TransferRecord]) {
        for t in transfers {
            if self.transfers.len() < 128 {
                self.transfers.push(*t);
            }
        }
    }

    /// Os passes que usaram a imagem neste quadro, em ordem.
    pub fn passes_of(&self, image: u64) -> &[PassRecord] {
        self.pass_briefs.get(&image).map_or(&[], Vec::as_slice)
    }

    /// As candidatas do quadro e qual foi escolhida para uma tela de `frame` (largura, altura).
    pub fn candidates(&self, frame: (u32, u32), layouts: &HashMap<u64, i32>) -> Vec<Candidate> {
        let mut out: Vec<(u64, Candidate)> = self
            .images
            .iter()
            .filter_map(|(image, a)| {
                let info = self.infos.get(image)?;
                let unusable = if a.draws == 0 || (a.vertices <= 3 && a.indirect == 0) {
                    Some("no draws")
                } else if info.samples > 1 && !info.sampled {
                    Some("MSAA without SAMPLED usage (reopen the game with the observation armed)")
                } else if !similar_aspect(info.width, info.height, frame.0, frame.1) {
                    Some("different aspect ratio than the screen")
                } else {
                    None
                };
                // A comparação dos pipelines manda; sem ela (pipelines que não declaram o teste, ou o declaram em estado
                // dinâmico), o valor de limpeza: 0 indica profundidade invertida, 1 a normal.
                let reversed = match (a.greater, a.less) {
                    (0, 0) => match a.first_clear {
                        Some(v) if v <= 0.01 => Some(true),
                        Some(v) if v >= 0.99 => Some(false),
                        _ => None,
                    },
                    (g, l) => Some(g > l),
                };
                Some((
                    *image,
                    Candidate {
                        image: *image,
                        width: info.width,
                        height: info.height,
                        format: info.format,
                        samples: info.samples,
                        draws: a.draws,
                        vertices: a.vertices,
                        passes: a.passes,
                        load: a.last.load,
                        store: a.last.store,
                        reversed,
                        last_pass: a.last_pass,
                        chosen: false,
                        automatic: false,
                        unusable,
                        sampled: info.sampled,
                        layout: layouts.get(image).copied().unwrap_or(0),
                        signature: info.signature(),
                        greater: a.greater,
                        less: a.less,
                        clockwise: a.clockwise,
                        counter_clockwise: a.counter_clockwise,
                        first_clear: a.first_clear,
                        area: a.last.area,
                        area_offset: a.last.area_offset,
                        viewport: a.last.viewport,
                        colors: a.last.colors,
                        color_count: a.last.color_count,
                        clears: a.clears,
                        scene_clears: a.scene_clears,
                        partial_clears: a.partial_clears,
                        stencil_only_clears: a.stencil_only_clears,
                    },
                ))
            })
            .collect();
        // Ordem estável: pela posição do primeiro passe (a mesma de um quadro para o outro).
        out.sort_by_key(|(image, _)| (self.images[image].first_pass, *image));
        // Assinaturas idênticas ganham ocorrência pela ordem do quadro (desempate documentado).
        let mut seen: HashMap<ipc::DepthSignature, u32> = HashMap::new();
        for (_, c) in out.iter_mut() {
            let n = seen.entry(c.signature.base()).or_insert(0);
            *n += 1;
            c.signature.occurrence = *n;
        }
        let mut best: Option<usize> = None;
        for (i, (image, c)) in out.iter().enumerate() {
            if c.unusable.is_some() {
                continue;
            }
            let better = match best {
                None => true,
                Some(b) => self.better(*image, out[b].0),
            };
            if better {
                best = Some(i);
            }
        }
        if let Some(b) = best {
            out[b].1.chosen = true;
            out[b].1.automatic = true;
        }
        out.into_iter().map(|(_, c)| c).collect()
    }

    /// `a` é melhor que `b`? Se algum dos dois tem muitos desenhos indiretos (os vértices deles não aparecem), compara
    /// chamadas; senão, vértices. O ReShade olha só para o candidato testado, e então o resultado depende da ordem;
    /// aqui a regra é simétrica.
    fn better(&self, a: u64, b: u64) -> bool {
        let (a, b) = (&self.images[&a], &self.images[&b]);
        let indirect_heavy = |x: &Aggregate| x.indirect >= x.draws / 3;
        if indirect_heavy(a) || indirect_heavy(b) { a.draws > b.draws } else { a.vertices > b.vertices }
    }
}

/// O motivo de "não serve" que impede mesmo de usar a imagem (não dá para amostrá-la nem copiá-la). Os outros (proporção diferente, sem
/// desenhos) só dizem que a heurística não a escolheria: a pessoa pode escolhê-la, sabendo que o resultado pode não ser o esperado.
pub fn is_blocking(unusable: &str) -> bool {
    unusable.starts_with("MSAA without SAMPLED")
}

/// A proporção da imagem se parece com a da tela? (A mesma regra do ReShade: razão largura/altura até 0,1 de
/// diferença e razões de tamanho entre 0,5 e 1,85.) Sem tamanho conhecido, aceita.
pub fn similar_aspect(width: u32, height: u32, frame_width: u32, frame_height: u32) -> bool {
    if width == 0 || height == 0 || frame_width == 0 || frame_height == 0 {
        return true;
    }
    let (w, h, fw, fh) = (width as f32, height as f32, frame_width as f32, frame_height as f32);
    let (w_ratio, h_ratio) = (fw / w, fh / h);
    ((fw / fh) - (w / h)).abs() <= 0.1 && (0.5..=1.85).contains(&w_ratio) && (0.5..=1.85).contains(&h_ratio)
}

/// Um passo da histerese da incumbente, chaveado por assinatura: devolve a assinatura em uso e o
/// novo estado `(incumbente, desafiante, quadros seguidos)`. Recriar a incumbente (handle novo,
/// mesma assinatura) não zera nada — quem chama só compara assinaturas.
pub fn sticky_step(
    state: (Option<ipc::DepthSignature>, Option<ipc::DepthSignature>, u32),
    winner: Option<ipc::DepthSignature>,
    incumbent_usable: bool,
    switch_frames: u32,
) -> (Option<ipc::DepthSignature>, (Option<ipc::DepthSignature>, Option<ipc::DepthSignature>, u32)) {
    let (incumbent, challenger, frames) = state;
    if incumbent.is_some() && incumbent != winner && incumbent_usable {
        let frames = if challenger == winner { frames + 1 } else { 1 };
        if frames >= switch_frames {
            (winner, (winner, None, 0))
        } else {
            (incumbent, (incumbent, winner, frames))
        }
    } else {
        (winner, (winner, None, 0))
    }
}

/// Uma limpeza (ou recomeço) da profundidade no quadro, na ordem da gravação, como a regra automática a vê.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClearEvent {
    /// Desenhos na imagem desde a limpeza anterior: o conteúdo que a limpeza vai apagar.
    pub draws_before: u32,
    /// Dá para copiar a profundidade antes dela (renderização dinâmica sem estruturas extras, ou fora de um passe).
    pub splittable: bool,
    /// Apaga a profundidade. Uma limpeza só de estêncil conta na sequência (e no número dela), mas a profundidade segue como estava.
    pub depth: bool,
    /// Pega a imagem toda, e não um retângulo dela.
    pub whole: bool,
}

/// Menos que isto depois da última limpeza não é uma cena: são os retângulos de tela cheia que o jogo desenha no fim do quadro.
const SECOND_SCENE_DRAWS: u32 = 8;

/// Depois de apagar a profundidade da cena escolhida, o jogo desenha outra coisa, com teste de profundidade, na mesma imagem de cor? Ela pode
/// ser a interface em 3D ou uma cena que esconde a primeira: quem diz é a tela que ela cobre (ver `coverage`). `total` = desenhos do quadro na
/// imagem de profundidade. Outra imagem de cor seria um espelho ou um mapa, que não está por cima de nada.
pub fn second_scene(events: &[ClearEvent], passes: &[PassRecord], total: u32) -> bool {
    let SceneDepth::Before(scene) = scene_depth(events) else { return false };
    let Some(erased) = events.iter().rposition(|e| e.depth && e.whole).filter(|index| index + 1 >= scene as usize) else { return false };
    if total.saturating_sub(events[..=erased].iter().map(|e| e.draws_before).sum()) < SECOND_SCENE_DRAWS {
        return false;
    }
    let colors = |p: &PassRecord| p.colors.map(|c| c.image);
    let (Some(first), Some(second)) = (passes.iter().max_by_key(|p| p.draws), passes.iter().rfind(|p| p.greater + p.less > 0)) else { return false };
    colors(second).iter().any(|image| *image != 0 && colors(first).contains(image))
}

/// O que as limpezas de um quadro dizem da profundidade da cena (a regra automática).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SceneDepth {
    /// Está na imagem até logo antes da limpeza N (de 1): copiar ali.
    Before(u32),
    /// Chega inteira ao fim do quadro: serve a imagem como o jogo a deixou, do quadro atual.
    Kept,
    /// Nenhuma limpeza delimita uma cena.
    Unknown,
}

/// Menos desenhos que isto não são uma cena.
const SCENE_DRAWS: u32 = 32;

/// A primeira limpeza que vem depois de uma parte relevante dos desenhos do quadro (1/8 da maior ou mais, e pelo menos `SCENE_DRAWS`), entre as
/// aceitas.
fn first_relevant(events: &[ClearEvent], accepted: impl Fn(usize) -> bool) -> Option<usize> {
    let threshold = (events.iter().enumerate().filter(|(i, _)| accepted(*i)).map(|(_, e)| e.draws_before).max()? / 8).max(SCENE_DRAWS);
    events.iter().enumerate().position(|(i, e)| accepted(i) && e.draws_before >= threshold)
}

/// Qual limpeza da profundidade delimita a cena, pelas limpezas do quadro.
pub fn scene_depth(events: &[ClearEvent]) -> SceneDepth {
    let before = |index: usize| u32::try_from(index + 1).map_or(SceneDepth::Unknown, SceneDepth::Before);
    // A cena é a PRIMEIRA limpeza que apaga uma parte relevante dos desenhos. A de mais desenhos não serve: depois da cena vêm outras
    // camadas, e o número de limpezas pequenas no meio varia muito de um quadro para o outro (no A Hat in Time, 16, 15 ou 39 por quadro),
    // então o índice da maior não é estável, o da primeira relevante é (a limpeza 2 em todos os quadros). Ela vale mesmo só de estêncil: a
    // do A Hat in Time é, e marca sempre o mesmo ponto do quadro, enquanto a que apaga a profundidade muda de número.
    // Se não dá para copiar bem ali, serve a próxima em que der, desde que nenhuma apague a profundidade antes (ver `register_clear_event`).
    let reachable = |index: usize| events[index..].iter().find(|e| e.splittable || e.depth).is_some_and(|e| e.splittable);
    if let Some(index) = first_relevant(events, reachable) {
        return before(index);
    }
    let Some(relevant) = first_relevant(events, |_| true) else { return SceneDepth::Unknown };
    // Nenhuma relevante dá para partir (com uma consulta aberta no passe, por exemplo). Se ela só apaga o estêncil, como no Rocket League, e
    // a profundidade não é mais apagada até o fim do quadro, não falta nada na imagem, e ela é a do quadro atual.
    if events[relevant..].iter().all(|e| !e.depth) {
        return SceneDepth::Kept;
    }
    // Se a cena é mesmo apagada, a escolha cai na última limpeza que dá para partir ANTES da relevante (em geral a do começo do quadro, a
    // profundidade que sobrou do quadro anterior: um quadro de atraso, mas estável).
    events[..relevant].iter().rposition(|e| e.splittable).map_or(SceneDepth::Unknown, before)
}

/// Num quadro em que nenhuma limpeza é relevante, a limpeza já adotada (`adopted`, de 1) ainda delimita a cena? Sim, enquanto ela apaga
/// mais do que se desenha depois da última limpeza (`total` = desenhos do quadro na imagem): a cena só encolheu.
/// No menu do ATLYSS a câmera mostra de 57 a 22 desenhos; largar a escolha abaixo de 32 entregava aos efeitos a profundidade já limpa.
pub fn clear_still_holds(events: &[ClearEvent], adopted: u32, total: u32) -> bool {
    let after_the_last = total.saturating_sub(events.iter().map(|e| e.draws_before).sum());
    adopted.checked_sub(1).and_then(|index| events.get(index as usize)).is_some_and(|e| e.splittable && e.draws_before > after_the_last)
}

/// A cena do quadro foi desenhada depois da última limpeza, e nada relevante antes de nenhuma? Então a imagem do fim do quadro a tem inteira.
/// `total` = desenhos do quadro na imagem. É o quadro do Rocket League numa troca de câmera: uma limpeza só, no começo.
pub fn drawn_after_the_clears(events: &[ClearEvent], total: u32) -> bool {
    let before: u32 = events.iter().map(|e| e.draws_before).sum();
    !events.is_empty() && before < SCENE_DRAWS && total.saturating_sub(before) >= SCENE_DRAWS
}

/// A limpeza a pedir ao próximo quadro, com `adopted` (de 1) em uso e as limpezas do último. Ele pode ter tido menos que o número adotado (o
/// Rocket League alterna entre 2 e 3, por exemplo): vale então a última que existe, e a foto segue sendo gravada todo quadro. Menos quando ela
/// está no começo e a cena vem depois: copiar ali daria aos efeitos a profundidade que sobrou do quadro anterior. O pedido fica como está, e no
/// quadro em que ele não acontecer a cópia da hora dos efeitos pega a cena inteira.
pub fn clear_to_ask(adopted: u32, events: &[ClearEvent], total: u32) -> u32 {
    let last = u32::try_from(events.len()).unwrap_or(u32::MAX);
    if last == 0 || drawn_after_the_clears(events, total) { adopted } else { adopted.min(last) }
}

/// A limpeza que a regra automática adotou, com histerese: a escolha só muda depois de vários quadros seguidos pedindo a mesma coisa.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AutoClear {
    signature: Option<ipc::DepthSignature>,
    /// A limpeza em uso (de 1). `None`: a imagem do jogo, do quadro atual.
    pub adopted: Option<u32>,
    challenger: Option<SceneDepth>,
    /// Quadros seguidos da desafiante, ou sem nenhuma limpeza relevante.
    frames: u32,
}

impl AutoClear {
    /// Um quadro. `draws`: os desenhos dele na imagem. Devolve `(antes, agora)` quando a escolha muda.
    /// `covered`: uma segunda cena enche a tela por cima da primeira (ver `coverage`), e a profundidade que vale é a do fim do quadro.
    pub fn step(&mut self, signature: ipc::DepthSignature, events: &[ClearEvent], covered: bool, draws: u32, switch_frames: u32, forget_frames: u32) -> Option<(Option<u32>, Option<u32>)> {
        if self.signature != Some(signature) {
            *self = Self { signature: Some(signature), ..Self::default() };
        }
        let best = if covered { SceneDepth::Kept } else { scene_depth(events) };
        let adopted = self.adopted;
        let next = match (adopted, best) {
            // Já é a do quadro atual, e nada pede outra coisa.
            (None, SceneDepth::Kept | SceneDepth::Unknown) => {
                (self.challenger, self.frames) = (None, 0);
                return None;
            }
            // Nenhuma limpeza relevante neste quadro: só esquece a escolha depois de muito tempo, e não enquanto a cena só encolheu.
            (Some(n), SceneDepth::Unknown) => {
                self.frames = if clear_still_holds(events, n, draws) { 0 } else { self.frames + 1 };
                if self.frames < forget_frames {
                    return None;
                }
                None
            }
            (Some(n), SceneDepth::Before(m)) if n == m => {
                (self.challenger, self.frames) = (Some(best), 0);
                return None;
            }
            // Só adota o que aparece (o mesmo) em vários quadros seguidos: uma limpeza que aparece só de vez em quando (a câmera, uma
            // tela) faria a profundidade piscar.
            _ => {
                self.frames = if self.challenger == Some(best) { self.frames + 1 } else { 1 };
                self.challenger = Some(best);
                if self.frames < switch_frames {
                    return None;
                }
                if let SceneDepth::Before(n) = best { Some(n) } else { None }
            }
        };
        *self = Self { signature: self.signature, adopted: next, challenger: next.map(SceneDepth::Before), frames: 0 };
        Some((adopted, next))
    }
}

/// O passe depois do qual a regra automática copia (a de `scene_pass`), com histerese: depois de usar a foto de um passe, só volta à imagem do
/// fim do quadro se o jogo ficar muito tempo sem recomeçá-la, e o número do passe acompanha o último visto. Sem isso a escolha trocava a cada
/// poucos quadros.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AutoPass {
    signature: Option<ipc::DepthSignature>,
    pub pass: Option<u32>,
    /// Quadros seguidos sem um passe que recomeça a imagem.
    frames: u32,
}

impl AutoPass {
    /// Um quadro. `restart`: o `scene_pass` dele. `kept`: as limpezas provam que a cena chega inteira ao fim do quadro (`SceneDepth::Kept`), e
    /// aí não há o que esperar: a foto de um passe perderia os que vêm depois dele.
    pub fn step(&mut self, signature: ipc::DepthSignature, restart: Option<u32>, kept: bool, forget_frames: u32) -> Option<u32> {
        if self.signature != Some(signature) {
            *self = Self { signature: Some(signature), ..Self::default() };
        }
        self.frames = if restart.is_some() || self.pass.is_none() { 0 } else { self.frames + 1 };
        if restart.is_some() || kept || self.frames >= forget_frames {
            (self.pass, self.frames) = (restart, 0);
        }
        self.pass
    }
}

/// Em que ponto a profundidade é a "da cena": o número (de 1) do último passe antes de a imagem ser recomeçada. Um passe
/// (depois do primeiro) que começa com `DontCare` ou `Clear` descarta o conteúdo: é outra câmera ou camada no mesmo alvo
/// (o personagem de um menu, a arma de um jogo em primeira pessoa), e a cena é o que existia antes dele. `None` se a imagem
/// não é recomeçada (vale a imagem inteira).
pub fn scene_pass(passes: &[PassRecord]) -> Option<u32> {
    let first = passes.iter().skip(1).position(|p| matches!(p.load, LoadOp::DontCare | LoadOp::Clear))?;
    u32::try_from(first + 1).ok()
}

#[cfg(test)]
mod tests {
    /// `(desenhos antes, dá para partir)` de cada limpeza, todas apagando a profundidade.
    fn erasing(events: &[(u32, bool)]) -> Vec<ClearEvent> {
        events.iter().map(|&(draws_before, splittable)| ClearEvent { draws_before, splittable, depth: true, whole: true }).collect()
    }

    fn scene_clear(events: &[(u32, bool)]) -> Option<u32> {
        match scene_depth(&erasing(events)) {
            SceneDepth::Before(n) => Some(n),
            _ => None,
        }
    }

    fn clear_still_holds(events: &[(u32, bool)], adopted: u32, total: u32) -> bool {
        super::clear_still_holds(&erasing(events), adopted, total)
    }

    /// Passes de um quadro: `(desenhos, com teste de profundidade, imagem de cor)`.
    fn painted(passes: &[(u32, u32, u64)]) -> Vec<PassRecord> {
        passes
            .iter()
            .map(|&(draws, less, image)| {
                let mut pass = PassRecord { draws, less, ..PassRecord::default() };
                pass.colors[0].image = image;
                pass
            })
            .collect()
    }

    #[test]
    fn a_second_scene_is_what_is_painted_over_the_first_after_its_depth_is_erased() {
        // A Hat in Time, gravados no jogo (27/12/2026): `(desenhos antes, apaga a profundidade)`.
        let frame = |events: &[(u32, bool)]| events.iter().map(|&(draws_before, depth)| ClearEvent { draws_before, splittable: true, depth, whole: true }).collect::<Vec<_>>();
        let (scene, over) = (0xA, 0xA);
        let passes = painted(&[(349, 349, scene), (1, 0, 0xC), (230, 230, scene), (12, 12, over), (13, 0, 0xF)]);
        let selection = frame(&[(0, true), (893, true), (47, false)]);
        assert!(second_scene(&selection, &passes, 942), "a seleção de save: 49 desenhos depois da última limpeza da profundidade");
        let game = frame(&[(0, true), (482, false), (10, false), (20, false), (61, true)]);
        assert!(second_scene(&game, &passes, 588), "a interface em 3D do jogo também: quem separa as duas é a cobertura");
        let title = frame(&[(0, true), (1810, false), (6, false), (32, true)]);
        assert!(!second_scene(&title, &passes, 1852), "4 desenhos no fim não são uma cena");
        // Só o estêncil, só um pedaço da imagem, ou outra imagem de cor (um espelho, um mapa): nada está por cima da cena.
        assert!(!second_scene(&frame(&[(0, true), (893, false), (47, false)]), &passes, 942));
        assert!(!second_scene(&frame(&[(0, true), (893, true)]).into_iter().map(|e| ClearEvent { whole: e.draws_before == 0, ..e }).collect::<Vec<_>>(), &passes, 942));
        assert!(!second_scene(&selection, &painted(&[(349, 349, scene), (12, 12, 0xB)]), 942));
        assert!(!second_scene(&selection, &painted(&[(349, 349, 0), (12, 12, 0)]), 942), "sem saber a imagem de cor não se afirma nada");
    }

    #[test]
    fn a_covered_scene_gives_way_to_the_end_of_the_frame_and_comes_back() {
        let signature = ImageInfo { width: 1920, height: 1080, format: 129, samples: 1, sampled: true, usage: 0, mip_levels: 1, array_layers: 1 }.signature();
        let events = erasing(&[(0, true), (893, true)]);
        let mut state = AutoClear::default();
        let mut run = |covered: bool, frames: u32| (0..frames).filter_map(|_| state.step(signature, &events, covered, 942, 8, 600)).collect::<Vec<_>>();
        assert_eq!(run(false, 20), [(None, Some(2))]);
        assert_eq!(run(true, 7), [], "a troca espera, como qualquer outra");
        assert_eq!(run(true, 20), [(Some(2), None)]);
        assert_eq!(run(false, 20), [(None, Some(2))]);
    }

    #[test]
    fn an_adopted_clear_holds_while_it_still_erases_most_of_the_frame() {
        // Menu do ATLYSS: a limpeza 2 apaga a cena e depois vêm 2 ou 3 desenhos da interface. Com a câmera virada para o vazio sobram 22.
        assert_eq!(scene_clear(&[(0, true), (57, true)]), Some(2));
        let small = [(0, true), (22, true)];
        assert_eq!(scene_clear(&small), None, "pequena demais para ser adotada do zero");
        assert!(clear_still_holds(&small, 2, 24));
        // A cena passou para depois da limpeza, ou a limpeza não apaga nada: não é mais ela.
        assert!(!clear_still_holds(&small, 2, 60));
        assert!(!clear_still_holds(&[(0, true), (0, true)], 2, 0));
        // Sem escolha, com menos limpezas que a adotada, ou com ela num passe que não dá para partir: nada a manter.
        assert!(!clear_still_holds(&small, 0, 24));
        assert!(!clear_still_holds(&small[..1], 2, 24));
        assert!(!clear_still_holds(&[(0, true), (22, false)], 2, 24));
    }

    #[test]
    fn a_frame_with_only_the_opening_clear_does_not_ask_for_a_copy_before_it() {
        // Rocket League num replay (27/12/2026): numa troca de câmera o quadro só tem a limpeza do começo, e a cena vem depois dela.
        let (cut, play) = (erasing(&[(0, true)]), stencil_after_the_first(&[(0, true), (211, true)]));
        assert!(drawn_after_the_clears(&cut, 469));
        assert_eq!(clear_to_ask(2, &cut, 469), 2);
        // Com menos limpezas que o número adotado, mas com a cena antes da última: é ela.
        assert_eq!(clear_to_ask(3, &play, 469), 2);
        assert_eq!(clear_to_ask(2, &play, 469), 2);
        assert_eq!(clear_to_ask(2, &erasing(&[(500, true)]), 510), 1);
        // Uma cena apagada antes do fim, ou uma tela quase vazia, não é uma cena inteira; sem nenhuma limpeza não se sabe.
        assert!(!drawn_after_the_clears(&play, 469));
        assert!(!drawn_after_the_clears(&erasing(&[(0, true), (22, true)]), 24));
        assert!(!drawn_after_the_clears(&cut, 31));
        assert!(!drawn_after_the_clears(&[], 469));
        assert_eq!(clear_to_ask(2, &[], 469), 2);
    }

    /// O mesmo que `erasing`, com as limpezas depois da primeira só de estêncil.
    fn stencil_after_the_first(events: &[(u32, bool)]) -> Vec<ClearEvent> {
        erasing(events).into_iter().enumerate().map(|(i, e)| ClearEvent { depth: i == 0, ..e }).collect()
    }

    #[test]
    fn a_stencil_clear_the_layer_cannot_split_leaves_the_scene_whole_until_the_end_of_the_frame() {
        // Rocket League num replay (26/12/2026, 151 amostras): a profundidade só é apagada no começo do quadro; as outras são de estêncil.
        assert_eq!(scene_depth(&stencil_after_the_first(&[(0, true), (403, false), (2, false), (2, false)])), SceneDepth::Kept);
        assert_eq!(scene_depth(&stencil_after_the_first(&[(0, true), (219, false)])), SceneDepth::Kept);
        // Se depois dela a profundidade é apagada, a cena não chega ao fim. Se dá para copiar antes de apagar, o ponto segue sendo a 2 (a cópia
        // sai na próxima que der); se nem ali dá, volta a do começo do quadro.
        let mut events = stencil_after_the_first(&[(0, true), (276, false), (2, true)]);
        events[2].depth = true;
        assert_eq!(scene_depth(&events), SceneDepth::Before(2));
        events[2].splittable = false;
        assert_eq!(scene_depth(&events), SceneDepth::Before(1));
        // Uma relevante que dá para partir segue sendo o ponto da cópia, de estêncil ou não: no A Hat in Time é a 2, e a que apaga a
        // profundidade muda de número (13, 7, 11...).
        assert_eq!(scene_depth(&stencil_after_the_first(&[(0, true), (1115, true), (8, true), (2, true)])), SceneDepth::Before(2));
        // Sem nada relevante, as limpezas não dizem nada.
        assert_eq!(scene_depth(&stencil_after_the_first(&[(0, true), (20, false)])), SceneDepth::Unknown);
        assert_eq!(scene_depth(&[]), SceneDepth::Unknown);
    }

    #[test]
    fn a_goal_that_erases_the_depth_does_not_move_the_automatic_choice() {
        // Rocket League, gravados numa partida (27/12/2026): no gol a limpeza 2 é de estêncil num passe com consulta aberta, e a 3 apaga a
        // profundidade num ponto em que dá para copiar. Antes a escolha ia da 2 para a 3 e voltava, com a foto parada nos quadros da troca.
        let signature = ipc::DepthSignature::parse("sig1:1920x1080:f129:s1:u39:m1:l1#1").unwrap();
        let frame = |events: &[(u32, bool, bool)]| events.iter().map(|&(draws_before, splittable, depth)| ClearEvent { draws_before, splittable, depth, whole: true }).collect::<Vec<_>>();
        let play = frame(&[(0, true, true), (474, true, false), (2, true, false)]);
        let mut state = AutoClear::default();
        let mut run = |events: &[ClearEvent], frames: u32| (0..frames).filter_map(|_| state.step(signature, events, false, 700, 8, 600)).collect::<Vec<_>>();
        assert_eq!(run(&play, 20), [(None, Some(2))]);
        for goal in [[(0, true, true), (185, false, false), (315, true, true)], [(0, true, true), (179, false, false), (237, true, true)]] {
            assert_eq!(scene_depth(&frame(&goal)), SceneDepth::Before(2));
            assert_eq!(run(&frame(&goal), 60), [], "{goal:?}");
        }
        assert_eq!(run(&play, 20), []);
    }

    #[test]
    fn the_automatic_clear_changes_only_after_several_frames_asking_for_the_same() {
        let signature = ipc::DepthSignature::parse("sig1:1920x1080:f129:s1:u39:m1:l1#1").unwrap();
        let (play, wipe) = (stencil_after_the_first(&[(0, true), (268, false)]), erasing(&[(0, true), (239, false), (161, true)]));
        let mut state = AutoClear::default();
        let mut run = |events: &[ClearEvent], frames: u32| (0..frames).filter_map(|_| state.step(signature, events, false, 500, 8, 600)).collect::<Vec<_>>();
        // Em jogo vale a imagem do quadro atual, desde o primeiro quadro.
        assert_eq!(run(&play, 50), []);
        // Uma limpeza de verdade aparece (e a 2 também apaga a profundidade): só entra depois de 8 quadros seguidos.
        assert_eq!(run(&wipe, 7), []);
        assert_eq!(run(&play, 1), [], "um quadro diferente recomeça a conta");
        assert_eq!(run(&wipe, 7), []);
        assert_eq!(run(&wipe, 1), [(None, Some(3))]);
        assert_eq!(run(&wipe, 100), []);
        // E sai em 8 quadros, não em 600: a foto da limpeza 3 não seria mais renovada.
        assert_eq!(run(&play, 7), []);
        assert_eq!(run(&play, 1), [(Some(3), None)]);
        // Sem nenhuma limpeza relevante (uma tela vazia), a adotada fica por bem mais tempo.
        assert_eq!(run(&wipe, 8), [(None, Some(3))]);
        assert_eq!(run(&erasing(&[(0, true)]), 599), []);
        assert_eq!(run(&erasing(&[(0, true)]), 1), [(Some(3), None)]);
    }

    #[test]
    fn the_automatic_pass_waits_to_leave_unless_the_clears_prove_the_scene_is_whole() {
        let signature = ipc::DepthSignature::parse("sig1:1920x1080:f129:s1:u39:m1:l1#1").unwrap();
        let mut state = AutoPass::default();
        assert_eq!(state.step(signature, None, false, 600), None);
        // Um passe recomeça a imagem: a foto sai antes dele já no quadro seguinte, e o número acompanha.
        assert_eq!(state.step(signature, Some(8), false, 600), Some(8));
        assert_eq!(state.step(signature, Some(9), false, 600), Some(9));
        // Sem o recomeço, segura por bastante tempo...
        assert!((0..599).all(|_| state.step(signature, None, false, 600) == Some(9)));
        assert_eq!(state.step(signature, None, false, 600), None);
        // ...menos quando as limpezas dizem que nada apaga a cena (Rocket League, depois da explosão de um gol).
        assert_eq!(state.step(signature, Some(9), false, 600), Some(9));
        assert_eq!(state.step(signature, None, true, 600), None);
        // Um passe que recomeça a imagem manda sempre: a limpeza dele pode não estar entre as que a regra conta (passes clássicos).
        assert_eq!(state.step(signature, Some(1), true, 600), Some(1));
    }

    #[test]
    fn the_scene_clear_is_the_first_relevant_one_not_the_biggest() {
        // Quadros reais do A Hat in Time: 16, 16 e 39 limpezas, com a maior (1143, 959, 861) bem no fim e o índice dela mudando.
        let frame = |draws: &[u32]| draws.iter().map(|d| (*d, true)).collect::<Vec<_>>();
        assert_eq!(scene_clear(&frame(&[0, 333, 2, 13, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 1143])), Some(2));
        assert_eq!(scene_clear(&frame(&[0, 307, 2, 12, 3, 2, 2, 4, 2, 2, 2, 2, 2, 2, 959, 64])), Some(2));
        let mut long = vec![0, 226];
        long.extend([2; 7]);
        long.push(12);
        long.extend([2; 25]);
        long.extend([861, 2, 4, 77]);
        assert_eq!(scene_clear(&frame(&long)), Some(2));
        // ATLYSS: 4, 1399 e 1 desenhos: a segunda.
        assert_eq!(scene_clear(&frame(&[4, 1399, 1])), Some(2));
        // A limpeza da cena (276 desenhos) apaga a profundidade e não dá para partir; vale a do começo do quadro.
        assert_eq!(scene_clear(&[(0, true), (276, false)]), Some(1));
        assert_eq!(scene_clear(&[(0, true), (276, false), (2, true)]), Some(1));
        // Sem nenhuma limpeza que dê para partir antes da relevante, nada a copiar.
        assert_eq!(scene_clear(&[(276, false), (3, true)]), None);
        // Uma única limpeza relevante, e uma que não dá para partir é ignorada.
        assert_eq!(scene_clear(&frame(&[500])), Some(1));
        assert_eq!(scene_clear(&[(900, false), (300, true)]), Some(2));
        assert_eq!(scene_clear(&[]), None);
        // Só limpezas pequenas: nenhuma delimita uma cena.
        assert_eq!(scene_clear(&[(0, true), (3, true)]), None);
    }

    use super::*;

    fn info(w: u32, h: u32, samples: u32) -> ImageInfo {
        ImageInfo { width: w, height: h, format: 126, samples, sampled: true, usage: 32, mip_levels: 1, array_layers: 1 }
    }

    fn pass(image: u64, draws: u32, vertices: u64) -> PassRecord {
        PassRecord { image, draws, vertices, area: (1920, 1080), ..PassRecord::default() }
    }

    fn infos(list: &[(u64, ImageInfo)]) -> HashMap<u64, ImageInfo> {
        list.iter().copied().collect()
    }

    #[test]
    fn the_scene_depth_is_the_one_with_the_most_vertices_at_screen_proportion() {
        let i = infos(&[(1, info(1920, 1080, 1)), (2, info(2048, 2048, 1)), (3, info(1920, 1080, 1))]);
        let mut s = FrameStats::default();
        // 2 é um mapa de sombras (quadrado, muitos vértices): proporção errada. 3 é a cena. 1 é um passe pequeno.
        s.merge(&[pass(2, 100, 900_000), pass(3, 300, 500_000), pass(1, 5, 30)], &i);
        let c = s.candidates((1920, 1080), &HashMap::new());
        assert_eq!(c.len(), 3);
        let chosen: Vec<_> = c.iter().filter(|c| c.chosen).collect();
        assert_eq!(chosen.len(), 1);
        assert_eq!((chosen[0].width, chosen[0].vertices), (1920, 500_000));
        let shadow = c.iter().find(|c| c.width == 2048).unwrap();
        assert_eq!(shadow.unusable, Some("different aspect ratio than the screen"));
    }

    #[test]
    fn a_sampleable_msaa_depth_is_a_good_candidate_because_the_layer_resolves_it() {
        let i = infos(&[(1, info(1920, 1080, 4)), (2, info(1920, 1080, 1))]);
        let mut s = FrameStats::default();
        s.merge(&[pass(1, 200, 100_000), pass(2, 5, 500)], &i);
        let c = s.candidates((1920, 1080), &HashMap::new());
        let msaa = c.iter().find(|c| c.samples == 4).unwrap();
        assert_eq!(msaa.unusable, None);
        assert!(msaa.chosen, "a de mais desenhos, mesmo MSAA");
    }

    #[test]
    fn unusable_candidates_say_why_and_nothing_is_chosen_without_a_good_one() {
        let mut msaa = info(1920, 1080, 4);
        msaa.sampled = false;
        let i = infos(&[(1, msaa), (2, info(1920, 1080, 1))]);
        let mut s = FrameStats::default();
        s.merge(&[pass(1, 200, 100_000), pass(2, 0, 0)], &i);
        let c = s.candidates((1920, 1080), &HashMap::new());
        assert!(c.iter().find(|c| c.samples == 4).unwrap().unusable.is_some_and(|why| why.starts_with("MSAA")), "MSAA sem SAMPLED não serve");
        assert_eq!(c.iter().find(|c| c.draws == 0).unwrap().unusable, Some("no draws"));
        assert!(c.iter().all(|c| !c.chosen));
    }

    #[test]
    fn many_indirect_draws_compare_draw_calls_instead_of_vertices() {
        let i = infos(&[(1, info(1920, 1080, 1)), (2, info(1920, 1080, 1))]);
        let mut s = FrameStats::default();
        // 1: poucos vértices contáveis mas muitas chamadas, quase todas indiretas; 2: mais vértices, menos chamadas.
        s.merge(&[PassRecord { indirect: 90, ..pass(1, 100, 1000) }, pass(2, 40, 50_000)], &i);
        let c = s.candidates((1920, 1080), &HashMap::new());
        assert!(c.iter().find(|c| c.draws == 100).unwrap().chosen, "{c:?}");
    }

    #[test]
    fn passes_of_the_same_image_add_up_and_remember_the_last_one() {
        let i = infos(&[(7, info(1280, 720, 1))]);
        let mut s = FrameStats::default();
        let first = PassRecord { load: LoadOp::Clear, store: StoreOp::Store, clear_depth: Some(0.0), greater: 10, ..pass(7, 10, 1000) };
        let second = PassRecord { load: LoadOp::Load, store: StoreOp::DontCare, greater: 5, less: 1, ..pass(7, 5, 500) };
        s.merge(&[first], &i);
        s.merge(&[second], &i);
        let c = &s.candidates((1280, 720), &HashMap::new())[0];
        assert_eq!((c.draws, c.vertices, c.passes), (15, 1500, 2));
        assert_eq!((c.load, c.store), (LoadOp::Load, StoreOp::DontCare), "o último passe manda no que se mostra");
        assert_eq!((c.last_pass, c.reversed), (1, Some(true)), "15 de comparação 'maior' contra 1 de 'menor'");
    }

    #[test]
    fn without_pipeline_votes_the_clear_value_tells_if_the_depth_is_reversed() {
        let i = infos(&[(1, info(1280, 720, 1)), (2, info(1280, 720, 1)), (3, info(1280, 720, 1))]);
        let mut s = FrameStats::default();
        s.merge(&[PassRecord { clear_depth: Some(0.0), load: LoadOp::Clear, ..pass(1, 5, 500) }], &i);
        s.merge(&[PassRecord { clear_depth: Some(1.0), load: LoadOp::Clear, ..pass(2, 5, 500) }], &i);
        s.merge(&[PassRecord { clear_depth: Some(0.5), load: LoadOp::Clear, ..pass(3, 5, 500) }], &i);
        let all: Vec<_> = s.candidates((1280, 720), &HashMap::new()).into_iter().map(|c| c.reversed).collect();
        assert_eq!(all, [Some(true), Some(false), None]);
    }

    #[test]
    fn pipeline_votes_beat_the_clear_value() {
        let i = infos(&[(1, info(1280, 720, 1))]);
        let mut s = FrameStats::default();
        s.merge(&[PassRecord { clear_depth: Some(1.0), load: LoadOp::Clear, less: 1, greater: 9, ..pass(1, 10, 1000) }], &i);
        assert_eq!(s.candidates((1280, 720), &HashMap::new())[0].reversed, Some(true));
    }

    #[test]
    fn an_image_the_layer_never_saw_created_is_ignored_and_the_order_is_stable() {
        let i = infos(&[(1, info(100, 100, 1)), (2, info(100, 100, 1))]);
        let mut s = FrameStats::default();
        s.merge(&[pass(9, 5, 5000), pass(2, 5, 5000), pass(1, 5, 5000)], &i);
        let c = s.candidates((100, 100), &HashMap::new());
        assert_eq!(c.len(), 2, "a imagem 9 não tem informação");
        assert!(s.images.contains_key(&2) && !s.images.contains_key(&9));
    }

    #[test]
    fn the_layout_and_sampled_flag_are_reported() {
        let i = infos(&[(1, ImageInfo { sampled: false, ..info(1280, 720, 1) })]);
        let mut s = FrameStats::default();
        s.merge(&[pass(1, 5, 500)], &i);
        let c = &s.candidates((1280, 720), &HashMap::from([(1, 1000)]))[0];
        assert_eq!((c.sampled, c.layout), (false, 1000));
        assert_eq!(s.candidates((1280, 720), &HashMap::new())[0].layout, 0, "desconhecido");
    }

    #[test]
    fn identical_candidates_get_occurrence_numbers_in_frame_order() {
        // Sober: duas imagens do mesmo tamanho/formato alternando. A assinatura sozinha colide;
        // a ocorrência (ordem do primeiro passe) desempata e fica visível no diagnóstico.
        let i = infos(&[(1, info(1920, 1080, 1)), (2, info(1920, 1080, 1)), (3, info(1280, 720, 1))]);
        let mut s = FrameStats::default();
        s.merge(&[pass(2, 10, 1000), pass(1, 10, 1000), pass(3, 10, 1000)], &i);
        let c = s.candidates((1920, 1080), &HashMap::new());
        assert_eq!(c.iter().map(|c| c.signature.occurrence).collect::<Vec<_>>(), [1, 2, 1]);
        assert_eq!(c[0].signature.text(), "sig1:1920x1080:f126:s1:u32:m1:l1#1");
        assert_eq!(c[1].signature.base(), c[0].signature.base());
    }

    #[test]
    fn partial_and_stencil_only_clears_are_not_scene_clears() {
        let i = infos(&[(1, info(1920, 1080, 1))]);
        let mut s = FrameStats::default();
        s.merge(&[pass(1, 100, 10_000)], &i);
        s.merge_clears(
            &[
                ClearRecord { image: 1, kind: ClearKind::LoadClear, depth: true, stencil: true, ..Default::default() },
                ClearRecord { image: 1, kind: ClearKind::Attachments, depth: false, stencil: true, ..Default::default() },
                ClearRecord { image: 1, kind: ClearKind::Attachments, depth: true, partial: true, rect: (0, 0, 480, 270), ..Default::default() },
                ClearRecord { image: 1, kind: ClearKind::DepthStencilImage, depth: true, ..Default::default() },
            ],
            &i,
        );
        let c = &s.candidates((1920, 1080), &HashMap::new())[0];
        assert_eq!((c.clears, c.scene_clears, c.partial_clears, c.stencil_only_clears), (4, 2, 1, 1));
        assert_eq!(s.clears.len(), 4);
    }

    #[test]
    fn the_candidate_carries_the_collected_signals_of_the_last_pass() {
        let i = infos(&[(1, info(1920, 1080, 1))]);
        let mut s = FrameStats::default();
        let mut p = pass(1, 50, 5000);
        p.area_offset = (0, 120);
        p.viewport = ViewportInfo { x: 0.0, y: 1080.0, width: 1920.0, height: -1080.0, source: ViewportSource::Dynamic, changes: 2 };
        p.colors[0] = ColorAttachment { format: 44, load: LoadOp::Clear, store: StoreOp::Store, to_screen: true, resolve: false, image: 0 };
        p.color_count = 1;
        p.greater = 40;
        p.less = 5;
        p.clear_depth = Some(0.0);
        s.merge(&[p], &i);
        s.merge_transfers(&[TransferRecord { kind: "blit", src: 9, dst: 10, flip_y: true, dst_to_screen: true, ..Default::default() }]);
        let c = &s.candidates((1920, 1080), &HashMap::new())[0];
        assert_eq!(c.area_offset, (0, 120));
        assert_eq!(c.viewport.height, -1080.0, "altura negativa: o sinal de flip fica registrado");
        assert!(c.colors[0].to_screen && c.color_count == 1);
        assert_eq!((c.greater, c.less, c.first_clear), (40, 5, Some(0.0)));
        assert!(s.transfers[0].flip_y && s.transfers[0].dst_to_screen);
    }

    #[test]
    fn a_prerecorded_command_buffer_counts_per_submission_for_100_frames() {
        // D8: o mesmo conteúdo gravado, submetido 100 quadros: cada quadro enxerga os passes e a
        // limpeza com o mesmo `draws_before`, sem depender de regravação.
        let i = infos(&[(1, info(1920, 1080, 1))]);
        let mut p = pass(1, 40, 4000);
        p.seq = 2;
        let clear = ClearRecord { image: 1, kind: ClearKind::Attachments, depth: true, counted: true, seq: 1, draws_before: 40, splittable: true, ..Default::default() };
        for _ in 0..100 {
            let mut s = FrameStats::default();
            s.merge_submitted(&[p], &[clear], &[], &i);
            let c = &s.candidates((1920, 1080), &HashMap::new())[0];
            assert_eq!((c.draws, c.passes, c.scene_clears), (40, 1, 1));
            assert_eq!(s.clears[0].draws_before, 40);
        }
        // Dois submits no mesmo quadro (lote ou reuso) contam duas execuções.
        let mut s = FrameStats::default();
        s.merge_submitted(&[p], &[clear], &[], &i);
        s.merge_submitted(&[p], &[clear], &[], &i);
        assert_eq!(s.candidates((1920, 1080), &HashMap::new())[0].draws, 80);
    }

    #[test]
    fn draws_after_the_last_clear_of_a_command_buffer_count_for_the_first_clear_of_the_next() {
        let i = infos(&[(1, info(1920, 1080, 1))]);
        let with_seq = |draws, seq| PassRecord { seq, ..pass(1, draws, 4000) };
        let clear = |draws_before, seq| ClearRecord { image: 1, kind: ClearKind::Attachments, depth: true, counted: true, draws_before, splittable: true, seq, ..Default::default() };
        let mut s = FrameStats::default();
        // 40 desenhos apagados no meio de um passe de 100: sobram 60. O command buffer seguinte desenha mais 5 antes de limpar.
        s.merge_submitted(&[with_seq(100, 2)], &[clear(40, 1)], &[], &i);
        s.merge_submitted(&[with_seq(5, 1)], &[clear(5, 2)], &[], &i);
        // Nada sobra depois dela, e um command buffer sem limpeza só acumula.
        s.merge_submitted(&[with_seq(7, 1)], &[], &[], &i);
        s.merge_submitted(&[with_seq(2, 1)], &[clear(2, 2)], &[], &i);
        assert_eq!(s.clears.iter().map(|c| c.draws_before).collect::<Vec<_>>(), [40, 65, 9]);
    }

    #[test]
    fn recreating_the_incumbent_does_not_reset_the_sticky_rule() {
        let sig = |w: u32| ipc::DepthSignature { width: w, height: 1080, format: 126, samples: 1, usage: 32, mip_levels: 1, array_layers: 1, occurrence: 1 };
        let (a, b) = (sig(1920), sig(1280));
        // A incumbente A perde para B por 119 quadros: continua em uso, contagem preservada —
        // inclusive se A foi recriada no meio (mesma assinatura, handle novo: o passo nem vê handle).
        let mut state = (Some(a), None, 0);
        for _ in 0..119 {
            let (chosen, next) = sticky_step(state, Some(b), true, 120);
            assert_eq!(chosen, Some(a));
            state = next;
        }
        assert_eq!(state, (Some(a), Some(b), 119));
        let (chosen, state) = sticky_step(state, Some(b), true, 120);
        assert_eq!((chosen, state), (Some(b), (Some(b), None, 0)), "no 120º quadro o desafiante assume");
        // Incumbente inutilizável ou sumida: troca na hora, sem esperar.
        assert_eq!(sticky_step((Some(a), Some(b), 50), Some(b), false, 120).0, Some(b));
        // Desafiante que muda zera a contagem dele.
        assert_eq!(sticky_step((Some(a), Some(b), 50), Some(sig(800)), true, 120).1, (Some(a), Some(sig(800)), 1));
    }

    #[test]
    fn the_aspect_rule_matches_the_reshade_one() {
        assert!(similar_aspect(1920, 1080, 1920, 1080));
        assert!(similar_aspect(1280, 720, 1920, 1080), "escala de 1,5");
        assert!(similar_aspect(3840, 2160, 1920, 1080), "razão 0,5 no limite");
        assert!(!similar_aspect(2048, 2048, 1920, 1080), "quadrada");
        assert!(!similar_aspect(512, 288, 1920, 1080), "mesma proporção, mas pequena demais");
        assert!(similar_aspect(0, 0, 1920, 1080), "sem tamanho conhecido");
    }

    #[test]
    fn the_scene_is_what_existed_before_the_image_was_started_over() {
        let p = |load| PassRecord { load, ..pass(7, 1, 3) };
        assert_eq!(scene_pass(&[p(LoadOp::Clear), p(LoadOp::Load), p(LoadOp::Load)]), None);
        assert_eq!(scene_pass(&[p(LoadOp::Clear), p(LoadOp::Load), p(LoadOp::DontCare), p(LoadOp::Load)]), Some(2));
        // Uma câmera por cima (o personagem de um menu) começa limpando a profundidade.
        assert_eq!(scene_pass(&[p(LoadOp::Clear), p(LoadOp::Clear)]), Some(1));
        // O primeiro passe sempre recomeça a imagem: não conta.
        assert_eq!(scene_pass(&[p(LoadOp::DontCare)]), None);
        assert_eq!(scene_pass(&[]), None);
    }

    #[test]
    fn the_visible_winding_needs_exactly_one_culled_face() {
        use Winding::{Clockwise, CounterClockwise};
        const CCW_IS_FRONT: Option<i32> = Some(0);
        const CW_IS_FRONT: Option<i32> = Some(1);
        const CULL_FRONT: Option<u32> = Some(1);
        const CULL_BACK: Option<u32> = Some(2);
        assert_eq!(visible_winding(CW_IS_FRONT, CULL_BACK), Some(Clockwise));
        assert_eq!(visible_winding(CCW_IS_FRONT, CULL_BACK), Some(CounterClockwise));
        assert_eq!(visible_winding(CW_IS_FRONT, CULL_FRONT), Some(CounterClockwise), "descartada a frente, vê-se o verso");
        assert_eq!(visible_winding(CCW_IS_FRONT, CULL_FRONT), Some(Clockwise));
        for undecided in [visible_winding(CW_IS_FRONT, Some(0)), visible_winding(CW_IS_FRONT, Some(3)), visible_winding(None, CULL_BACK), visible_winding(CW_IS_FRONT, None)] {
            assert_eq!(undecided, None, "sem descarte de uma face só, ou sem saber, não há voto");
        }
    }

    #[test]
    fn a_unity_frame_votes_for_the_side_of_three_quarters_of_its_triangles() {
        assert_eq!(unity_vote(0, 987), DECISIVE, "o jogo do ATLYSS: cena numa textura, de cabeça para baixo");
        assert_eq!(unity_vote(90, 0), -DECISIVE, "a seleção de personagem dele: direto na tela, de pé");
        assert_eq!(unity_vote(2, 189), DECISIVE, "o menu do Haste: duas peças espelhadas não mudam nada");
        assert_eq!(unity_vote(0, 4), 4, "uma tela de carregamento vota com o que tem");
        assert_eq!(unity_vote(40, 60), 0, "dividido: não diz nada");
        assert_eq!(unity_vote(0, 0), 0);
        assert_eq!(unity_vote(u32::MAX, 0), -DECISIVE);
    }

    #[test]
    fn a_full_scene_decides_at_once_and_a_loading_screen_in_a_few_frames() {
        let mut o = Orientations::default();
        o.note(7, unity_vote(0, 900));
        o.note(8, unity_vote(90, 0));
        assert_eq!((o.of(7), o.of(8), o.of(9)), (Some(true), Some(false), None), "no primeiro quadro, e cada imagem tem a sua");
        // A tela de carregamento do Haste: 4 objetos. Com um mínimo por quadro ela ficou 7 s com a profundidade de cabeça para baixo.
        o.note(9, unity_vote(0, 4));
        assert_eq!(o.of(9), None);
        o.note(9, unity_vote(0, 4));
        assert_eq!(o.of(9), Some(true));
    }

    #[test]
    fn a_firm_orientation_changes_only_after_several_frames_on_the_other_side() {
        let mut o = Orientations::default();
        for _ in 0..100 {
            o.note(7, unity_vote(0, 900));
        }
        for _ in 0..FIRM / DECISIVE {
            o.note(7, unity_vote(900, 0));
            o.note(7, unity_vote(50, 50));
        }
        assert_eq!(o.of(7), Some(true), "ainda não mudou");
        o.note(7, unity_vote(900, 0));
        assert_eq!(o.of(7), Some(false), "mudou de vez");
        o.forget(7);
        assert_eq!(o.of(7), None, "o identificador pode ser reusado por outra imagem");
    }

    #[test]
    fn a_new_image_starts_with_the_orientation_of_the_last_one_in_use() {
        let mut o = Orientations::default();
        o.note(7, unity_vote(0, 900));
        o.note(8, unity_vote(90, 0)); // outra imagem do quadro, que os efeitos não usam
        o.used(7);
        assert_eq!(o.of(9), Some(true), "a cena nova não pisca");
        o.note(9, unity_vote(90, 0));
        o.used(9);
        assert_eq!((o.of(9), o.of(7)), (Some(false), Some(true)), "e passa a valer a dela assim que a cena aparece");
    }

    #[test]
    fn the_copy_is_flipped_only_when_the_image_and_the_effects_are_known_to_disagree() {
        assert!(flip_needed(Some(true), Some(false)), "guardada de cabeça para baixo, efeitos esperam de pé");
        assert!(flip_needed(Some(false), Some(true)), "de pé, e a pessoa ligou a inversão no preset para as outras telas");
        assert!(!flip_needed(Some(true), Some(true)));
        assert!(!flip_needed(Some(false), Some(false)));
        for (stored, expected) in [(None, Some(true)), (Some(true), None), (None, None)] {
            assert!(!flip_needed(stored, expected), "sem saber, a cópia sai como está");
        }
    }
}
