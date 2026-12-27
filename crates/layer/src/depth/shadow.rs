//! Decisor de depth em **shadow mode** (fase 5, passo 1 do planejamento): a máquina nova
//! (candidata, segmento, reversed, upside-down) roda ao lado da cascata atual, publica o que
//! decidiria — inclusive abstendo — e loga a divergência. **Ela não manda em nada**: quem
//! chama só lê o resultado para log/status; a candidata em uso, o ponto de captura e as
//! macros continuam saindo da cascata antiga, bit a bit. A cascata só sai com paridade
//! observada em jogo real (calibração com rótulos manuais é passo posterior).
//!
//! Desenho (adendo de decisão da fase 1, §1.3, adaptado ao que a coleta da fase 4 entrega):
//!
//! - **Veto só para impossível**: sem desenhos, MSAA sem `SAMPLED` (não dá para amostrar nem
//!   resolver) ou tamanho zero. Proporção/escala erradas **não** vetam — viram sinal suave
//!   (é o D1: FSR a 50% é a cena e a cascata a rejeita).
//! - **Sinais limitados (bounded)**: cada sinal tem teto, sinais correlacionados têm teto de
//!   grupo ({cor na tela, cópia da engine} ≤ 2,5) e o score total é clampado. Sinal ausente
//!   vale 0, nunca negativo por ausência. Pesos são ponto de partida para shadow, **não**
//!   calibração: nenhum jogo real rotulou estes números ainda.
//! - **Histerese margem+K**: adoção exige margem menor sustentada por K quadros
//!   informativos; troca de incumbente exige margem maior sustentada por K maior. Quadro
//!   não-informativo (menu, cena com <32 desenhos) congela a evidência em vez de apagá-la;
//!   incumbente some/veta troca na hora para o caminho de adoção; esquecimento em 600
//!   quadros sem evidência (a carência que a cascata já usa).
//! - **Abstenção é estado publicado**, com motivo e margem — não é "escolheu a primeira".
//! - Score da candidata passa por EWMA por assinatura (α=0,25) só em quadro informativo:
//!   alternância quadro a quadro (Sober) converge para empate e abstém, em vez de oscilar.
//!
//! Limites declarados da coleta atual (não são defeitos do decisor, são o que falta medir):
//! sem nomes debug-utils (S1), sem write/test de pipeline (S5 parcial: votos são por desenho,
//! não por vértice), sem histograma/arestas (sinais de pixel são passos posteriores — o
//! caminho fullscreen opaco abstém em upside-down até lá), anexos de cor sem tamanho da
//! imagem de cor (só formato/tela/resolve), transferências sem ordem no quadro (a cópia da
//! engine pontua candidata, não segmento), viewport do passe final não coletado (o sinal de
//! viewport é absoluto e fraco, não a diferença cena×final).

use super::change_log::ChangeLog;
use super::observe::{Candidate, ClearRecord, LoadOp, PassRecord, TransferRecord};
use super::screen::{Kind as ScreenKind, ScreenPass};

/// Margens e Ks iniciais (adendo §1.3 + constantes que a cascata já usa: adoção de limpeza
/// em 8 quadros, esquecimento em 600). Ilustrativos até calibrar com jogos rotulados.
pub(crate) const CANDIDATE_ADOPT_MARGIN: f32 = 1.2;
pub(crate) const CANDIDATE_SWITCH_MARGIN: f32 = 2.0;
pub(crate) const CANDIDATE_ADOPT_FRAMES: u32 = 8;
pub(crate) const CANDIDATE_SWITCH_FRAMES: u32 = 30;
/// Score absoluto mínimo para adotar candidata: margem contra ninguém não basta (uma
/// candidata quadrada sozinha tem margem contra o vazio, mas evidência fraca de cena).
pub(crate) const CANDIDATE_MIN_SCORE: f32 = 2.6;
pub(crate) const SEGMENT_ADOPT_MARGIN: f32 = 0.25;
pub(crate) const SEGMENT_SWITCH_MARGIN: f32 = 0.6;
pub(crate) const SEGMENT_FRAMES: u32 = 8;
pub(crate) const REVERSED_MARGIN: f32 = 0.75;
pub(crate) const UPSIDE_MARGIN: f32 = 1.2;
pub(crate) const ORIENTATION_ADOPT_FRAMES: u32 = 8;
pub(crate) const ORIENTATION_SWITCH_MARGIN: f32 = 2.0;
pub(crate) const ORIENTATION_SWITCH_FRAMES: u32 = 30;
pub(crate) const FORGET_FRAMES: u32 = 600;
/// Quadro informativo: alguma candidata não-vetada com pelo menos isto de desenhos (o mesmo
/// piso de relevância da regra de limpeza atual).
pub(crate) const INFORMATIVE_DRAWS: u32 = 32;
const MAX_CANDIDATES: usize = 16;
const MAX_SEGMENTS: usize = 8;

/// Ponto de captura, no mesmo espaço de ordinais da cascata (`clear:N` conta as limpezas
/// `counted` da candidata; `pass:N` conta os passes dela), para a divergência ser comparável.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum Capture {
    Live,
    Clear(u32),
    Pass(u32),
    /// Resolve MSAA depois de todos os passes (reserva da cascata; segmento não comparável).
    PassAll,
    #[default]
    None,
}

impl Capture {
    pub(crate) fn text(self) -> String {
        match self {
            Capture::Live => "live".into(),
            Capture::Clear(n) => format!("clear:{n}"),
            Capture::Pass(n) => format!("pass:{n}"),
            Capture::PassAll => "pass:all".into(),
            Capture::None => "none".into(),
        }
    }
}

/// Estado publicado de uma dimensão da decisão.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum State {
    /// Sem evidência suficiente: não decide, e diz por quê.
    Abstain,
    /// Vencedora com margem, aguardando K quadros para adotar.
    Adopting,
    Decided,
    /// Incumbente mantida porque a evidência do quadro é fraca ou o desafiante não passou
    /// da margem de troca.
    Holding,
    /// Desafiante passou da margem de troca e está contando K quadros.
    Switching,
}

impl State {
    pub(crate) fn text(self) -> &'static str {
        match self {
            State::Abstain => "abstain",
            State::Adopting => "adopting",
            State::Decided => "decided",
            State::Holding => "holding",
            State::Switching => "switching",
        }
    }
}

/// Uma dimensão decidida/abstida. `value` em `Adopting` é a candidata a adotar (ainda não
/// decidida); em `Holding`/`Switching` é a incumbente, e `challenger` é quem disputa.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Dim<T> {
    pub state: State,
    pub value: Option<T>,
    pub challenger: Option<T>,
    pub margin_milli: i32,
    pub reason: &'static str,
    pub pending_frames: u32,
}

impl<T: Copy> Dim<T> {
    fn abstain(margin: f32, reason: &'static str) -> Self {
        Self { state: State::Abstain, value: None, challenger: None, margin_milli: milli(margin), reason, pending_frames: 0 }
    }

    /// O valor que o shadow **decidiu** (adotando não conta).
    pub(crate) fn decided(&self) -> Option<T> {
        match self.state {
            State::Decided | State::Holding | State::Switching => self.value,
            State::Abstain | State::Adopting => None,
        }
    }
}

fn milli(value: f32) -> i32 {
    (value.clamp(-10.0, 10.0) * 1000.0).round() as i32
}

/// Histerese margem+K genérica, uma por dimensão. Sem alocação, sem pânico.
#[derive(Debug, Clone, Copy)]
struct Hysteresis<T> {
    incumbent: Option<T>,
    pending: Option<T>,
    pending_frames: u32,
}

impl<T: Copy + PartialEq> Default for Hysteresis<T> {
    fn default() -> Self {
        Self { incumbent: None, pending: None, pending_frames: 0 }
    }
}

impl<T: Copy + PartialEq> Hysteresis<T> {
    fn reset(&mut self) {
        *self = Self::default();
    }

    /// `winner`: vencedora da evidência do quadro e sua margem sobre a segunda colocada
    /// (ou sobre o limiar, nas dimensões binárias). `incumbent_possible`: a incumbente
    /// ainda existe e não está vetada — se não, ela cai na hora.
    fn step(&mut self, winner: Option<(T, f32)>, incumbent_possible: bool, adopt_margin: f32, switch_margin: f32, adopt_frames: u32, switch_frames: u32) -> Dim<T> {
        if self.incumbent.is_some() && !incumbent_possible {
            self.reset();
        }
        let Some((winner, margin)) = winner else {
            self.pending = None;
            self.pending_frames = 0;
            return match self.incumbent {
                Some(value) => Dim { state: State::Holding, value: Some(value), challenger: None, margin_milli: 0, reason: "weak_evidence", pending_frames: 0 },
                None => Dim::abstain(0.0, "weak_evidence"),
            };
        };
        match self.incumbent {
            Some(incumbent) if incumbent == winner => {
                self.pending = None;
                self.pending_frames = 0;
                Dim { state: State::Decided, value: Some(incumbent), challenger: None, margin_milli: milli(margin), reason: "margin", pending_frames: 0 }
            }
            Some(incumbent) => {
                if margin < switch_margin {
                    self.pending = None;
                    self.pending_frames = 0;
                    return Dim { state: State::Holding, value: Some(incumbent), challenger: Some(winner), margin_milli: milli(margin), reason: "challenger_below_switch_margin", pending_frames: 0 };
                }
                if self.pending == Some(winner) {
                    self.pending_frames = self.pending_frames.saturating_add(1);
                } else {
                    self.pending = Some(winner);
                    self.pending_frames = 1;
                }
                if self.pending_frames >= switch_frames {
                    self.incumbent = Some(winner);
                    self.pending = None;
                    self.pending_frames = 0;
                    Dim { state: State::Decided, value: Some(winner), challenger: None, margin_milli: milli(margin), reason: "switched", pending_frames: 0 }
                } else {
                    Dim { state: State::Switching, value: Some(incumbent), challenger: Some(winner), margin_milli: milli(margin), reason: "switching", pending_frames: self.pending_frames }
                }
            }
            None => {
                if margin < adopt_margin {
                    self.pending = None;
                    self.pending_frames = 0;
                    return Dim { state: State::Abstain, value: None, challenger: Some(winner), margin_milli: milli(margin), reason: "margin_below_adoption", pending_frames: 0 };
                }
                if self.pending == Some(winner) {
                    self.pending_frames = self.pending_frames.saturating_add(1);
                } else {
                    self.pending = Some(winner);
                    self.pending_frames = 1;
                }
                if self.pending_frames >= adopt_frames {
                    self.incumbent = Some(winner);
                    self.pending = None;
                    self.pending_frames = 0;
                    Dim { state: State::Decided, value: Some(winner), challenger: None, margin_milli: milli(margin), reason: "adopted", pending_frames: 0 }
                } else {
                    Dim { state: State::Adopting, value: Some(winner), challenger: None, margin_milli: milli(margin), reason: "adopting", pending_frames: self.pending_frames }
                }
            }
        }
    }
}

/// Uma opção de segmento (ponto de captura) com os sinais que a coleta permite.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct SegmentOption {
    pub capture: Capture,
    pub draws: u32,
    pub splittable: bool,
    /// O segmento escreve cor (na tela vale mais; ver `color_to_screen`).
    pub has_color: bool,
    pub color_to_screen: bool,
    /// Primeira limpeza relevante do quadro (a heurística que acerta no A Hat in Time,
    /// aqui como sinal com teto, não como regra).
    pub first_relevant: bool,
    /// Limpeza relevante depois de outra relevante: camada posterior (UI, outra câmera).
    pub late_relevant: bool,
    /// Segmento vazio antes de uma limpeza relevante não-partível: é a profundidade do
    /// quadro anterior (o fallback do Rocket League — atraso declarado, não cena nova).
    pub stale: bool,
    /// `Live` depois de uma limpeza relevante que apagou a cena, com poucos desenhos
    /// depois dela: o conteúdo final é camada posterior (UI), não a cena.
    pub after_scene_clear: bool,
}

impl Default for SegmentOption {
    fn default() -> Self {
        Self { capture: Capture::Live, draws: 0, splittable: true, has_color: false, color_to_screen: false, first_relevant: false, late_relevant: false, stale: false, after_scene_clear: false }
    }
}

/// Sinais de uma candidata num quadro, já agregados dos registros da fase 4.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct CandidateInput {
    pub signature: ipc::DepthSignature,
    pub width: u32,
    pub height: u32,
    pub samples: u32,
    pub sampled: bool,
    pub draws: u32,
    pub vertices: u64,
    pub indirect: u32,
    /// Algum passe escreve cor direto no swapchain (desenha-na-tela, S2).
    pub color_to_screen: bool,
    /// Algum passe escreve cor em algum anexo (G-buffer conta, sombra não).
    pub has_color: bool,
    /// A engine copia/resolve a partir desta imagem (S3, via transferência).
    pub engine_copy: bool,
    pub viewport_negative: bool,
    pub viewport_changes: u32,
    pub area_offset_nonzero: bool,
    pub area: (u32, u32),
    pub greater: u32,
    pub less: u32,
    pub first_clear: Option<f32>,
    pub segments: [SegmentOption; MAX_SEGMENTS],
    pub segment_count: usize,
    pub segments_truncated: bool,
}

impl CandidateInput {
    fn veto(&self) -> Option<&'static str> {
        if self.width == 0 || self.height == 0 {
            Some("no_size")
        } else if self.draws == 0 || (self.vertices <= 3 && self.indirect == 0) {
            Some("no_draws")
        } else if self.samples > 1 && !self.sampled {
            Some("msaa_without_sampled")
        } else {
            None
        }
    }
}

/// Agrega os registros de uma candidata. `passes`/`clears` são os da candidata (clears de
/// outras imagens são ignorados por segurança); `transfers` é o quadro inteiro.
pub(crate) fn candidate_input(c: &Candidate, passes: &[PassRecord], clears: &[ClearRecord], transfers: &[TransferRecord]) -> CandidateInput {
    let mut input = CandidateInput {
        signature: c.signature,
        width: c.width,
        height: c.height,
        samples: c.samples,
        sampled: c.sampled,
        draws: c.draws,
        vertices: c.vertices,
        indirect: passes.iter().map(|p| p.indirect).sum(),
        color_to_screen: false,
        has_color: false,
        engine_copy: transfers.iter().any(|t| t.src == c.image && t.src_is_depth && !t.dst_to_screen && t.kind != "clear_color"),
        viewport_negative: c.viewport.known() && c.viewport.height < 0.0,
        viewport_changes: c.viewport.changes,
        area_offset_nonzero: c.area_offset != (0, 0),
        area: c.area,
        greater: c.greater,
        less: c.less,
        first_clear: c.first_clear,
        segments: [SegmentOption::default(); MAX_SEGMENTS],
        segment_count: 0,
        segments_truncated: false,
    };
    for p in passes {
        input.viewport_negative |= p.viewport.known() && p.viewport.height < 0.0;
        input.viewport_changes = input.viewport_changes.max(p.viewport.changes);
        input.area_offset_nonzero |= p.area_offset != (0, 0);
        for color in &p.colors[..p.color_count as usize] {
            input.has_color = true;
            input.color_to_screen |= color.to_screen;
        }
    }
    if c.color_count > 0 {
        input.has_color = true;
        input.color_to_screen |= c.colors[..c.color_count as usize].iter().any(|a| a.to_screen);
    }
    build_segments(&mut input, c, passes, clears);
    input
}

fn build_segments(input: &mut CandidateInput, c: &Candidate, passes: &[PassRecord], clears: &[ClearRecord]) {
    // Limpezas que apagam a cena e ocupam ordinal `counted` (parcial/só-estêncil ocupam o
    // ordinal da cascata, mas NÃO delimitam segmento — D10).
    let mut counted_ordinal = 0u32;
    let mut erasing: [(u32, &ClearRecord); 32] = [(0, &ClearRecord { image: 0, kind: super::observe::ClearKind::LoadClear, depth: false, stencil: false, rect: (0, 0, 0, 0), base_layer: 0, layer_count: 0, partial: false, draws_before: 0, splittable: false, seq: 0, counted: false }); 32];
    let mut erasing_count = 0usize;
    let mut erasing_truncated = false;
    for clear in clears.iter().filter(|e| e.image == c.image) {
        if clear.counted {
            counted_ordinal += 1;
            if clear.erases_scene() {
                if erasing_count < erasing.len() {
                    erasing[erasing_count] = (counted_ordinal, clear);
                    erasing_count += 1;
                } else {
                    erasing_truncated = true;
                }
            }
        }
    }
    let erasing = &erasing[..erasing_count];
    let max_erasing_draws = erasing.iter().map(|(_, e)| e.draws_before).max().unwrap_or(0);
    let relevant = |draws: u32| draws >= INFORMATIVE_DRAWS && draws.saturating_mul(8) >= max_erasing_draws;
    let first_relevant_at = erasing.iter().position(|(_, e)| relevant(e.draws_before));

    let mut options: [SegmentOption; MAX_SEGMENTS] = [SegmentOption::default(); MAX_SEGMENTS];
    let mut count = 0usize;
    let mut truncated = erasing_truncated;
    // Reserva a última vaga para o `Live`: ele é sempre uma opção.
    for (i, (ordinal, clear)) in erasing.iter().enumerate() {
        if count + 1 >= MAX_SEGMENTS {
            truncated = true;
            break;
        }
        // Cor do segmento: passes com `seq` antes desta limpeza e depois da anterior
        // (comparável dentro de um command buffer; entre buffers é aproximação declarada).
        let prev_seq = if i == 0 { 0 } else { erasing[i - 1].1.seq };
        let (mut has_color, mut to_screen) = (false, false);
        if clear.seq > 0 {
            for p in passes.iter().filter(|p| p.seq > prev_seq && p.seq < clear.seq) {
                for color in &p.colors[..p.color_count as usize] {
                    has_color = true;
                    to_screen |= color.to_screen;
                }
            }
        }
        options[count] = SegmentOption {
            capture: Capture::Clear(*ordinal),
            draws: clear.draws_before,
            splittable: clear.splittable,
            has_color,
            color_to_screen: to_screen,
            first_relevant: first_relevant_at == Some(i),
            late_relevant: relevant(clear.draws_before) && first_relevant_at != Some(i),
            stale: clear.draws_before == 0 && erasing[i + 1..].iter().any(|(_, e)| relevant(e.draws_before) && !e.splittable),
            after_scene_clear: false,
        };
        count += 1;
    }
    // Segmentos delimitados por passe que recomeça a imagem sem limpeza `counted`
    // correspondente (renderização clássica): copiar depois do passe anterior.
    let mut segment_draws = 0u32;
    let mut last_restart: Option<usize> = None;
    for (i, p) in passes.iter().enumerate() {
        if i > 0 && matches!(p.load, LoadOp::Clear | LoadOp::DontCare) {
            last_restart = Some(i);
            let already = options[..count].iter().any(|o| matches!(o.capture, Capture::Clear(_)) && o.draws == segment_draws);
            if !already && segment_draws > 0 {
                if count + 1 < MAX_SEGMENTS {
                    let (mut has_color, mut to_screen) = (false, false);
                    for prev in &passes[..i] {
                        for color in &prev.colors[..prev.color_count as usize] {
                            has_color = true;
                            to_screen |= color.to_screen;
                        }
                    }
                    options[count] = SegmentOption { capture: Capture::Pass(i as u32), draws: segment_draws, splittable: true, has_color, color_to_screen: to_screen, ..SegmentOption::default() };
                    count += 1;
                } else {
                    truncated = true;
                }
            }
            segment_draws = 0;
        }
        segment_draws = segment_draws.saturating_add(p.draws);
    }
    // `Live`: o conteúdo ao fim do quadro. Desenhos do último segmento: depois do último
    // recomeço de passe, ou o total menos os segmentos apagados pelas limpezas.
    let live_draws = match last_restart {
        Some(i) => passes[i..].iter().map(|p| p.draws).sum(),
        None => c.draws.saturating_sub(erasing.iter().map(|(_, e)| e.draws_before).sum()),
    };
    let after_scene_clear = first_relevant_at.is_some() && live_draws < INFORMATIVE_DRAWS;
    options[count] = SegmentOption { capture: Capture::Live, draws: live_draws, splittable: true, has_color: input.has_color, color_to_screen: input.color_to_screen, after_scene_clear, ..SegmentOption::default() };
    count += 1;
    input.segments = options;
    input.segment_count = count;
    input.segments_truncated = truncated;
}

/// O caminho da cor até a tela, pelo grafo de anexos/transferências coletado (S2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ColorPath {
    /// A candidata escreve cor direto no swapchain: mesma orientação por construção.
    Direct,
    BlitFlip,
    BlitNoFlip,
    CopyToScreen,
    ResolveToScreen,
    /// Há passe na tela sem transferência declarada: fullscreen amostrando (opaco — só
    /// arestas decidem; passo posterior).
    FullscreenOpaque,
    Unknown,
    /// Sinais declarados discordam (ex.: direto e blit com flip): abstém e loga.
    Conflict,
}

impl ColorPath {
    pub(crate) fn text(self) -> &'static str {
        match self {
            ColorPath::Direct => "direct",
            ColorPath::BlitFlip => "blit_flip",
            ColorPath::BlitNoFlip => "blit_no_flip",
            ColorPath::CopyToScreen => "copy_to_screen",
            ColorPath::ResolveToScreen => "resolve_to_screen",
            ColorPath::FullscreenOpaque => "fullscreen_opaque",
            ColorPath::Unknown => "unknown",
            ColorPath::Conflict => "conflict",
        }
    }

    /// Prova de orientação quando o caminho é declarado: `Some(true)` = upside-down.
    fn proof(self) -> Option<bool> {
        match self {
            ColorPath::BlitFlip => Some(true),
            ColorPath::Direct | ColorPath::BlitNoFlip | ColorPath::CopyToScreen | ColorPath::ResolveToScreen => Some(false),
            ColorPath::FullscreenOpaque | ColorPath::Unknown | ColorPath::Conflict => None,
        }
    }
}

/// Classifica o caminho da cor. Transferência para a tela é a apresentação final e manda
/// no rótulo; prova contraditória (flip e não-flip declarados no mesmo quadro) é conflito.
pub(crate) fn color_path(any_direct: bool, transfers: &[TransferRecord], screen_passes: &[ScreenPass]) -> ColorPath {
    let mut proof: Option<bool> = None;
    let mut path = ColorPath::Unknown;
    let mut conflict = false;
    let mut note = |value: bool, kind: ColorPath, priority: bool| {
        match proof {
            Some(prev) if prev != value => conflict = true,
            _ => {
                proof = Some(value);
                if priority || path == ColorPath::Unknown {
                    path = kind;
                }
            }
        }
    };
    if any_direct {
        note(false, ColorPath::Direct, false);
    }
    for t in transfers.iter().filter(|t| t.dst_to_screen) {
        match t.kind {
            "blit" if t.flip_y => note(true, ColorPath::BlitFlip, true),
            "blit" => note(false, ColorPath::BlitNoFlip, true),
            "copy" => note(false, ColorPath::CopyToScreen, true),
            "resolve" => note(false, ColorPath::ResolveToScreen, true),
            _ => {}
        }
    }
    if conflict {
        return ColorPath::Conflict;
    }
    if path != ColorPath::Unknown {
        return path;
    }
    if screen_passes.iter().any(|p| p.kind == ScreenKind::Pass && p.draws > 0) {
        ColorPath::FullscreenOpaque
    } else {
        ColorPath::Unknown
    }
}

/// O que a cascata atual fez neste quadro (para comparar, nunca para obedecer).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CascadeState {
    Manual,
    Automatic,
    Sticky,
    None,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct Cascade {
    pub chosen: Option<ipc::DepthSignature>,
    pub capture: Capture,
    pub reversed: Option<bool>,
    pub state: CascadeState,
    /// Candidata em uso é MSAA: o ponto da cascata é o resolve, segmento não comparável.
    pub msaa: bool,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct Input<'a> {
    pub frame: (u32, u32),
    pub candidates: &'a [CandidateInput],
    pub candidates_truncated: bool,
    /// O caminho da cor até a tela para uma cena que **não** desenha direto nela, e o de uma que desenha (ver `path_of`).
    pub path: ColorPath,
    pub direct_path: ColorPath,
    /// `VkSurfaceTransformFlagBitsKHR` (1 = IDENTITY, 0 = não sei).
    pub pre_transform: u32,
    pub cascade: Cascade,
}

impl Input<'_> {
    /// Desenhar direto na tela só prova a orientação da candidata que faz isso. No Haste quem desenha na tela é a interface, com uma
    /// profundidade própria: valendo para todas, ela "provava" que a cena (invertida no caminho) não estava de cabeça para baixo.
    fn path_of(&self, candidate: Option<&CandidateInput>) -> ColorPath {
        if candidate.is_some_and(|c| c.color_to_screen) { self.direct_path } else { self.path }
    }
}

/// Score de uma candidata com os componentes (para o diagnóstico calibrar depois).
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct CandidateScore {
    pub signature: ipc::DepthSignature,
    pub score_milli: i32,
    pub veto: Option<&'static str>,
    pub aspect_milli: i32,
    pub work_milli: i32,
    pub group_milli: i32,
    pub structure_milli: i32,
    pub stability_milli: i32,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Counters {
    pub frames: u64,
    pub informative: u64,
    pub candidate_agree: u64,
    pub candidate_diverge: u64,
    pub candidate_abstain: u64,
    pub segment_agree: u64,
    pub segment_diverge: u64,
    pub segment_abstain: u64,
    pub reversed_agree: u64,
    pub reversed_diverge: u64,
    pub reversed_abstain: u64,
    pub upside_decided: u64,
    pub upside_abstain: u64,
    pub manual_frames: u64,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Output {
    pub candidate: Dim<ipc::DepthSignature>,
    pub segment: Dim<Capture>,
    pub reversed: Dim<bool>,
    pub upside: Dim<bool>,
    pub path: ColorPath,
    pub scores: [Option<CandidateScore>; MAX_CANDIDATES],
    pub score_count: usize,
    pub counters: Counters,
    /// A chave de decisão mudou: logar uma linha estruturada (log de decisões, não de quadros; margem e contadores fora da chave, com o
    /// teto de [`ChangeLog`]).
    pub log_needed: bool,
    pub candidates_truncated: bool,
    pub candidate_diverges: bool,
    pub segment_diverges: bool,
    pub reversed_diverges: bool,
}

fn log_frac(value: u64, max: u64) -> f32 {
    if value == 0 || max == 0 {
        0.0
    } else {
        (1.0 + (value as f32 / max as f32).log10()).clamp(0.0, 1.0)
    }
}

#[derive(Debug, Clone, Copy)]
struct ScoreEntry {
    signature: ipc::DepthSignature,
    ewma: f32,
    streak: u32,
    present: bool,
}

/// O decisor shadow: estado por assinatura + uma histerese por dimensão. Vive na layer,
/// atrás de um `Mutex` pegado uma vez por quadro (no `end_frame`, nunca por desenho).
#[derive(Default)]
pub(crate) struct ShadowDecider {
    candidate: Hysteresis<ipc::DepthSignature>,
    segment: Hysteresis<Capture>,
    reversed: Hysteresis<bool>,
    upside: Hysteresis<bool>,
    /// Assinatura para a qual segmento/reversed/upside valem; trocou a candidata, eles resetam.
    orientation_for: Option<ipc::DepthSignature>,
    entries: [Option<ScoreEntry>; MAX_CANDIDATES],
    counters: Counters,
    absent_frames: u32,
    log: ChangeLog<Key>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Key {
    candidate_state: State,
    candidate: Option<ipc::DepthSignature>,
    segment_state: State,
    segment: Option<Capture>,
    reversed_state: State,
    reversed: Option<bool>,
    upside_state: State,
    upside: Option<bool>,
    path: ColorPath,
    cascade_chosen: Option<ipc::DepthSignature>,
    cascade_capture: Capture,
    cascade_reversed: Option<bool>,
    cascade_state: CascadeState,
}

impl ShadowDecider {
    pub(crate) fn step(&mut self, input: &Input<'_>) -> Output {
        self.counters.frames = self.counters.frames.saturating_add(1);
        let candidates = &input.candidates[..input.candidates.len().min(MAX_CANDIDATES)];
        let informative = candidates.iter().any(|c| c.veto().is_none() && c.draws >= INFORMATIVE_DRAWS);
        if informative {
            self.counters.informative = self.counters.informative.saturating_add(1);
            self.absent_frames = 0;
        } else {
            self.absent_frames = self.absent_frames.saturating_add(1);
            if self.absent_frames > FORGET_FRAMES {
                self.candidate.reset();
                self.segment.reset();
                self.reversed.reset();
                self.upside.reset();
                self.orientation_for = None;
                self.entries = [None; MAX_CANDIDATES];
                self.absent_frames = 0;
            }
        }

        // Scores (EWMA só em quadro informativo; fora dele, o último score vale para o
        // diagnóstico, mas nenhuma evidência nova entra).
        let mut scores: [Option<CandidateScore>; MAX_CANDIDATES] = [None; MAX_CANDIDATES];
        let mut ewma: [f32; MAX_CANDIDATES] = [0.0; MAX_CANDIDATES];
        if informative {
            self.update_entries(candidates);
            let max_vertices = candidates.iter().filter(|c| c.veto().is_none()).map(|c| c.vertices).max().unwrap_or(0);
            let max_draws = candidates.iter().filter(|c| c.veto().is_none()).map(|c| u64::from(c.draws)).max().unwrap_or(0);
            for (i, c) in candidates.iter().enumerate() {
                let streak = self.entry(c.signature).map_or(0, |e| e.streak);
                let (raw, mut score) = raw_score(c, input.frame, max_vertices, max_draws, streak);
                if c.veto().is_none() {
                    let entry = self.entry_mut(c.signature);
                    entry.ewma = if entry.streak <= 1 { raw } else { entry.ewma + 0.25 * (raw - entry.ewma) };
                    ewma[i] = entry.ewma;
                }
                score.score_milli = milli(ewma[i]);
                scores[i] = Some(score);
            }
        } else {
            for (i, c) in candidates.iter().enumerate() {
                let streak = self.entry(c.signature).map_or(0, |e| e.streak);
                let (_, mut score) = raw_score(c, input.frame, c.vertices, u64::from(c.draws), streak);
                ewma[i] = self.entry(c.signature).map_or(0.0, |e| e.ewma);
                score.score_milli = milli(ewma[i]);
                scores[i] = Some(score);
            }
        }

        // Candidata: vencedora é a de maior EWMA entre as não-vetadas.
        let mut ranked: [(usize, f32); MAX_CANDIDATES] = [(0, f32::NEG_INFINITY); MAX_CANDIDATES];
        let mut ranked_count = 0usize;
        for (i, c) in candidates.iter().enumerate() {
            if c.veto().is_none() {
                ranked[ranked_count] = (i, ewma[i]);
                ranked_count += 1;
            }
        }
        ranked[..ranked_count].sort_by(|a, b| b.1.total_cmp(&a.1));
        let incumbent_possible = self.candidate.incumbent.is_some_and(|sig| candidates.iter().any(|c| c.signature == sig && c.veto().is_none()));
        let candidate_dim = if !informative {
            // Evidência congelada: segura a incumbente ou abstém, sem contar adoção/troca.
            match self.candidate.incumbent {
                Some(sig) if incumbent_possible => Dim { state: State::Holding, value: Some(sig), challenger: None, margin_milli: 0, reason: "uninformative_frame", pending_frames: 0 },
                _ => Dim::abstain(0.0, if candidates.is_empty() { "no_candidate" } else { "uninformative_frame" }),
            }
        } else if ranked_count == 0 {
            self.candidate.step(None, false, CANDIDATE_ADOPT_MARGIN, CANDIDATE_SWITCH_MARGIN, CANDIDATE_ADOPT_FRAMES, CANDIDATE_SWITCH_FRAMES)
        } else {
            let (top_i, top_score) = ranked[0];
            let second = if ranked_count > 1 { ranked[1].1 } else { 0.0 };
            let margin = top_score - second;
            if top_score < CANDIDATE_MIN_SCORE {
                let mut dim = self.candidate.step(None, incumbent_possible, CANDIDATE_ADOPT_MARGIN, CANDIDATE_SWITCH_MARGIN, CANDIDATE_ADOPT_FRAMES, CANDIDATE_SWITCH_FRAMES);
                if dim.state == State::Abstain {
                    dim.reason = "score_below_minimum";
                    dim.margin_milli = milli(margin);
                    dim.challenger = Some(candidates[top_i].signature);
                }
                dim
            } else {
                self.candidate.step(Some((candidates[top_i].signature, margin)), incumbent_possible, CANDIDATE_ADOPT_MARGIN, CANDIDATE_SWITCH_MARGIN, CANDIDATE_ADOPT_FRAMES, CANDIDATE_SWITCH_FRAMES)
            }
        };

        // Segmento/reversed/upside valem para a candidata decidida; trocou, resetam.
        let decided_sig = candidate_dim.decided();
        if decided_sig != self.orientation_for {
            self.segment.reset();
            self.reversed.reset();
            self.upside.reset();
            self.orientation_for = decided_sig;
        }
        let decided_input = decided_sig.and_then(|sig| candidates.iter().find(|c| c.signature == sig));
        let (segment_dim, reversed_dim, upside_dim) = match decided_input {
            None => (
                Dim::abstain(0.0, "candidate_abstain"),
                Dim::abstain(0.0, "candidate_abstain"),
                Dim::abstain(0.0, "candidate_abstain"),
            ),
            Some(c) => {
                if informative {
                    (self.segment_step(c), self.reversed_step(c), self.upside_step(c, input))
                } else {
                    (
                        hold_or_abstain(&self.segment),
                        hold_or_abstain(&self.reversed),
                        hold_or_abstain(&self.upside),
                    )
                }
            }
        };

        // Comparação com a cascata (contadores só em quadro informativo; manual não é erro).
        let mut candidate_diverges = false;
        let mut segment_diverges = false;
        let mut reversed_diverges = false;
        if informative {
            if input.cascade.state == CascadeState::Manual {
                self.counters.manual_frames = self.counters.manual_frames.saturating_add(1);
            }
            match candidate_dim.decided() {
                Some(sig) if Some(sig) == input.cascade.chosen => self.counters.candidate_agree += 1,
                Some(_) => {
                    candidate_diverges = input.cascade.state != CascadeState::Manual;
                    if candidate_diverges {
                        self.counters.candidate_diverge += 1;
                    }
                }
                None if input.cascade.chosen.is_some() => {
                    candidate_diverges = true;
                    self.counters.candidate_abstain += 1;
                }
                None => self.counters.candidate_agree += 1,
            }
            if !input.cascade.msaa && input.cascade.capture != Capture::PassAll {
                match segment_dim.decided() {
                    Some(capture) if capture == input.cascade.capture => self.counters.segment_agree += 1,
                    Some(_) => {
                        segment_diverges = true;
                        self.counters.segment_diverge += 1;
                    }
                    None if input.cascade.capture != Capture::None => {
                        segment_diverges = true;
                        self.counters.segment_abstain += 1;
                    }
                    None => self.counters.segment_agree += 1,
                }
            }
            match (reversed_dim.decided(), input.cascade.reversed) {
                (Some(a), Some(b)) if a == b => self.counters.reversed_agree += 1,
                (Some(_), Some(_)) => {
                    reversed_diverges = true;
                    self.counters.reversed_diverge += 1;
                }
                (None, Some(_)) => {
                    reversed_diverges = true;
                    self.counters.reversed_abstain += 1;
                }
                _ => {}
            }
            if upside_dim.decided().is_some() {
                self.counters.upside_decided += 1;
            } else {
                self.counters.upside_abstain += 1;
            }
        }

        let key = Key {
            candidate_state: candidate_dim.state,
            candidate: candidate_dim.value,
            segment_state: segment_dim.state,
            segment: segment_dim.value,
            reversed_state: reversed_dim.state,
            reversed: reversed_dim.value,
            upside_state: upside_dim.state,
            upside: upside_dim.value,
            path: input.path_of(decided_input),
            cascade_chosen: input.cascade.chosen,
            cascade_capture: input.cascade.capture,
            cascade_reversed: input.cascade.reversed,
            cascade_state: input.cascade.state,
        };
        let log_needed = self.log.due(&key, self.counters.frames);
        Output {
            candidate: candidate_dim,
            segment: segment_dim,
            reversed: reversed_dim,
            upside: upside_dim,
            path: input.path_of(decided_input),
            scores,
            score_count: candidates.len(),
            counters: self.counters,
            log_needed,
            candidates_truncated: input.candidates_truncated,
            candidate_diverges,
            segment_diverges,
            reversed_diverges,
        }
    }

    fn entry(&self, signature: ipc::DepthSignature) -> Option<&ScoreEntry> {
        self.entries.iter().flatten().find(|e| e.signature == signature)
    }

    fn entry_mut(&mut self, signature: ipc::DepthSignature) -> &mut ScoreEntry {
        if let Some(i) = self.entries.iter().position(|e| e.is_some_and(|e| e.signature == signature)) {
            return self.entries[i].as_mut().expect("posição conferida");
        }
        let slot = self.entries.iter().position(|e| e.is_none() || e.is_some_and(|e| !e.present)).unwrap_or(0);
        self.entries[slot] = Some(ScoreEntry { signature, ewma: 0.0, streak: 1, present: true });
        self.entries[slot].as_mut().expect("vaga preenchida")
    }

    fn update_entries(&mut self, candidates: &[CandidateInput]) {
        for entry in self.entries.iter_mut().flatten() {
            entry.present = false;
        }
        for c in candidates {
            if c.veto().is_some() {
                continue;
            }
            // Entrada nova nasce com streak 1 (em `entry_mut`); existente soma.
            let existed = self.entry(c.signature).is_some();
            let entry = self.entry_mut(c.signature);
            if existed {
                entry.streak = if entry.present { entry.streak } else { entry.streak.saturating_add(1) };
            }
            entry.present = true;
        }
        for entry in self.entries.iter_mut().flatten() {
            if !entry.present {
                entry.streak = 0;
            }
        }
    }

    fn segment_step(&mut self, c: &CandidateInput) -> Dim<Capture> {
        let options = &c.segments[..c.segment_count.min(MAX_SEGMENTS)];
        if options.is_empty() {
            return Dim::abstain(0.0, "no_segment");
        }
        // Ponto não-partível é impossível de capturar (veto, como candidata impossível):
        // ele pontua como sinal de onde a cena termina, mas não pode ser o segmento
        // decidido — o fallback partível anterior é quem pode vencer (Rocket League).
        let max_draws = options.iter().map(|o| u64::from(o.draws)).max().unwrap_or(0);
        let mut ranked: [(usize, f32); MAX_SEGMENTS] = [(0, f32::NEG_INFINITY); MAX_SEGMENTS];
        let mut ranked_count = 0usize;
        for (i, o) in options.iter().enumerate() {
            if o.splittable {
                ranked[ranked_count] = (i, segment_score(o, max_draws));
                ranked_count += 1;
            }
        }
        if ranked_count == 0 {
            return Dim::abstain(0.0, "no_splittable_segment");
        }
        ranked[..ranked_count].sort_by(|a, b| b.1.total_cmp(&a.1));
        let (top_i, top_score) = ranked[0];
        let second = if ranked_count > 1 { ranked[1].1 } else { 0.0 };
        let incumbent_possible = self.segment.incumbent.is_some_and(|capture| options.iter().any(|o| o.capture == capture));
        self.segment.step(Some((options[top_i].capture, top_score - second)), incumbent_possible, SEGMENT_ADOPT_MARGIN, SEGMENT_SWITCH_MARGIN, SEGMENT_FRAMES, SEGMENT_FRAMES)
    }

    fn reversed_step(&mut self, c: &CandidateInput) -> Dim<bool> {
        let score = reversed_score(c);
        let winner = if score >= REVERSED_MARGIN {
            Some((true, score))
        } else if score <= -REVERSED_MARGIN {
            Some((false, -score))
        } else {
            None
        };
        let mut dim = self.reversed.step(winner, true, REVERSED_MARGIN, ORIENTATION_SWITCH_MARGIN, ORIENTATION_ADOPT_FRAMES, ORIENTATION_SWITCH_FRAMES);
        if dim.state == State::Abstain {
            dim.reason = if c.greater == 0 && c.less == 0 && c.first_clear.is_none() { "no_votes" } else { "tie_or_weak_votes" };
            dim.margin_milli = milli(score.abs());
        }
        dim
    }

    fn upside_step(&mut self, c: &CandidateInput, input: &Input<'_>) -> Dim<bool> {
        let (score, reason) = upside_score(c, input);
        let winner = if score >= UPSIDE_MARGIN {
            Some((true, score))
        } else if score <= -UPSIDE_MARGIN {
            Some((false, -score))
        } else {
            None
        };
        let mut dim = self.upside.step(winner, true, UPSIDE_MARGIN, ORIENTATION_SWITCH_MARGIN, ORIENTATION_ADOPT_FRAMES, ORIENTATION_SWITCH_FRAMES);
        if dim.state == State::Abstain {
            dim.reason = reason;
            dim.margin_milli = milli(score.abs());
        }
        dim
    }
}

fn hold_or_abstain<T: Copy + PartialEq>(hysteresis: &Hysteresis<T>) -> Dim<T> {
    match hysteresis.incumbent {
        Some(value) => Dim { state: State::Holding, value: Some(value), challenger: None, margin_milli: 0, reason: "uninformative_frame", pending_frames: 0 },
        None => Dim::abstain(0.0, "uninformative_frame"),
    }
}

/// Score bruto da candidata e seus componentes limitados (pesos do adendo §1.3 para os
/// sinais que existem; nome/arestas/write-test ausentes valem 0).
fn raw_score(c: &CandidateInput, frame: (u32, u32), max_vertices: u64, max_draws: u64, streak: u32) -> (f32, CandidateScore) {
    let veto = c.veto();
    // Aspecto/escala suaves: FSR 50% perde ~0,18 para tamanho cheio, não a vida.
    let aspect = if frame.0 == 0 || frame.1 == 0 || c.width == 0 || c.height == 0 {
        0.6
    } else {
        let aspect_err = ((c.width as f32 / c.height as f32) / (frame.0 as f32 / frame.1 as f32)).ln().abs();
        let aspect_score = (1.0 - aspect_err / std::f32::consts::LN_2).clamp(0.0, 1.0);
        let scale = ((c.width as f32 * c.height as f32) / (frame.0 as f32 * frame.1 as f32)).sqrt();
        let scale_score = (1.0 - scale.log2().abs() / 2.0).clamp(0.0, 1.0);
        1.2 * (0.7 * aspect_score + 0.3 * scale_score)
    };
    let work = log_frac(c.vertices, max_vertices) + 0.5 * log_frac(u64::from(c.draws), max_draws);
    // Grupo correlacionado com teto: cor na tela e cópia da engine dizem "é a cena" pela
    // mesma causa; juntas não viram certeza tripla.
    let color: f32 = if c.color_to_screen { 1.6 } else if c.has_color { 0.8 } else { 0.0 };
    let group = (color + if c.engine_copy { 1.8 } else { 0.0 }).min(2.5);
    let mut structure = 0.0f32;
    if c.viewport_changes >= 4 {
        structure -= 0.8; // viewport por cascata: atlas de sombras
    } else if c.viewport_changes >= 2 {
        structure -= 0.5;
    }
    if c.area_offset_nonzero {
        structure -= 0.3; // sub-retângulo deslocado
    }
    if c.area.0 > 0 && c.area.1 > 0 && (c.area.0 as f32) < 0.8 * c.width as f32 && (c.area.1 as f32) < 0.8 * c.height as f32 {
        structure -= 0.5; // área efetiva é fração da imagem
    }
    structure = structure.max(-0.8);
    if c.samples > 1 {
        structure -= 0.2;
    }
    if frame.0 > 0 && frame.1 > 0 && c.width > 0 && c.height > 0 {
        let scale = ((c.width as f32 * c.height as f32) / (frame.0 as f32 * frame.1 as f32)).sqrt();
        if scale < 0.35 {
            structure -= 0.3;
        }
    }
    let stability = 0.5 * (streak.min(30) as f32 / 30.0);
    let total = if veto.is_some() { 0.0 } else { (aspect + work + group + structure + stability).clamp(-2.0, 6.0) };
    (
        total,
        CandidateScore {
            signature: c.signature,
            score_milli: milli(total),
            veto,
            aspect_milli: milli(aspect),
            work_milli: milli(work),
            group_milli: milli(group),
            structure_milli: milli(structure),
            stability_milli: milli(stability),
        },
    )
}

fn segment_score(o: &SegmentOption, max_draws: u64) -> f32 {
    let mut score = log_frac(u64::from(o.draws), max_draws);
    score += if o.splittable { 0.8 } else { -1.5 };
    if o.color_to_screen {
        score += 0.8;
    } else if o.has_color {
        score += 0.4;
    }
    if o.first_relevant {
        score += 1.2;
    }
    if o.late_relevant {
        score -= 0.5;
    }
    if o.stale {
        score -= 0.4;
    }
    if o.after_scene_clear {
        score -= 0.8;
    }
    score.clamp(-2.0, 4.0)
}

/// Reversed: votos de compare (por desenho — write/test e ponderação por vértice não são
/// coletados) com teto 1,5 + valor de limpeza ±1,0; grupo clampado em ±2,5. Empate = 0.
fn reversed_score(c: &CandidateInput) -> f32 {
    let votes = if c.greater + c.less > 0 {
        1.5 * (c.greater as f32 - c.less as f32) / (c.greater + c.less) as f32
    } else {
        0.0
    };
    let clear = match c.first_clear {
        Some(v) if v <= 0.01 => 1.0,
        Some(v) if v >= 0.99 => -1.0,
        _ => 0.0,
    };
    (votes + clear).clamp(-2.5, 2.5)
}

/// Upside-down intrínseco: caminho da cor declarado decide sozinho (±3); viewport negativo
/// (+0,8, absoluto — o do passe final não é coletado) e `preTransform` não-identidade
/// (+0,3, fraco em desktop) juntos **não** passam da margem: sem prova geométrica, abstém
/// até a métrica de arestas (passo posterior).
fn upside_score(c: &CandidateInput, input: &Input<'_>) -> (f32, &'static str) {
    let path = input.path_of(Some(c));
    if let Some(upside) = path.proof() {
        return (if upside { 3.0 } else { -3.0 }, "declared_color_path");
    }
    if path == ColorPath::Conflict {
        return (0.0, "conflicting_color_path");
    }
    let mut score = 0.0;
    if c.viewport_negative {
        score += 0.8;
    }
    if input.pre_transform != 0 && input.pre_transform != 1 {
        score += 0.3;
    }
    let reason = match path {
        ColorPath::FullscreenOpaque => "opaque_fullscreen_path",
        _ => "weak_evidence",
    };
    (score, reason)
}

#[cfg(test)]
mod tests {
    use super::super::observe::{ColorAttachment, ImageInfo};
    use super::*;
    use std::collections::HashMap;

    fn info(w: u32, h: u32, format: i32, samples: u32) -> ImageInfo {
        ImageInfo { width: w, height: h, format, samples, sampled: true, usage: 32, mip_levels: 1, array_layers: 1 }
    }

    fn pass(image: u64, draws: u32, vertices: u64) -> PassRecord {
        PassRecord { image, draws, vertices, area: (1920, 1080), ..PassRecord::default() }
    }

    /// Constrói candidatas pelo mesmo caminho da caracterização da fase 4
    /// (`FrameStats::candidates`) e agrega os sinais do shadow por cima.
    fn inputs(passes: &[PassRecord], infos: &[(u64, ImageInfo)], clears: &[ClearRecord], transfers: &[TransferRecord], screen: (u32, u32)) -> Vec<CandidateInput> {
        let infos: HashMap<u64, ImageInfo> = infos.iter().copied().collect();
        let mut stats = super::super::observe::FrameStats::default();
        stats.merge(passes, &infos);
        if !clears.is_empty() {
            stats.merge_clears(clears, &infos);
        }
        stats.merge_transfers(transfers);
        let candidates = stats.candidates(screen, &HashMap::new());
        candidates.iter().map(|c| candidate_input(c, stats.passes_of(c.image), &stats.clears, &stats.transfers)).collect()
    }

    fn cascade_none() -> Cascade {
        Cascade { chosen: None, capture: Capture::None, reversed: None, state: CascadeState::None, msaa: false }
    }

    /// Roda o mesmo quadro `frames` vezes (quadro sintético estável) e devolve a última saída.
    fn run(decider: &mut ShadowDecider, candidates: &[CandidateInput], frames: u32) -> Output {
        run_with(decider, candidates, frames, ColorPath::Unknown, cascade_none())
    }

    fn run_with(decider: &mut ShadowDecider, candidates: &[CandidateInput], frames: u32, path: ColorPath, cascade: Cascade) -> Output {
        let mut out = None;
        for _ in 0..frames {
            out = Some(decider.step(&Input { frame: (1920, 1080), candidates, candidates_truncated: false, path, direct_path: path, pre_transform: 1, cascade }));
        }
        out.expect("ao menos um quadro")
    }

    #[test]
    fn fsr_50_percent_is_decided_not_vetoed() {
        // Caracterização: cascata rejeita 50% (`unusable`); shadow trata área como sinal suave.
        let c = inputs(&[pass(1, 200, 50_000)], &[(1, info(960, 540, 129, 1))], &[], &[], (1920, 1080));
        let mut d = ShadowDecider::default();
        let out = run(&mut d, &c, 40);
        assert_eq!(out.candidate.state, State::Decided, "{out:?}");
        assert_eq!(out.candidate.decided(), Some(c[0].signature));
        assert!(out.candidate.margin_milli >= 1200, "margem {}", out.candidate.margin_milli);
        assert_eq!(out.segment.decided(), Some(Capture::Live));
    }

    #[test]
    fn shadow_atlas_abstains_without_structure_and_loses_with_it() {
        // Caracterização como está (sem sinais de estrutura): atlas 16:9 vence a cascata
        // pelos vértices; o shadow não tem evidência para separar e abstém com margem.
        let infos = [(1, info(1920, 1080, 126, 1)), (2, info(1920, 1080, 129, 1))];
        let c = inputs(&[pass(1, 500, 900_000), pass(2, 200, 100_000)], &infos, &[], &[], (1920, 1080));
        let mut d = ShadowDecider::default();
        let out = run(&mut d, &c, 40);
        assert_eq!(out.candidate.state, State::Abstain, "{out:?}");
        assert_eq!(out.candidate.reason, "margin_below_adoption");
        assert!(out.candidate.margin_milli > 800 && out.candidate.margin_milli < 1200, "margem {}", out.candidate.margin_milli);
        // Com estrutura (viewport por cascata no atlas, cor na tela na cena), a cena decide.
        let mut atlas = pass(1, 500, 900_000);
        atlas.viewport.changes = 4;
        atlas.viewport.source = super::super::observe::ViewportSource::Dynamic;
        let mut scene = pass(2, 200, 100_000);
        scene.colors[0] = ColorAttachment { format: 44, load: LoadOp::Clear, store: super::super::observe::StoreOp::Store, to_screen: true, resolve: false, image: 0 };
        scene.color_count = 1;
        let c = inputs(&[atlas, scene], &infos, &[], &[], (1920, 1080));
        let mut d = ShadowDecider::default();
        let out = run(&mut d, &c, 40);
        assert_eq!(out.candidate.decided(), Some(c[1].signature), "{out:?}");
    }

    #[test]
    fn deferred_prepass_abstains_until_color_separates() {
        let infos = [(1, info(1920, 1080, 129, 1)), (2, info(1920, 1080, 129, 1))];
        let c = inputs(&[pass(1, 300, 200_000), pass(2, 200, 150_000)], &infos, &[], &[], (1920, 1080));
        let mut d = ShadowDecider::default();
        let out = run(&mut d, &c, 40);
        assert_eq!(out.candidate.state, State::Abstain, "pré-passe × cena sem cor: margem pequena demais {out:?}");
        // Cena escreve cor na tela, pré-passe não: a cena decide.
        let mut scene = pass(2, 200, 150_000);
        scene.colors[0] = ColorAttachment { format: 44, load: LoadOp::Load, store: super::super::observe::StoreOp::Store, to_screen: true, resolve: false, image: 0 };
        scene.color_count = 1;
        let c = inputs(&[pass(1, 300, 200_000), scene], &infos, &[], &[], (1920, 1080));
        let mut d = ShadowDecider::default();
        let out = run(&mut d, &c, 40);
        assert_eq!(out.candidate.decided(), Some(c[1].signature), "{out:?}");
    }

    #[test]
    fn sober_alternating_abstains_and_incumbent_holds() {
        let infos = [(1, info(1920, 1080, 129, 1)), (2, info(1920, 1080, 129, 1))];
        let a = inputs(&[pass(1, 100, 9000), pass(2, 90, 8000)], &infos, &[], &[], (1920, 1080));
        let b = inputs(&[pass(1, 90, 8000), pass(2, 100, 9000)], &infos, &[], &[], (1920, 1080));
        // Alternando desde o início: EWMA converge para empate, nunca adota.
        let mut d = ShadowDecider::default();
        let mut out = None;
        for i in 0..60 {
            out = Some(run(&mut d, if i % 2 == 0 { &a } else { &b }, 1));
        }
        let out = out.unwrap();
        assert_eq!(out.candidate.state, State::Abstain, "{out:?}");
        assert!(out.candidate.margin_milli.abs() < 300, "margem {}", out.candidate.margin_milli);
        // Incumbente adotada com evidência forte segura a alternância fraca (holding).
        let strong = inputs(&[pass(1, 400, 90_000), pass(2, 90, 8000)], &infos, &[], &[], (1920, 1080));
        let mut d = ShadowDecider::default();
        let adopted = run(&mut d, &strong, 40);
        assert_eq!(adopted.candidate.decided(), Some(a[0].signature));
        let mut out = None;
        for i in 0..60 {
            out = Some(run(&mut d, if i % 2 == 0 { &a } else { &b }, 1));
        }
        let out = out.unwrap();
        assert_eq!(out.candidate.decided(), Some(a[0].signature), "incumbente segura {out:?}");
    }

    #[test]
    fn compare_tie_abstains_reversed() {
        let infos = [(1, info(1920, 1080, 129, 1))];
        let mut p = pass(1, 100, 10_000);
        p.greater = 50;
        p.less = 50;
        p.clear_depth = Some(0.5);
        let c = inputs(&[p], &infos, &[], &[], (1920, 1080));
        let mut d = ShadowDecider::default();
        let out = run(&mut d, &c, 40);
        assert_eq!(out.candidate.state, State::Decided);
        assert_eq!(out.reversed.state, State::Abstain, "empate abstém, não vira normal {out:?}");
        assert_eq!(out.reversed.reason, "tie_or_weak_votes");
        // 60/40 também é fraco; 90/10 decide.
        p.greater = 60;
        p.less = 40;
        let c = inputs(&[p], &infos, &[], &[], (1920, 1080));
        let mut d = ShadowDecider::default();
        assert_eq!(run(&mut d, &c, 40).reversed.state, State::Abstain);
        p.greater = 90;
        p.less = 10;
        let c = inputs(&[p], &infos, &[], &[], (1920, 1080));
        let mut d = ShadowDecider::default();
        let out = run(&mut d, &c, 40);
        assert_eq!(out.reversed.decided(), Some(true), "{out:?}");
        assert!(out.reversed.margin_milli >= 750);
    }

    fn clears_of(image: u64, events: &[(u32, bool)]) -> Vec<ClearRecord> {
        events
            .iter()
            .enumerate()
            .map(|(i, (draws, splittable))| ClearRecord { image, kind: super::super::observe::ClearKind::Attachments, depth: true, counted: true, draws_before: *draws, splittable: *splittable, seq: i as u32 + 1, ..Default::default() })
            .collect()
    }

    #[test]
    fn segment_a_hat_rocket_partial_and_menu() {
        let infos = [(1, info(1920, 1080, 129, 1))];
        // A Hat in Time: primeira relevante (clear:2) vence a maior tardia.
        let events = [(0, true), (333, true), (2, true), (13, true), (2, true), (2, true), (1143, true)];
        let c = inputs(&[pass(1, 1500, 100_000)], &infos, &clears_of(1, &events), &[], (1920, 1080));
        let mut d = ShadowDecider::default();
        let out = run(&mut d, &c, 40);
        assert_eq!(out.segment.decided(), Some(Capture::Clear(2)), "{out:?}");
        // Rocket League: limpeza da cena não-partível; vale a do começo (atraso declarado).
        let c = inputs(&[pass(1, 300, 100_000)], &infos, &clears_of(1, &[(0, true), (276, false)]), &[], (1920, 1080));
        let mut d = ShadowDecider::default();
        let out = run(&mut d, &c, 40);
        assert_eq!(out.segment.decided(), Some(Capture::Clear(1)), "{out:?}");
        // Clear parcial grande não delimita segmento (D10): live.
        let partial = [ClearRecord { image: 1, kind: super::super::observe::ClearKind::Attachments, depth: true, partial: true, counted: true, draws_before: 500, splittable: true, seq: 1, ..Default::default() }];
        let c = inputs(&[pass(1, 600, 100_000)], &infos, &partial, &[], (1920, 1080));
        let mut d = ShadowDecider::default();
        let out = run(&mut d, &c, 40);
        assert_eq!(out.segment.decided(), Some(Capture::Live), "{out:?}");
        // Menu → cena: o segmento da cena é o último (live), não o passe do menu.
        let mut menu = pass(1, 10, 1000);
        menu.load = LoadOp::Clear;
        let mut scene = pass(1, 300, 100_000);
        scene.load = LoadOp::Clear;
        let c = inputs(&[menu, scene], &infos, &[], &[], (1920, 1080));
        let mut d = ShadowDecider::default();
        let out = run(&mut d, &c, 40);
        assert_eq!(out.segment.decided(), Some(Capture::Live), "{out:?}");
    }

    #[test]
    fn msaa_veto_is_only_the_impossible_one() {
        let mut no_sampled = info(1920, 1080, 129, 4);
        no_sampled.sampled = false;
        let c = inputs(&[pass(1, 200, 50_000)], &[(1, no_sampled)], &[], &[], (1920, 1080));
        let mut d = ShadowDecider::default();
        let out = run(&mut d, &c, 40);
        assert_eq!(out.candidate.state, State::Abstain);
        assert_eq!(out.scores[0].and_then(|s| s.veto), Some("msaa_without_sampled"));
        // MSAA amostrável decide (penalidade suave de 0,2, não veto).
        let c = inputs(&[pass(1, 200, 50_000)], &[(1, info(1920, 1080, 124, 4))], &[], &[], (1920, 1080));
        let mut d = ShadowDecider::default();
        assert_eq!(run(&mut d, &c, 40).candidate.state, State::Decided);
        // Quadrada sozinha: sem veto, mas score abaixo do mínimo abstém.
        let c = inputs(&[pass(1, 500, 900_000)], &[(1, info(2048, 2048, 126, 1))], &[], &[], (1920, 1080));
        let mut d = ShadowDecider::default();
        let out = run(&mut d, &c, 40);
        assert_eq!(out.candidate.state, State::Abstain, "{out:?}");
        assert_eq!(out.candidate.reason, "score_below_minimum");
        assert_eq!(out.scores[0].and_then(|s| s.veto), None);
    }

    #[test]
    fn upside_declared_paths_decide_opaque_abstains() {
        let infos = [(1, info(1920, 1080, 129, 1))];
        let c = inputs(&[pass(1, 200, 50_000)], &infos, &[], &[], (1920, 1080));
        for (path, expected) in [(ColorPath::Direct, Some(false)), (ColorPath::BlitFlip, Some(true)), (ColorPath::BlitNoFlip, Some(false)), (ColorPath::CopyToScreen, Some(false))] {
            let mut d = ShadowDecider::default();
            let out = run_with(&mut d, &c, 40, path, cascade_none());
            assert_eq!(out.upside.decided(), expected, "{path:?} {out:?}");
            assert!(out.upside.margin_milli >= 3000);
        }
        // Fullscreen opaco + viewport negativo: evidência fraca, abstém (arestas depois).
        let mut p = pass(1, 200, 50_000);
        p.viewport = super::super::observe::ViewportInfo { x: 0.0, y: 1080.0, width: 1920.0, height: -1080.0, source: super::super::observe::ViewportSource::Dynamic, changes: 1 };
        let c = inputs(&[p], &infos, &[], &[], (1920, 1080));
        let mut d = ShadowDecider::default();
        let out = run_with(&mut d, &c, 40, ColorPath::FullscreenOpaque, cascade_none());
        assert_eq!(out.upside.state, State::Abstain, "{out:?}");
        assert_eq!(out.upside.reason, "opaque_fullscreen_path");
        assert_eq!(out.upside.margin_milli, 800);
        // Conflito declarado abstém.
        let mut d = ShadowDecider::default();
        let out = run_with(&mut d, &c, 40, ColorPath::Conflict, cascade_none());
        assert_eq!(out.upside.state, State::Abstain);
        assert_eq!(out.upside.reason, "conflicting_color_path");
    }

    /// Haste: a cena vai para uma imagem intermediária e a interface, com outra profundidade, desenha direto na tela.
    #[test]
    fn the_interface_on_screen_does_not_prove_the_orientation_of_the_scene() {
        let (mut scene, mut ui) = (pass(1, 350, 1_500_000), pass(2, 20, 500));
        scene.colors[0] = ColorAttachment { format: 97, load: LoadOp::DontCare, store: super::super::observe::StoreOp::Store, to_screen: false, resolve: false, image: 0 };
        scene.color_count = 1;
        ui.colors[0] = ColorAttachment { format: 50, load: LoadOp::Load, store: super::super::observe::StoreOp::Store, to_screen: true, resolve: false, image: 0 };
        ui.color_count = 1;
        // A Unity copia a profundidade da cena para os próprios efeitos.
        let engine_copy = TransferRecord { kind: "copy", src: 1, dst: 9, src_is_depth: true, ..Default::default() };
        let c = inputs(&[scene, ui], &[(1, info(1920, 1080, 130, 1)), (2, info(1920, 1080, 130, 1))], &[], &[engine_copy], (1920, 1080));
        assert!(c.iter().any(|c| c.color_to_screen), "a interface está na tela");
        let mut d = ShadowDecider::default();
        let mut out = None;
        for _ in 0..40 {
            out = Some(d.step(&Input { frame: (1920, 1080), candidates: &c, candidates_truncated: false, path: ColorPath::FullscreenOpaque, direct_path: ColorPath::Direct, pre_transform: 1, cascade: cascade_none() }));
        }
        let out = out.expect("rodou");
        let chosen = c.iter().find(|x| Some(x.signature) == out.candidate.decided()).unwrap_or_else(|| panic!("a cena devia ser decidida: {out:?}"));
        assert!(!chosen.color_to_screen, "{out:?}");
        assert_eq!((out.upside.state, out.upside.reason, out.path), (State::Abstain, "opaque_fullscreen_path", ColorPath::FullscreenOpaque), "{out:?}");
    }

    #[test]
    fn color_path_classification() {
        let blit_flip = TransferRecord { kind: "blit", dst: 9, flip_y: true, dst_to_screen: true, ..Default::default() };
        let copy = TransferRecord { kind: "copy", dst: 9, dst_to_screen: true, ..Default::default() };
        let screen_pass = [ScreenPass { kind: ScreenKind::Pass, load: LoadOp::DontCare, draws: 1 }];
        assert_eq!(color_path(true, &[], &[]), ColorPath::Direct);
        assert_eq!(color_path(false, &[blit_flip], &[]), ColorPath::BlitFlip);
        assert_eq!(color_path(false, &[copy], &[]), ColorPath::CopyToScreen);
        assert_eq!(color_path(true, &[blit_flip], &[]), ColorPath::Conflict);
        assert_eq!(color_path(false, &[], &screen_pass), ColorPath::FullscreenOpaque);
        assert_eq!(color_path(false, &[], &[]), ColorPath::Unknown);
    }

    #[test]
    fn hysteresis_adoption_and_switch_need_margin_and_k() {
        let mut h: Hysteresis<u32> = Hysteresis::default();
        // Margem abaixo da adoção: abstém para sempre.
        for _ in 0..50 {
            assert_eq!(h.step(Some((1, 1.0)), true, 1.2, 2.0, 8, 30).state, State::Abstain);
        }
        // Adoção: 7 quadros adotando, o 8º decide.
        for i in 1..8 {
            let dim = h.step(Some((1, 1.5)), true, 1.2, 2.0, 8, 30);
            assert_eq!((dim.state, dim.pending_frames), (State::Adopting, i));
            assert_eq!(dim.decided(), None);
        }
        assert_eq!(h.step(Some((1, 1.5)), true, 1.2, 2.0, 8, 30).decided(), Some(1));
        // Desafiante abaixo da margem de troca: segura.
        assert_eq!(h.step(Some((2, 1.9)), true, 1.2, 2.0, 8, 30).state, State::Holding);
        // Desafiante acima: 29 quadros switching segurando a incumbente, o 30º troca.
        for _ in 0..29 {
            let dim = h.step(Some((2, 2.5)), true, 1.2, 2.0, 8, 30);
            assert_eq!(dim.state, State::Switching);
            assert_eq!(dim.decided(), Some(1));
        }
        assert_eq!(h.step(Some((2, 2.5)), true, 1.2, 2.0, 8, 30).decided(), Some(2));
        // Incumbente impossível cai na hora e o vencedor volta ao caminho de adoção.
        let dim = h.step(Some((3, 2.5)), false, 1.2, 2.0, 8, 30);
        assert_eq!(dim.state, State::Adopting);
        assert_eq!(dim.decided(), None);
    }

    #[test]
    fn resize_adoption_is_delayed_and_divergence_is_counted() {
        let before = inputs(&[pass(1, 200, 50_000)], &[(1, info(1920, 1080, 129, 1))], &[], &[], (1920, 1080));
        let after = inputs(&[pass(7, 200, 50_000)], &[(7, info(1280, 720, 129, 1))], &[], &[], (1280, 720));
        let mut d = ShadowDecider::default();
        assert_eq!(run(&mut d, &before, 40).candidate.state, State::Decided);
        // Resize: assinatura nova, incumbente sumiu — cascata troca na hora, shadow adota em K.
        let cascade = Cascade { chosen: Some(after[0].signature), capture: Capture::Live, reversed: Some(false), state: CascadeState::Automatic, msaa: false };
        let first = run_with(&mut d, &after, 1, ColorPath::Unknown, cascade);
        assert_eq!(first.candidate.state, State::Adopting, "{first:?}");
        assert!(first.candidate_diverges);
        let settled = run_with(&mut d, &after, 40, ColorPath::Unknown, cascade);
        assert_eq!(settled.candidate.decided(), Some(after[0].signature));
        assert!(!settled.candidate_diverges);
        assert!(settled.counters.candidate_abstain >= 1);
        assert!(settled.counters.candidate_agree >= 1);
    }

    #[test]
    fn uninformative_frames_freeze_evidence() {
        let scene = inputs(&[pass(1, 200, 50_000)], &[(1, info(1920, 1080, 129, 1))], &[], &[], (1920, 1080));
        let menu = inputs(&[pass(1, 10, 1000)], &[(1, info(1920, 1080, 129, 1))], &[], &[], (1920, 1080));
        let mut d = ShadowDecider::default();
        assert_eq!(run(&mut d, &scene, 40).candidate.state, State::Decided);
        let out = run(&mut d, &menu, 100);
        assert_eq!(out.candidate.state, State::Holding, "menu não apaga a decisão {out:?}");
        assert_eq!(out.candidate.reason, "uninformative_frame");
        // Sem decisão prévia, menu abstém.
        let mut d = ShadowDecider::default();
        assert_eq!(run(&mut d, &menu, 40).candidate.state, State::Abstain);
    }
    /// Tabela shadow × cascata nos cenários da caracterização (quadro estável, 40 quadros):
    /// registra decisão/abstenção e margem de cada cenário. Não afirma acerto em jogo real —
    /// é a rede que mostra o que o shadow faria antes de ele mandar em qualquer coisa.
    #[test]
    fn shadow_characterization_table() {
        let scene_infos = [(1, info(1920, 1080, 129, 1))];
        let mut rows: Vec<String> = Vec::new();
        let mut row = |name: &str, out: &Output| {
            rows.push(format!(
                "{name}: candidate={:?}/{:?} margin={} segment={:?}/{:?} margin={} reversed={:?}/{:?} margin={} upside={:?}/{:?} margin={} path={:?}",
                out.candidate.state, out.candidate.value.map(|s| s.text()), out.candidate.margin_milli,
                out.segment.state, out.segment.value.map(|c| c.text()), out.segment.margin_milli,
                out.reversed.state, out.reversed.value, out.reversed.margin_milli,
                out.upside.state, out.upside.value, out.upside.margin_milli, out.path
            ));
        };
        // FSR 50%: cascata rejeita; shadow decide.
        let c = inputs(&[pass(1, 200, 50_000)], &[(1, info(960, 540, 129, 1))], &[], &[], (1920, 1080));
        row("fsr50", &run(&mut ShadowDecider::default(), &c, 40));
        // Atlas 16:9 sem estrutura: cascata escolhe o atlas; shadow abstém.
        let infos = [(1, info(1920, 1080, 126, 1)), (2, info(1920, 1080, 129, 1))];
        let c = inputs(&[pass(1, 500, 900_000), pass(2, 200, 100_000)], &infos, &[], &[], (1920, 1080));
        row("atlas", &run(&mut ShadowDecider::default(), &c, 40));
        // Deferred imagens separadas sem cor: cascata escolhe o pré-passe; shadow abstém.
        let infos = [(1, info(1920, 1080, 129, 1)), (2, info(1920, 1080, 129, 1))];
        let c = inputs(&[pass(1, 300, 200_000), pass(2, 200, 150_000)], &infos, &[], &[], (1920, 1080));
        row("deferred", &run(&mut ShadowDecider::default(), &c, 40));
        // Empate de compare: cascata diz normal; shadow abstém reversed.
        let mut p = pass(1, 100, 10_000);
        p.greater = 50;
        p.less = 50;
        p.clear_depth = Some(0.5);
        let c = inputs(&[p], &scene_infos, &[], &[], (1920, 1080));
        row("compare-tie", &run(&mut ShadowDecider::default(), &c, 40));
        // A Hat in Time / Rocket League / parcial / menu→cena (segmento).
        let events = [(0, true), (333, true), (2, true), (13, true), (2, true), (2, true), (1143, true)];
        let c = inputs(&[pass(1, 1500, 100_000)], &scene_infos, &clears_of(1, &events), &[], (1920, 1080));
        row("a-hat-in-time", &run(&mut ShadowDecider::default(), &c, 40));
        let c = inputs(&[pass(1, 300, 100_000)], &scene_infos, &clears_of(1, &[(0, true), (276, false)]), &[], (1920, 1080));
        row("rocket-league", &run(&mut ShadowDecider::default(), &c, 40));
        let partial = [ClearRecord { image: 1, kind: super::super::observe::ClearKind::Attachments, depth: true, partial: true, counted: true, draws_before: 500, splittable: true, seq: 1, ..Default::default() }];
        let c = inputs(&[pass(1, 600, 100_000)], &scene_infos, &partial, &[], (1920, 1080));
        row("partial-clear", &run(&mut ShadowDecider::default(), &c, 40));
        let mut menu = pass(1, 10, 1000);
        menu.load = LoadOp::Clear;
        let mut scene = pass(1, 300, 100_000);
        scene.load = LoadOp::Clear;
        let c = inputs(&[menu, scene], &scene_infos, &[], &[], (1920, 1080));
        row("menu-then-scene", &run(&mut ShadowDecider::default(), &c, 40));
        // Upside: caminho declarado decide; fullscreen opaco abstém.
        let c = inputs(&[pass(1, 200, 50_000)], &scene_infos, &[], &[], (1920, 1080));
        row("upside-direct", &run_with(&mut ShadowDecider::default(), &c, 40, ColorPath::Direct, cascade_none()));
        row("upside-blit-flip", &run_with(&mut ShadowDecider::default(), &c, 40, ColorPath::BlitFlip, cascade_none()));
        row("upside-fullscreen", &run_with(&mut ShadowDecider::default(), &c, 40, ColorPath::FullscreenOpaque, cascade_none()));
        for row in &rows {
            eprintln!("{row}");
        }
        assert_eq!(rows.len(), 11);
        assert!(rows[0].contains("candidate=Decided"), "{}", rows[0]);
        assert!(rows[1].contains("candidate=Abstain"), "{}", rows[1]);
        assert!(rows[2].contains("candidate=Abstain"), "{}", rows[2]);
        assert!(rows[3].contains("reversed=Abstain"), "{}", rows[3]);
        assert!(rows[4].contains("segment=Decided/Some(\"clear:2\")"), "{}", rows[4]);
        assert!(rows[5].contains("segment=Decided/Some(\"clear:1\")"), "{}", rows[5]);
        assert!(rows[6].contains("segment=Decided/Some(\"live\")"), "{}", rows[6]);
        assert!(rows[7].contains("segment=Decided/Some(\"live\")"), "{}", rows[7]);
        assert!(rows[8].contains("upside=Decided/Some(false)"), "{}", rows[8]);
        assert!(rows[9].contains("upside=Decided/Some(true)"), "{}", rows[9]);
        assert!(rows[10].contains("upside=Abstain"), "{}", rows[10]);
    }
}
