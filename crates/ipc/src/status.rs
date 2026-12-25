//! O que cada layer conta ao app de controle: qual jogo é, e o tamanho/formato de cada swapchain e
//! o estado do efeito nele. É o que permite ao app compilar o efeito para a resolução certa.
//!
//! Cada processo com a layer cria seu próprio arquivo `layer-<pid>-<instante>` no diretório do estado.
//! Dentro do contêiner da Steam o `pid` que a layer enxerga não é o do host, então "o processo ainda
//! existe?" não pode ser decidido por `/proc`: a layer mantém um `flock` exclusivo no arquivo enquanto
//! vive, e quem lê tenta um `flock` compartilhado. Se conseguir, ninguém o segura mais (o processo
//! morreu) e o arquivo é descartado. O sistema solta o `flock` sozinho quando o processo termina.

use crate::blob::{Blob, PublishError, Snapshot};
use crate::{Mapping, ensure_private_dir, open_private_file, open_private_read, state_dir};
use rustix::fs::{FlockOperation, flock};
use rustix::io::Errno;
use std::fs::{self, File, OpenOptions};
use std::io;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use i18n::tr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const MAGIC: u32 = 0x4C52_5354; // "LRST"
const VERSION: u32 = 4;
/// Etiqueta do bloco de texto (só há um por arquivo).
const TAG: u64 = 1;
/// Tamanho máximo do texto de status.
pub const MAX_STATUS_BYTES: usize = 8192;
/// Quantos swapchains um status descreve (os mais recentes, se houver mais).
const MAX_SWAPCHAINS: usize = 8;
/// Quantas técnicas da cadeia o status carrega.
const MAX_TECHNIQUES: usize = 32;
/// Quantas candidatas de profundidade o status carrega.
const MAX_DEPTH: usize = 8;
/// Um arquivo mais novo que isto não é descartado mesmo sem `flock`: o dono pode ainda estar o criando.
const YOUNG: Duration = Duration::from_secs(2);

/// O estado do efeito num swapchain.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EffectState {
    /// Nenhum efeito escolhido.
    Idle,
    /// O efeito foi escolhido, mas ainda não existe um bundle para esta resolução.
    Waiting,
    /// O efeito está construído e pronto (aparece quando a flag está ligada).
    Ready,
    /// Este swapchain não aceita o efeito (por exemplo, formato sRGB). O texto diz por quê.
    Unavailable(String),
    /// A construção do efeito falhou. O texto diz por quê.
    Failed(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SwapchainStatus {
    pub width: u32,
    pub height: u32,
    /// `VkFormat` como número.
    pub format: i32,
    pub images: u32,
    pub effect: EffectState,
}

/// Uma candidata a "profundidade da cena" que a layer observou no jogo.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DepthStatus {
    pub width: u32,
    pub height: u32,
    /// `VkFormat` como número.
    pub format: i32,
    pub samples: u32,
    pub draws: u32,
    pub vertices: u64,
    pub passes: u32,
    /// O que o último passe faz com a profundidade ao começar e ao terminar (`load`, `clear`, `dont_care`, `none`).
    pub load: String,
    pub store: String,
    /// Profundidade invertida (reversed-Z)? `None` se não deu para saber.
    pub reversed: Option<bool>,
    /// Posição do último passe dentro do quadro.
    pub last_pass: u32,
    /// A candidata em uso pelos efeitos (a da pessoa, a que a histerese mantém ou a automática).
    pub chosen: bool,
    /// A que a regra automática escolheria sozinha (pode não ser a em uso: um pedido da pessoa manda).
    pub automatic: bool,
    /// Por que não serve (MSAA, proporção...); `None` se serve.
    pub unusable: Option<String>,
    /// A imagem original pode ser amostrada (uso `SAMPLED`).
    pub sampled: bool,
    /// Layout em que ela ficou depois do último envio à fila (`VkImageLayout` como número; 0 = não sei).
    pub layout: i32,
    /// Assinatura versionada (status v2 da candidata; `None` numa layer antiga).
    pub signature: Option<crate::DepthSignature>,
    /// Sinais coletados: votos de comparação, primeiro valor de limpeza (×1000), área/offset e
    /// viewport do último passe (×1000, origem `dynamic`/`pipeline`/`unknown`), anexos de cor
    /// dele (`formato:load:store:tela:resolve;...`) e contagens de limpezas do quadro.
    pub greater: u32,
    pub less: u32,
    pub first_clear_milli: Option<i32>,
    pub area: (u32, u32),
    pub area_offset: (i32, i32),
    pub viewport_milli: [i32; 4],
    pub viewport_source: String,
    pub viewport_changes: u32,
    pub colors: String,
    pub clears: u32,
    pub scene_clears: u32,
    pub partial_clears: u32,
    pub stencil_only_clears: u32,
}

/// O estado da regra de depth (telemetria estruturada v1): ponto em uso e desde quando, margem,
/// idade da foto e contadores. O diagnóstico completo vai num arquivo separado
/// (`depth-diag-<id>.json`), porque o status tem teto de 8192 bytes.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DepthDiag {
    pub frame: u64,
    pub capture: String,
    pub since_frame: u64,
    /// `automatic`, `sticky`, `manual` ou `none`.
    pub state: String,
    pub margin_draws: i64,
    /// Idade da foto em quadros; `None` sem foto.
    pub snapshot_age: Option<u32>,
    pub pre_transform: u32,
    pub submits: u64,
    pub sticky_frames: u32,
    pub auto_clear: u32,
    pub auto_pass: Option<u32>,
    /// Decisor novo em shadow mode (fase 5): o que ele decidiria/absteria, sem mandar em
    /// nada. `None` numa layer antiga.
    pub shadow: Option<DepthShadow>,
}

/// O estado do decisor shadow publicado: uma dimensão por decisão (candidata, segmento,
/// reversed, upside-down), cada uma com estado (`abstain`/`adopting`/`decided`/`holding`/
/// `switching`), margem em milésimos de log-odds e motivo. Contadores de concordância/
/// divergência/abstenção contra a cascata, só de quadros informativos.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DepthShadow {
    pub candidate: Option<crate::DepthSignature>,
    pub candidate_state: String,
    pub candidate_margin_milli: i32,
    pub candidate_reason: String,
    /// `live`, `clear:N`, `pass:N` ou `none`.
    pub segment: String,
    pub segment_state: String,
    pub segment_margin_milli: i32,
    pub segment_reason: String,
    pub reversed: Option<bool>,
    pub reversed_state: String,
    pub reversed_margin_milli: i32,
    pub reversed_reason: String,
    pub upside: Option<bool>,
    pub upside_state: String,
    pub upside_margin_milli: i32,
    pub upside_reason: String,
    /// Caminho da cor até a tela (`direct`, `blit_flip`, `fullscreen_opaque`, ...).
    pub color_path: String,
    pub counters: DepthShadowCounters,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct DepthShadowCounters {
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

impl DepthShadowCounters {
    fn csv(&self) -> String {
        format!(
            "{},{},{},{},{},{},{},{},{},{},{},{},{},{}",
            self.frames, self.informative, self.candidate_agree, self.candidate_diverge, self.candidate_abstain,
            self.segment_agree, self.segment_diverge, self.segment_abstain, self.reversed_agree, self.reversed_diverge,
            self.reversed_abstain, self.upside_decided, self.upside_abstain, self.manual_frames
        )
    }

    fn parse(text: &str) -> Self {
        let mut n = text.split(',').map(|v| v.parse().unwrap_or(0));
        Self {
            frames: n.next().unwrap_or(0),
            informative: n.next().unwrap_or(0),
            candidate_agree: n.next().unwrap_or(0),
            candidate_diverge: n.next().unwrap_or(0),
            candidate_abstain: n.next().unwrap_or(0),
            segment_agree: n.next().unwrap_or(0),
            segment_diverge: n.next().unwrap_or(0),
            segment_abstain: n.next().unwrap_or(0),
            reversed_agree: n.next().unwrap_or(0),
            reversed_diverge: n.next().unwrap_or(0),
            reversed_abstain: n.next().unwrap_or(0),
            upside_decided: n.next().unwrap_or(0),
            upside_abstain: n.next().unwrap_or(0),
            manual_frames: n.next().unwrap_or(0),
        }
    }
}

/// Uma limpeza do quadro, estruturada (o painel não parseia mais o texto de 700 caracteres).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DepthClearStatus {
    pub draws_before: u32,
    pub splittable: bool,
    /// `load_clear`, `restart`, `attachments` ou `depth_stencil_image`.
    pub kind: String,
    pub depth: bool,
    pub stencil: bool,
    pub partial: bool,
    pub counted: bool,
}

/// Um passe da candidata escolhida, estruturado.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DepthPassStatus {
    pub draws: u32,
    pub indirect: u32,
    pub load: String,
    pub store: String,
    pub area: (u32, u32),
    pub area_offset: (i32, i32),
}

/// O que aconteceu com uma técnica da cadeia no jogo.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TechniqueState {
    /// Está na cadeia que a layer executa.
    Applied,
    /// A layer não a executa (o runtime ainda não suporta algo que ela pede): o motivo.
    Skipped(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TechniqueStatus {
    pub name: String,
    pub state: TechniqueState,
}

/// O desempenho medido pela layer (médias do último segundo), quando a medição está ligada (`ipc::stats_on`).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PerfStats {
    /// Quadros por segundo, em centésimos (6000 = 60,00).
    pub fps_centi: u32,
    /// Tempo médio entre dois quadros, em microssegundos.
    pub frame_us: u32,
    /// Tempo médio por quadro que a layer gasta no processador (sem contar o present do driver), em microssegundos.
    pub layer_us: u32,
    /// Do total, o que é aplicar os efeitos (preparar e enviar) e observar a profundidade no fim do quadro.
    pub effects_us: u32,
    pub depth_us: u32,
    /// Estimativa do que os ganchos de desenho (observação da profundidade) custam por quadro, nas threads do jogo.
    pub hooks_us: u32,
    /// Tempo da GPU com os efeitos, por quadro, e de cada etapa da cadeia (nome, microssegundos).
    /// `gpu_us` é a soma da cópia de profundidade do present com as etapas (fecha com o total da cadeia).
    pub gpu_us: u32,
    /// A cópia da profundidade feita na hora dos efeitos (no present), em microssegundos; `None` numa
    /// layer antiga ou sem cadeia medida. Quando a foto sai no ponto de captura (limpeza/passe), essa
    /// cópia roda dentro do command buffer do jogo e este intervalo fica ~0: o custo dela não está aqui.
    pub gpu_depth_us: Option<u32>,
    pub gpu_steps: Vec<(String, u32)>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct LayerStatus {
    /// Medições de desempenho (só com a medição ligada).
    pub perf: Option<PerfStats>,
    /// As candidatas a profundidade da cena do último quadro (só com a observação ligada).
    pub depth: Vec<DepthStatus>,
    /// Resumo (uma linha) dos passes que usaram a profundidade escolhida no último quadro, para entender o que o jogo
    /// desenha nela.
    pub depth_passes: String,
    /// Estado da regra de depth (telemetria v1); `None` numa layer antiga.
    pub depth_diag: Option<DepthDiag>,
    /// Limpezas e passes estruturados do último quadro (tetos próprios; o texto acima é legado).
    pub depth_clears: Vec<DepthClearStatus>,
    pub depth_pass_list: Vec<DepthPassStatus>,
    /// A cadeia que a layer construiu, em ordem (vazia: nada construído). A do swapchain mais recente.
    pub techniques: Vec<TechniqueStatus>,
    /// Nome do executável sem a extensão (`RocketLeague` para `RocketLeague.exe`); vazio se a layer não soube.
    pub exe: String,
    /// O nome que o jogo deu ao Vulkan (`VkApplicationInfo`), ou o do processo.
    pub app: String,
    /// Em qual Proton a layer detectou o próprio processo (`/proc/self`); `None` numa layer
    /// antiga, que não publica o campo. Ver `crate::proton`.
    pub proton: Option<crate::proton::Detection>,
    pub swapchains: Vec<SwapchainStatus>,
}

fn one_line(text: &str, max: usize) -> String {
    // `max` é orçamento de BYTES (o limite do status é em bytes), não de caracteres.
    let mut out = String::new();
    for c in text.chars() {
        let c = if c.is_control() { ' ' } else { c };
        if out.len() + c.len_utf8() > max {
            break;
        }
        out.push(c);
    }
    out
}

impl LayerStatus {
    /// O id do jogo para achar o preset dele: o executável (estável e fácil de saber) e, sem ele, o nome da aplicação.
    pub fn game_id(&self) -> &str {
        if self.exe.is_empty() { &self.app } else { &self.exe }
    }

    /// Texto do status, com no máximo `MAX_STATUS_BYTES`. Se não couber, descarta os swapchains mais antigos.
    pub fn encode(&self) -> String {
        let mut dropped_passes_text = false;
        let mut swapchains: Vec<&SwapchainStatus> =
            self.swapchains.iter().rev().take(MAX_SWAPCHAINS).collect::<Vec<_>>().into_iter().rev().collect();
        loop {
            let mut text = format!("app={}\nexe={}\n", one_line(&self.app, 120), one_line(&self.exe, 120));
            if let Some(d) = &self.proton {
                text.push_str(&format!("proton={}\t{}\t{}\t{}\n", d.kind.code(), d.confidence.code(), one_line(&d.detail, 80), one_line(&d.evidence.join("; "), 300)));
            }
            if !self.depth_passes.is_empty() && !dropped_passes_text {
                text.push_str(&format!("depthpasses={}\n", one_line(&self.depth_passes, 700)));
            }
            for d in self.depth.iter().take(MAX_DEPTH) {
                let reversed = match d.reversed {
                    Some(true) => "yes",
                    Some(false) => "no",
                    None => "?",
                };
                text.push_str(&format!(
                    "depth={}\t{}x{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}x{}\t{},{}\t{},{},{},{}\t{}\t{}\t{}\t{},{},{},{}\n",
                    if d.chosen { "*" } else { "-" },
                    d.width,
                    d.height,
                    d.format,
                    d.samples,
                    d.draws,
                    d.vertices,
                    d.passes,
                    one_line(&d.load, 12),
                    one_line(&d.store, 12),
                    reversed,
                    d.last_pass,
                    one_line(d.unusable.as_deref().unwrap_or(""), 60),
                    if d.sampled { "sampled" } else { "-" },
                    d.layout,
                    if d.automatic { "auto" } else { "-" },
                    d.signature.map_or_else(|| "-".to_string(), |s| s.text()),
                    d.greater,
                    d.less,
                    d.first_clear_milli.map_or_else(|| "-".to_string(), |v| v.to_string()),
                    d.area.0,
                    d.area.1,
                    d.area_offset.0,
                    d.area_offset.1,
                    d.viewport_milli[0],
                    d.viewport_milli[1],
                    d.viewport_milli[2],
                    d.viewport_milli[3],
                    one_line(&d.viewport_source, 12),
                    d.viewport_changes,
                    one_line(&d.colors, 120),
                    d.clears,
                    d.scene_clears,
                    d.partial_clears,
                    d.stencil_only_clears,
                ));
            }
            if let Some(g) = &self.depth_diag {
                let bool_text = |b: Option<bool>| match b { Some(true) => "yes", Some(false) => "no", None => "-" };
                let shadow = g.shadow.as_ref().map_or_else(String::new, |s| {
                    format!(
                        "\tshadow1\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}",
                        s.candidate.map_or_else(|| "-".to_string(), |sig| sig.text()),
                        one_line(&s.candidate_state, 16),
                        s.candidate_margin_milli,
                        one_line(&s.candidate_reason, 40),
                        one_line(&s.segment, 16),
                        one_line(&s.segment_state, 16),
                        s.segment_margin_milli,
                        one_line(&s.segment_reason, 40),
                        bool_text(s.reversed),
                        one_line(&s.reversed_state, 16),
                        s.reversed_margin_milli,
                        one_line(&s.reversed_reason, 40),
                        bool_text(s.upside),
                        one_line(&s.upside_state, 16),
                        s.upside_margin_milli,
                        one_line(&s.upside_reason, 40),
                        one_line(&s.color_path, 24),
                        s.counters.csv(),
                    )
                });
                text.push_str(&format!(
                    "depthdiag=v1\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}{shadow}\n",
                    g.frame,
                    one_line(&g.capture, 24),
                    g.since_frame,
                    one_line(&g.state, 16),
                    g.margin_draws,
                    g.snapshot_age.map_or_else(|| "-".to_string(), |v| v.to_string()),
                    g.pre_transform,
                    g.submits,
                    g.sticky_frames,
                    g.auto_clear,
                    g.auto_pass.map_or_else(|| "-".to_string(), |v| v.to_string()),
                ));
            }
            for c in self.depth_clears.iter().take(32) {
                text.push_str(&format!("depthclear={}\t{}\t{}\t{}{}{}{}\n", c.draws_before, if c.splittable { "split" } else { "nosplit" }, one_line(&c.kind, 24), if c.depth { "d" } else { "-" }, if c.stencil { "s" } else { "-" }, if c.partial { "p" } else { "-" }, if c.counted { "c" } else { "-" }));
            }
            for p in self.depth_pass_list.iter().take(32) {
                text.push_str(&format!("depthpass={}\t{}\t{}\t{}\t{}x{}\t{},{}\n", p.draws, p.indirect, one_line(&p.load, 12), one_line(&p.store, 12), p.area.0, p.area.1, p.area_offset.0, p.area_offset.1));
            }
            if let Some(p) = &self.perf {
                let depth = p.gpu_depth_us.map_or_else(|| "-".to_string(), |v| v.to_string());
                text.push_str(&format!("perf={}\t{}\t{}\t{}\t{}\t{}\t{}\t{depth}\n", p.fps_centi, p.frame_us, p.layer_us, p.effects_us, p.depth_us, p.hooks_us, p.gpu_us));
                for (name, us) in p.gpu_steps.iter().take(MAX_TECHNIQUES) {
                    text.push_str(&format!("gpustep={}\t{us}\n", one_line(name, 60)));
                }
            }
            for t in self.techniques.iter().take(MAX_TECHNIQUES) {
                match &t.state {
                    TechniqueState::Applied => text.push_str(&format!("technique=applied\t{}\n", one_line(&t.name, 60))),
                    TechniqueState::Skipped(why) => text.push_str(&format!("technique=skipped\t{}\t{}\n", one_line(&t.name, 60), one_line(why, 120))),
                }
            }
            for s in &swapchains {
                let (state, detail) = match &s.effect {
                    EffectState::Idle => ("idle", String::new()),
                    EffectState::Waiting => ("waiting", String::new()),
                    EffectState::Ready => ("ready", String::new()),
                    EffectState::Unavailable(why) => ("unavailable", one_line(why, 100)),
                    EffectState::Failed(why) => ("failed", one_line(why, 100)),
                };
                text.push_str(&format!("swapchain={}x{} {} {} {state} {detail}\n", s.width, s.height, s.format, s.images));
            }
            if text.len() <= MAX_STATUS_BYTES {
                return text;
            }
            // O texto legado de passes é o primeiro a sair: o estruturado já carrega o mesmo.
            if !self.depth_passes.is_empty() && !dropped_passes_text {
                dropped_passes_text = true;
                continue;
            }
            if swapchains.is_empty() {
                // Sem swapchains para descartar, corta na fronteira de caractere: o parser
                // ignora a última linha incompleta, e o limite de bytes é respeitado.
                let mut end = MAX_STATUS_BYTES;
                while !text.is_char_boundary(end) {
                    end -= 1;
                }
                text.truncate(end);
                return text;
            }
            swapchains.remove(0);
        }
    }

    /// Lê o texto de [`encode`](Self::encode). Linhas desconhecidas ou mal formadas são ignoradas, para
    /// que versões diferentes dos dois lados continuem se entendendo.
    pub fn parse(text: &str) -> Self {
        let mut status = Self::default();
        for line in text.lines() {
            let Some((key, value)) = line.split_once('=') else { continue };
            match key {
                "app" => status.app = value.to_string(),
                "exe" => status.exe = value.to_string(),
                "proton" => {
                    let mut f = value.splitn(4, '\t');
                    if let (Some(kind), Some(confidence)) = (f.next().and_then(crate::proton::Kind::from_code), f.next().and_then(crate::proton::Confidence::from_code)) {
                        let detail = f.next().unwrap_or("").to_string();
                        let evidence = f.next().unwrap_or("").split("; ").filter(|e| !e.is_empty()).map(str::to_string).collect();
                        status.proton = Some(crate::proton::Detection { kind, confidence, detail, evidence });
                    }
                }
                "depthpasses" => status.depth_passes = value.to_string(),
                "depthdiag" => {
                    let f: Vec<&str> = value.split('\t').collect();
                    if f.len() >= 11 && f[0] == "v1" {
                        status.depth_diag = Some(DepthDiag {
                            frame: f[1].parse().unwrap_or(0),
                            capture: f[2].to_string(),
                            since_frame: f[3].parse().unwrap_or(0),
                            state: f[4].to_string(),
                            margin_draws: f[5].parse().unwrap_or(0),
                            snapshot_age: f[6].parse().ok(),
                            pre_transform: f[7].parse().unwrap_or(0),
                            submits: f[8].parse().unwrap_or(0),
                            sticky_frames: f[9].parse().unwrap_or(0),
                            auto_clear: f[10].parse().unwrap_or(0),
                            auto_pass: f.get(11).and_then(|v| v.parse().ok()),
                            shadow: parse_shadow(&f),
                        });
                    }
                }
                "depthclear" => {
                    let f: Vec<&str> = value.split('\t').collect();
                    if f.len() >= 4 {
                        let flags = f[3];
                        status.depth_clears.push(DepthClearStatus {
                            draws_before: f[0].parse().unwrap_or(0),
                            splittable: f[1] == "split",
                            kind: f[2].to_string(),
                            depth: flags.contains('d'),
                            stencil: flags.contains('s'),
                            partial: flags.contains('p'),
                            counted: flags.len() < 4 || flags.contains('c'),
                        });
                    }
                }
                "depthpass" => {
                    let f: Vec<&str> = value.split('\t').collect();
                    if f.len() >= 6 {
                        let area = f[4].split_once('x').and_then(|(w, h)| Some((w.parse().ok()?, h.parse().ok()?))).unwrap_or((0, 0));
                        let offset = f[5].split_once(',').and_then(|(x, y)| Some((x.parse().ok()?, y.parse().ok()?))).unwrap_or((0, 0));
                        status.depth_pass_list.push(DepthPassStatus { draws: f[0].parse().unwrap_or(0), indirect: f[1].parse().unwrap_or(0), load: f[2].to_string(), store: f[3].to_string(), area, area_offset: offset });
                    }
                }
                "perf" => {
                    let f: Vec<&str> = value.split('\t').collect();
                    let n = |i: usize| f.get(i).and_then(|v| v.parse().ok());
                    if f.len() >= 7 {
                        status.perf = Some(PerfStats {
                            fps_centi: n(0).unwrap_or(0),
                            frame_us: n(1).unwrap_or(0),
                            layer_us: n(2).unwrap_or(0),
                            effects_us: n(3).unwrap_or(0),
                            depth_us: n(4).unwrap_or(0),
                            hooks_us: n(5).unwrap_or(0),
                            gpu_us: n(6).unwrap_or(0),
                            gpu_depth_us: n(7),
                            gpu_steps: Vec::new(),
                        });
                    }
                }
                "gpustep" => {
                    if let (Some(perf), Some((name, us))) = (status.perf.as_mut(), value.split_once('\t')) {
                        if let Ok(us) = us.parse() {
                            perf.gpu_steps.push((name.to_string(), us));
                        }
                    }
                }
                "depth" => {
                    if let Some(d) = parse_depth(value) {
                        status.depth.push(d);
                    }
                }
                "technique" => {
                    let mut parts = value.splitn(3, '\t');
                    let state = parts.next();
                    let name = parts.next().unwrap_or("").to_string();
                    let detail = parts.next().unwrap_or("").to_string();
                    match state {
                        Some("applied") if !name.is_empty() => status.techniques.push(TechniqueStatus { name, state: TechniqueState::Applied }),
                        Some("skipped") if !name.is_empty() => status.techniques.push(TechniqueStatus { name, state: TechniqueState::Skipped(detail) }),
                        _ => {}
                    }
                }
                "swapchain" => {
                    if let Some(s) = parse_swapchain(value) {
                        status.swapchains.push(s);
                    }
                }
                _ => {}
            }
        }
        status
    }
}

/// Campos do shadow no fim da linha `depthdiag` (layer antiga não os tem: `None`).
fn parse_shadow(f: &[&str]) -> Option<DepthShadow> {
    if f.get(12) != Some(&"shadow1") || f.len() < 31 {
        return None;
    }
    let boolean = |v: &str| match v {
        "yes" => Some(true),
        "no" => Some(false),
        _ => None,
    };
    Some(DepthShadow {
        candidate: crate::DepthSignature::parse(f[13]),
        candidate_state: f[14].to_string(),
        candidate_margin_milli: f[15].parse().unwrap_or(0),
        candidate_reason: f[16].to_string(),
        segment: f[17].to_string(),
        segment_state: f[18].to_string(),
        segment_margin_milli: f[19].parse().unwrap_or(0),
        segment_reason: f[20].to_string(),
        reversed: boolean(f[21]),
        reversed_state: f[22].to_string(),
        reversed_margin_milli: f[23].parse().unwrap_or(0),
        reversed_reason: f[24].to_string(),
        upside: boolean(f[25]),
        upside_state: f[26].to_string(),
        upside_margin_milli: f[27].parse().unwrap_or(0),
        upside_reason: f[28].to_string(),
        color_path: f[29].to_string(),
        counters: DepthShadowCounters::parse(f[30]),
    })
}

fn parse_depth(value: &str) -> Option<DepthStatus> {
    let f: Vec<&str> = value.split('\t').collect();
    if f.len() < 12 {
        return None;
    }
    let (width, height) = f[1].split_once('x')?;
    Some(DepthStatus {
        chosen: f[0] == "*",
        width: width.parse().ok()?,
        height: height.parse().ok()?,
        format: f[2].parse().ok()?,
        samples: f[3].parse().ok()?,
        draws: f[4].parse().ok()?,
        vertices: f[5].parse().ok()?,
        passes: f[6].parse().ok()?,
        load: f[7].to_string(),
        store: f[8].to_string(),
        reversed: match f[9] {
            "yes" => Some(true),
            "no" => Some(false),
            _ => None,
        },
        last_pass: f[10].parse().ok()?,
        unusable: Some(f[11].to_string()).filter(|u| !u.is_empty()),
        sampled: f.get(12).is_some_and(|v| *v == "sampled"),
        layout: f.get(13).and_then(|v| v.parse().ok()).unwrap_or(0),
        automatic: f.get(14).is_some_and(|v| *v == "auto"),
        signature: f.get(15).and_then(|v| crate::DepthSignature::parse(v)),
        greater: f.get(16).and_then(|v| v.parse().ok()).unwrap_or(0),
        less: f.get(17).and_then(|v| v.parse().ok()).unwrap_or(0),
        first_clear_milli: f.get(18).and_then(|v| v.parse().ok()),
        area: f.get(19).and_then(|v| v.split_once('x')).and_then(|(w, h)| Some((w.parse().ok()?, h.parse().ok()?))).unwrap_or((0, 0)),
        area_offset: f.get(20).and_then(|v| v.split_once(',')).and_then(|(x, y)| Some((x.parse().ok()?, y.parse().ok()?))).unwrap_or((0, 0)),
        viewport_milli: f.get(21).map_or([0; 4], |v| {
            let mut out = [0; 4];
            for (slot, part) in out.iter_mut().zip(v.split(',')) {
                *slot = part.parse().unwrap_or(0);
            }
            out
        }),
        viewport_source: f.get(22).map_or_else(|| "unknown".to_string(), |v| v.to_string()),
        viewport_changes: f.get(23).and_then(|v| v.parse().ok()).unwrap_or(0),
        colors: f.get(24).map_or_else(String::new, |v| v.to_string()),
        clears: f.get(25).and_then(|v| v.split(',').next()).and_then(|v| v.parse().ok()).unwrap_or(0),
        scene_clears: f.get(25).and_then(|v| v.split(',').nth(1)).and_then(|v| v.parse().ok()).unwrap_or(0),
        partial_clears: f.get(25).and_then(|v| v.split(',').nth(2)).and_then(|v| v.parse().ok()).unwrap_or(0),
        stencil_only_clears: f.get(25).and_then(|v| v.split(',').nth(3)).and_then(|v| v.parse().ok()).unwrap_or(0),
    })
}

fn parse_swapchain(value: &str) -> Option<SwapchainStatus> {
    let mut parts = value.splitn(5, ' ');
    let (width, height) = parts.next()?.split_once('x')?;
    let format = parts.next()?.parse().ok()?;
    let images = parts.next()?.parse().ok()?;
    let state = parts.next()?;
    let detail = parts.next().unwrap_or("").trim().to_string();
    let effect = match state {
        "idle" => EffectState::Idle,
        "waiting" => EffectState::Waiting,
        "ready" => EffectState::Ready,
        "unavailable" => EffectState::Unavailable(detail),
        "failed" => EffectState::Failed(detail),
        _ => return None,
    };
    Some(SwapchainStatus { width: width.parse().ok()?, height: height.parse().ok()?, format, images, effect })
}

type StatusText = Blob<{ MAX_STATUS_BYTES / 4 }>;

#[repr(C)]
struct StatusFile {
    magic: AtomicU32,
    version: AtomicU32,
    text: StatusText,
}

/// Lado da layer: dono do arquivo de status do próprio processo. Apaga o arquivo ao ser descartado.
pub struct StatusWriter {
    map: Mapping<StatusFile>,
    path: PathBuf,
    /// Mantém o `flock` exclusivo enquanto o processo vive.
    _lock: File,
    /// Apagar o arquivo ao descartar (sempre, exceto nos testes que simulam um processo morto).
    cleanup: bool,
}

impl StatusWriter {
    pub fn create() -> io::Result<Self> {
        Self::create_in(&state_dir())
    }

    pub fn create_in(dir: &Path) -> io::Result<Self> {
        ensure_private_dir(dir)?;
        let unique = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
        // Nome ocupado (colisão ou symlink plantado) não é fatal: tenta o próximo nome.
        let (path, file) = (0..8)
            .find_map(|n| {
                let path = dir.join(format!("layer-{}-{}", std::process::id(), unique + n));
                let file = OpenOptions::new()
                    .read(true)
                    .write(true)
                    .create_new(true)
                    .mode(0o600)
                    .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32)
                    .open(&path)
                    .ok()?;
                Some((path, file))
            })
            .ok_or_else(|| io::Error::new(io::ErrorKind::AlreadyExists, tr("could not create the status file")))?;
        // O `flock` vem antes de qualquer conteúdo: quem lê só descarta arquivos sem dono E já antigos.
        flock(&file, FlockOperation::NonBlockingLockExclusive)?;
        file.set_len(size_of::<StatusFile>() as u64)?;
        let map = Mapping::<StatusFile>::new(&file, true)?;
        map.get().version.store(VERSION, Ordering::Relaxed);
        map.get().magic.store(MAGIC, Ordering::Release);
        Ok(Self { map, path, _lock: file, cleanup: true })
    }

    /// O identificador desta layer (o nome do arquivo de status): o que o app de controle usa para falar com ela.
    pub fn id(&self) -> String {
        self.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
    }

    /// Publica o status atual (substitui o anterior).
    pub fn publish(&self, status: &LayerStatus) -> Result<(), PublishError> {
        self.map.get().text.publish(TAG, status.encode().as_bytes())
    }

    /// Larga o `flock` sem apagar o arquivo, como se o processo tivesse morrido (só para testes).
    #[cfg(test)]
    fn abandon(mut self) {
        self.cleanup = false;
    }
}

impl Drop for StatusWriter {
    fn drop(&mut self) {
        if self.cleanup {
            let _ = fs::remove_file(&self.path);
        }
    }
}

/// Uma layer viva, como o app de controle a vê.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveLayer {
    /// Nome do arquivo (identifica o processo).
    pub id: String,
    pub status: LayerStatus,
}

/// As layers vivas. Descarta (apaga) os arquivos de processos que morreram.
/// O painel avisa que está aberto segurando um `flock` exclusivo em `panel-open` (o sistema o solta se ele morrer). O daemon liga os
/// atalhos globais também enquanto o painel está aberto: é quando a pessoa os configura e o KDE pede a confirmação (sem jogo aberto).
pub fn hold_panel_open() -> Option<File> {
    let dir = state_dir();
    ensure_private_dir(&dir).ok()?;
    let file = open_private_file(&dir.join("panel-open")).ok()?;
    flock(&file, FlockOperation::NonBlockingLockExclusive).ok()?;
    Some(file)
}

pub fn panel_open() -> bool {
    let Ok(file) = open_private_read(&state_dir().join("panel-open")) else { return false };
    flock(&file, FlockOperation::NonBlockingLockShared).is_err()
}

pub fn live_layers() -> io::Result<Vec<LiveLayer>> {
    live_layers_in(&state_dir(), YOUNG)
}

/// Quanto esperar por um status que está sendo escrito agora: o mesmo prazo em que `blob.rs` dá um escritor como parado.
const MID_WRITE_WAIT: Duration = Duration::from_millis(50);

pub fn live_layers_in(dir: &Path, young: Duration) -> io::Result<Vec<LiveLayer>> {
    let entries = match fs::read_dir(dir) {
        Ok(e) => e,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e),
    };
    let mut layers = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if !name.starts_with("layer-") {
            continue;
        }
        let path = entry.path();
        // Sem seguir symlink e sem bloquear num FIFO plantado com nome de status.
        let Ok(file) = open_private_read(&path) else { continue };
        let Ok(meta) = file.metadata() else { continue };
        if meta.len() < size_of::<StatusFile>() as u64 {
            continue;
        }
        // Se o `flock` compartilhado funciona, ninguém segura o arquivo: o dono morreu.
        match flock(&file, FlockOperation::NonBlockingLockShared) {
            Ok(()) => {
                let age = SystemTime::now().duration_since(UNIX_EPOCH).map(|now| now.as_secs() as i64 - meta.ctime()).unwrap_or(0);
                if age >= young.as_secs() as i64 {
                    let _ = fs::remove_file(&path);
                }
                continue;
            }
            Err(Errno::WOULDBLOCK) => {} // alguém o segura: está vivo
            Err(_) => continue,
        }
        let Ok(map) = Mapping::<StatusFile>::new(&file, false) else { continue };
        let f = map.get();
        if f.magic.load(Ordering::Acquire) != MAGIC || f.version.load(Ordering::Relaxed) != VERSION {
            continue;
        }
        let mut buf = vec![0u8; MAX_STATUS_BYTES];
        // O dono segura o arquivo: o jogo está aberto. Pego no meio de uma escrita, espera ela acabar; pular o jogo nesta olhada fazia o
        // vigia tratá-lo como fechado e aberto de novo (plano republicado, detecção refeita, pendente do modo seguro apagado).
        let started = std::time::Instant::now();
        let read = loop {
            let read = f.text.snapshot(TAG, &mut buf);
            if !matches!(read, Snapshot::Torn) || started.elapsed() >= MID_WRITE_WAIT {
                break read;
            }
            std::thread::sleep(Duration::from_micros(200));
        };
        if let Snapshot::Consistent { len } = read {
            let status = LayerStatus::parse(&String::from_utf8_lossy(&buf[..len]));
            layers.push(LiveLayer { id: name, status });
        }
    }
    layers.sort_by(|a, b| a.id.cmp(&b.id));
    Ok(layers)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("lr-status-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        d
    }

    fn swapchain(w: u32, h: u32, effect: EffectState) -> SwapchainStatus {
        SwapchainStatus { width: w, height: h, format: 44, images: 3, effect }
    }

    #[test]
    fn text_roundtrips_every_state() {
        let status = LayerStatus { perf: None,
            depth: Vec::new(), depth_passes: String::new(), depth_diag: None, depth_clears: Vec::new(), depth_pass_list: Vec::new(),
            techniques: Vec::new(),
            exe: String::new(), proton: None,
            app: "Idols of Ash".into(),
            swapchains: vec![
                swapchain(1920, 1080, EffectState::Ready),
                swapchain(1914, 1048, EffectState::Waiting),
                swapchain(800, 600, EffectState::Idle),
                swapchain(640, 480, EffectState::Unavailable("formato sRGB".into())),
                swapchain(320, 200, EffectState::Failed("sem memória".into())),
            ],
        };
        assert_eq!(LayerStatus::parse(&status.encode()), status);
    }

    #[test]
    fn the_proton_detection_roundtrips_and_old_statuses_have_none() {
        let detection = crate::proton::Detection {
            kind: crate::proton::Kind::Experimental,
            confidence: crate::proton::Confidence::High,
            detail: "Proton - Experimental".into(),
            evidence: vec!["STEAM_COMPAT_TOOL_PATHS: Proton - Experimental".into(), "maps: winevulkan".into()],
        };
        let status = LayerStatus { proton: Some(detection.clone()), app: "Jogo".into(), ..LayerStatus::default() };
        assert_eq!(LayerStatus::parse(&status.encode()).proton, Some(detection));
        // Status de layer antiga (sem a linha) e linha malformada: None, sem quebrar o resto.
        assert_eq!(LayerStatus::parse("app=Jogo\nexe=Jogo\n").proton, None);
        assert_eq!(LayerStatus::parse("app=Jogo\nproton=???\n").proton, None);
    }

    #[test]
    fn the_chain_state_roundtrips_and_tolerates_odd_text() {
        let status = LayerStatus { perf: None,
            depth: Vec::new(), depth_passes: String::new(), depth_diag: None, depth_clears: Vec::new(), depth_pass_list: Vec::new(),
            techniques: vec![
                TechniqueStatus { name: "Sepia".into(), state: TechniqueState::Applied },
                TechniqueStatus { name: "CAS".into(), state: TechniqueState::Skipped("passe 0: escrita sRGB\tcom tab\ne linha".into()) },
            ],
            ..LayerStatus::default()
        };
        let back = LayerStatus::parse(&status.encode());
        assert_eq!(back.techniques[0], status.techniques[0]);
        assert_eq!(back.techniques[1].name, "CAS");
        assert!(matches!(&back.techniques[1].state, TechniqueState::Skipped(w) if w.contains("escrita sRGB")), "{back:?}");
        // Linhas mal formadas são ignoradas.
        assert!(LayerStatus::parse("technique=applied\ntechnique=quebrada\ttexto\n").techniques.is_empty());
    }

    #[test]
    fn depth_candidates_roundtrip() {
        let status = LayerStatus { perf: None,
            depth: vec![
                DepthStatus { width: 1920, height: 1080, format: 126, samples: 1, draws: 300, vertices: 500_000, passes: 2, load: "clear".into(), store: "store".into(), reversed: Some(true), last_pass: 3, chosen: true, automatic: true, unusable: None, sampled: true, layout: 1000, ..Default::default() },
                DepthStatus { width: 2048, height: 2048, format: 126, samples: 4, draws: 10, vertices: 900, passes: 1, load: "load".into(), store: "dont_care".into(), reversed: None, last_pass: 0, chosen: false, automatic: false, unusable: Some("MSAA (precisa de resolve)".into()), sampled: false, layout: 0, ..Default::default() },
            ],
            ..LayerStatus::default()
        };
        assert_eq!(LayerStatus::parse(&status.encode()).depth, status.depth);
        assert!(LayerStatus::parse("depth=*\t1x1\n").depth.is_empty(), "linha curta é ignorada");
    }

    #[test]
    fn the_structured_depth_telemetry_roundtrips_within_the_byte_budget() {
        let sig = crate::DepthSignature { width: 1920, height: 1080, format: 129, samples: 4, usage: 32, mip_levels: 1, array_layers: 1, occurrence: 1 };
        let status = LayerStatus {
            depth: vec![DepthStatus { width: 1920, height: 1080, format: 129, samples: 4, draws: 300, vertices: 500_000, passes: 2, load: "clear".into(), store: "store".into(), reversed: Some(true), last_pass: 3, chosen: true, automatic: true, sampled: true, layout: 1000, signature: Some(sig), greater: 280, less: 5, first_clear_milli: Some(0), area: (1920, 1080), area_offset: (0, 0), viewport_milli: [0, 1_080_000, 1_920_000, -1_080_000], viewport_source: "dynamic".into(), viewport_changes: 2, colors: "44:Clear:Store:1:0".into(), clears: 3, scene_clears: 2, partial_clears: 1, stencil_only_clears: 0, ..Default::default() }],
            depth_passes: "x".repeat(700),
            depth_diag: Some(DepthDiag { frame: 1234, capture: "clear:2".into(), since_frame: 1000, state: "sticky".into(), margin_draws: 42, snapshot_age: Some(1), pre_transform: 1, submits: 9999, sticky_frames: 10, auto_clear: 2, auto_pass: None, shadow: Some(DepthShadow { candidate: Some(sig), candidate_state: "decided".into(), candidate_margin_milli: 1500, candidate_reason: "margin".into(), segment: "clear:2".into(), segment_state: "decided".into(), segment_margin_milli: 900, segment_reason: "margin".into(), reversed: Some(true), reversed_state: "decided".into(), reversed_margin_milli: 1200, reversed_reason: "margin".into(), upside: None, upside_state: "abstain".into(), upside_margin_milli: 800, upside_reason: "opaque_fullscreen_path".into(), color_path: "fullscreen_opaque".into(), counters: DepthShadowCounters { frames: 100, informative: 90, candidate_agree: 80, candidate_diverge: 5, candidate_abstain: 5, ..Default::default() } }) }),
            depth_clears: vec![DepthClearStatus { draws_before: 333, splittable: true, kind: "load_clear".into(), depth: true, stencil: false, partial: false, counted: false }],
            depth_pass_list: vec![DepthPassStatus { draws: 311, indirect: 0, load: "clear".into(), store: "store".into(), area: (1920, 1080), area_offset: (0, 0) }],
            app: "Jogo".into(),
            ..LayerStatus::default()
        };
        let text = status.encode();
        assert!(text.len() <= MAX_STATUS_BYTES, "{} bytes", text.len());
        let back = LayerStatus::parse(&text);
        assert_eq!(back.depth, status.depth);
        assert_eq!(back.depth_diag, status.depth_diag);
        assert_eq!(back.depth_clears, status.depth_clears);
        assert_eq!(back.depth_pass_list, status.depth_pass_list);
        // Layer antiga (sem os campos novos): parse tolerante, assinatura ausente.
        let old = LayerStatus::parse("app=Jogo\ndepth=*\t1920x1080\t129\t1\t10\t100\t1\tclear\tstore\tyes\t0\t\tsampled\t1000\tauto\n");
        assert_eq!(old.depth.len(), 1);
        assert_eq!(old.depth[0].signature, None);
        assert_eq!(old.depth_diag, None);
    }

    #[test]
    fn parsing_ignores_what_it_does_not_understand() {
        let text = "app=Jogo\ncampo-novo=1\nlinha sem igual\nswapchain=lixo\nswapchain=10x20 44 3 ready\nswapchain=1x2 44 3 estado-novo\n";
        let s = LayerStatus::parse(text);
        assert_eq!(s.app, "Jogo");
        assert_eq!(s.swapchains, vec![swapchain(10, 20, EffectState::Ready)]);
    }

    #[test]
    fn encoding_keeps_the_most_recent_swapchains_within_the_size_limit() {
        let many: Vec<_> = (0..40).map(|i| swapchain(1000 + i, 1000, EffectState::Failed("x".repeat(500)))).collect();
        let text = LayerStatus { perf: None, depth: Vec::new(), depth_passes: String::new(), depth_diag: None, depth_clears: Vec::new(), depth_pass_list: Vec::new(), techniques: Vec::new(), exe: String::new(), proton: None, app: "A".repeat(500), swapchains: many }.encode();
        assert!(text.len() <= MAX_STATUS_BYTES, "{} bytes", text.len());
        let back = LayerStatus::parse(&text);
        assert!(back.app.len() <= 120, "o nome do jogo é cortado");
        assert!(back.swapchains.len() <= MAX_SWAPCHAINS);
        assert_eq!(back.swapchains.last().unwrap().width, 1039, "o mais recente é o que fica");
    }

    #[test]
    fn control_characters_cannot_break_the_format() {
        let s = LayerStatus { perf: None,
            depth: Vec::new(), depth_passes: String::new(), depth_diag: None, depth_clears: Vec::new(), depth_pass_list: Vec::new(),
            techniques: Vec::new(),
            exe: String::new(), proton: None,
            app: "Jogo\nswapchain=1x1 44 3 ready".into(),
            swapchains: vec![swapchain(10, 10, EffectState::Failed("a\nb\u{0}c".into()))],
        };
        let back = LayerStatus::parse(&s.encode());
        assert_eq!(back.swapchains.len(), 1, "o nome do jogo não injetou um swapchain");
        assert!(matches!(&back.swapchains[0].effect, EffectState::Failed(m) if !m.contains('\n')));
    }

    #[test]
    fn a_game_caught_in_the_middle_of_a_write_is_still_open() {
        let d = dir("mid-write");
        let writer = StatusWriter::create_in(&d).unwrap();
        let status = |app: &str| LayerStatus { app: app.into(), swapchains: vec![swapchain(1920, 1080, EffectState::Ready)], ..Default::default() };
        writer.publish(&status("antes")).unwrap();
        // O leitor começa com a escrita pela metade, e ela só termina 10 ms depois (a thread do jogo perdeu a CPU).
        let (start, started) = std::sync::mpsc::channel::<()>();
        let reader = std::thread::spawn({
            let d = d.clone();
            move || {
                started.recv().unwrap();
                live_layers_in(&d, Duration::ZERO).unwrap()
            }
        });
        let mut pause = || {
            start.send(()).unwrap();
            std::thread::sleep(Duration::from_millis(10));
        };
        writer.map.get().text.publish_hooked(TAG, status("depois").encode().as_bytes(), &mut pause).unwrap();
        let live = reader.join().unwrap();
        assert_eq!(live.iter().map(|l| l.status.app.as_str()).collect::<Vec<_>>(), ["depois"]);
    }

    #[test]
    fn a_live_layer_is_listed_and_removes_its_file_when_dropped() {
        let d = dir("live");
        let writer = StatusWriter::create_in(&d).unwrap();
        assert!(live_layers_in(&d, Duration::ZERO).unwrap().is_empty(), "sem nada publicado ainda");

        let status = LayerStatus { perf: None, depth: Vec::new(), depth_passes: String::new(), depth_diag: None, depth_clears: Vec::new(), depth_pass_list: Vec::new(), techniques: Vec::new(), exe: String::new(), proton: None, app: "RocketLeague.exe".into(), swapchains: vec![swapchain(1920, 1080, EffectState::Ready)] };
        writer.publish(&status).unwrap();
        let live = live_layers_in(&d, Duration::ZERO).unwrap();
        assert_eq!(live.len(), 1);
        assert_eq!(live[0].status, status);

        let newer = LayerStatus { perf: None, depth: Vec::new(), depth_passes: String::new(), depth_diag: None, depth_clears: Vec::new(), depth_pass_list: Vec::new(), techniques: Vec::new(), exe: String::new(), proton: None, app: "RocketLeague.exe".into(), swapchains: vec![swapchain(1914, 1048, EffectState::Waiting)] };
        writer.publish(&newer).unwrap();
        assert_eq!(live_layers_in(&d, Duration::ZERO).unwrap()[0].status, newer, "a publicação nova substitui a antiga");

        drop(writer);
        assert!(live_layers_in(&d, Duration::ZERO).unwrap().is_empty());
        assert_eq!(fs::read_dir(&d).unwrap().count(), 0, "o arquivo foi apagado");
    }

    #[test]
    fn two_layers_are_listed_separately() {
        let d = dir("two");
        let a = StatusWriter::create_in(&d).unwrap();
        let b = StatusWriter::create_in(&d).unwrap();
        a.publish(&LayerStatus { perf: None, depth: Vec::new(), depth_passes: String::new(), depth_diag: None, depth_clears: Vec::new(), depth_pass_list: Vec::new(), techniques: Vec::new(), exe: String::new(), proton: None, app: "A".into(), swapchains: vec![] }).unwrap();
        b.publish(&LayerStatus { perf: None, depth: Vec::new(), depth_passes: String::new(), depth_diag: None, depth_clears: Vec::new(), depth_pass_list: Vec::new(), techniques: Vec::new(), exe: String::new(), proton: None, app: "B".into(), swapchains: vec![] }).unwrap();
        let mut apps: Vec<_> = live_layers_in(&d, Duration::ZERO).unwrap().into_iter().map(|l| l.status.app).collect();
        apps.sort();
        assert_eq!(apps, ["A", "B"]);
    }

    #[test]
    fn a_dead_layers_file_is_pruned_by_the_reader() {
        let d = dir("dead");
        let writer = StatusWriter::create_in(&d).unwrap();
        writer.publish(&LayerStatus { perf: None, depth: Vec::new(), depth_passes: String::new(), depth_diag: None, depth_clears: Vec::new(), depth_pass_list: Vec::new(), techniques: Vec::new(), exe: String::new(), proton: None, app: "Morto".into(), swapchains: vec![] }).unwrap();
        writer.abandon(); // solta o flock sem apagar: é o que acontece quando o processo morre
        assert_eq!(fs::read_dir(&d).unwrap().count(), 1, "o arquivo ficou para trás");

        // Recém-criado: o leitor não o apaga (o dono pode estar no meio da criação)...
        assert!(live_layers_in(&d, Duration::from_secs(60)).unwrap().is_empty());
        assert_eq!(fs::read_dir(&d).unwrap().count(), 1, "arquivo jovem é poupado");
        // ...mas depois de velho sem dono, é descartado.
        assert!(live_layers_in(&d, Duration::ZERO).unwrap().is_empty());
        assert_eq!(fs::read_dir(&d).unwrap().count(), 0, "arquivo órfão foi apagado");
    }

    #[test]
    fn planted_symlink_and_fifo_status_files_are_skipped() {
        let d = dir("planted");
        fs::create_dir_all(&d).unwrap();
        let victim = d.join("victim");
        fs::write(&victim, [7u8; 17]).unwrap();
        std::os::unix::fs::symlink(&victim, d.join("layer-1-1")).unwrap();
        // FIFO com nome de status: abrir não pode bloquear o controle.
        assert!(std::process::Command::new("mkfifo").arg(d.join("layer-2-2")).status().unwrap().success());
        assert!(live_layers_in(&d, Duration::ZERO).unwrap().is_empty());
        assert_eq!(fs::read(&victim).unwrap(), [7u8; 17], "a vítima não foi tocada");
    }

    #[test]
    fn a_missing_directory_means_no_layers() {
        assert!(live_layers_in(&dir("missing"), Duration::ZERO).unwrap().is_empty());
    }
}
