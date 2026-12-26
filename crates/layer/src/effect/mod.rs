//! Efeito de pós-processamento de um swapchain: criação preguiçosa dos recursos do `postfx`,
//! submissão a cada present e destruição.

use crate::bundle::{self, Resolved, ResolvedStep, StepParams};
use crate::log::log;
use crate::params::ParamState;
use crate::state::DeviceData;
use ash::vk::{self, Handle};
use ipc::{EffectState, SwapchainStatus, TechniqueState, TechniqueStatus};
use postfx::effect::{DepthInput, FrameInfo, Target, utc_date};
use postfx::{Chain, Effect, Step};
use std::sync::LazyLock;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

/// Início da contagem do `source = "timer"` (aproximadamente o início do jogo: é tocado na criação da instância).
pub static START: LazyLock<Instant> = LazyLock::new(Instant::now);

mod build;
mod frame;
mod gpu_timer;
mod present;
mod retire;
mod swap;

pub use present::{frame_target, is_swapchain_image, largest_extent, on_depth_image_destroyed, process, settle_old_swapchain};
pub use retire::{leak_retired_chains, note_leak, reap_retired_chains, reap_semaphores, retired_chains_touching, wait_cleanups, wait_cleanups_owner};
pub(crate) use retire::retire_semaphores;

use build::*;
use frame::*;
use retire::{discard_job_in_background, discard_parts, destroy_output, may_destroy, retire_built};

/// Alguma cadeia está sendo criada neste processo (atualizado a cada present por [`process`]).
static CHAIN_BUILDING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Os tempos dos últimos quadros e a estatística calculada a partir deles.
struct FrameWindow {
    times: std::collections::VecDeque<f32>,
    total_ms: f32,
    stats: [f32; 4],
    since: u32,
    /// Quando as estatísticas foram ao log pela última vez (a cada 5 s, para conferir o que a layer entrega ao contador de FPS).
    logged: Option<Instant>,
}

/// Quantos segundos de quadros entram nas estatísticas, e de quantos em quantos quadros elas são refeitas (ordenar a janela a todo present
/// custaria à toa: o número na tela muda devagar).
const FPS_WINDOW_MS: f32 = 5000.0;

const FPS_REFRESH_FRAMES: u32 = 10;

/// Quantos presents depois de a cadeia sair os semáforos dela são destruídos.
const SEMAPHORE_RETIRE_PRESENTS: u32 = 8;

static RETIRED_SEMAPHORES: std::sync::Mutex<Vec<(u64, vk::Semaphore, u32)>> = std::sync::Mutex::new(Vec::new());

/// `LINUX_RESHADE_QUIET_SWAP=1`: enquanto a cadeia nova é criada a velha também não desenha (o quadro passa sem efeito). Teste da hipótese
/// de que os Xid 69 ao trocar definições vêm de a cadeia velha rodar junto com a criação da nova.
/// `LINUX_RESHADE_HARD_SWAP=1`: qualquer mudança da cadeia (não só de macros) descarta tudo e recria do zero, como o ReShade (teste).
fn hard_swap() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LINUX_RESHADE_HARD_SWAP").is_some_and(|v| v != "0"))
}

const LATE_FREE_PRESENTS: u32 = 300;

/// `LINUX_RESHADE_LATE_FREE=1`: a cadeia antiga só é destruída 300 presents depois de aposentada (teste de recurso destruído cedo demais).
fn late_free() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LINUX_RESHADE_LATE_FREE").is_some_and(|v| v != "0"))
}

pub(crate) fn quiet_swap() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LINUX_RESHADE_QUIET_SWAP").is_some_and(|v| v != "0"))
}

/// `LINUX_RESHADE_STATIC_COMMANDS=1`: envia sempre os command buffers gravados na criação da cadeia, sem gravar a cada quadro (como era até
/// 25/12/2026). Só para medir o custo e para a bisseção do Xid 69, que volta com isto ligado.
pub(crate) fn static_commands() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LINUX_RESHADE_STATIC_COMMANDS").is_some_and(|v| v != "0"))
}

/// Recursos que só existem depois do primeiro present com os efeitos ligados.
struct Built {
    chain: Chain,
    /// Identifica o que foi construído (bundle e técnica de cada etapa); serve para saber se a cadeia
    /// construída ainda vale quando a escolha muda.
    signature: Vec<(u64, usize)>,
    /// De qual etapa da escolha vem cada efeito da cadeia (as puladas por falta de suporte não aparecem).
    origin: Vec<usize>,
    /// A profundidade com que foi construída (imagem e layout); mudou, reconstrói.
    depth_key: Option<(u64, i32)>,
    /// Como os efeitos dela esperam a profundidade (ver `steps_expect_upside`).
    upside: Option<bool>,
    /// As etapas puladas por falta de suporte e o motivo.
    skipped: Vec<(usize, String)>,
    /// Um por efeito da cadeia, na mesma ordem.
    params: Vec<StepRuntime>,
    /// Um semáforo por imagem do swapchain: o da imagem sinaliza que o efeito terminou nela.
    semaphores: Vec<vk::Semaphore>,
    /// Uma fence por imagem, sinalizada quando o command buffer dela termina. Garante que o buffer
    /// não é reenviado enquanto ainda executa (o que o swapchain sugere, mas não garante).
    fences: Vec<vk::Fence>,
    /// A imagem do jogo que a cópia de profundidade do último envio de cada imagem do swapchain leu (0 = nenhuma). O jogo só espera os
    /// envios dele: sem isto, destruía a imagem com a nossa cópia ainda na fila da GPU (Xid 13 no ATLYSS, ao trocar de cena).
    depth_sources: Vec<u64>,
    /// Os carimbos de tempo da GPU (só com a medição de desempenho ligada); criados na primeira medição.
    gpu: Option<GpuTimer>,
    /// Listas reaproveitadas do envio de cada present (sem alocar por quadro).
    scratch: PresentScratch,
}

impl Built {
    /// As fences dos envios cuja cópia de profundidade leu `image`.
    fn fences_reading(&self, image: u64) -> Vec<vk::Fence> {
        self.depth_sources.iter().zip(&self.fences).filter(|(source, _)| **source == image).map(|(_, fence)| *fence).collect()
    }
}

/// As listas do envio dos efeitos, guardadas entre presents.
#[derive(Default)]
struct PresentScratch {
    stages: Vec<vk::PipelineStageFlags>,
    effects: Vec<vk::CommandBuffer>,
    command_buffers: Vec<vk::CommandBuffer>,
    signal: Vec<vk::Semaphore>,
}

/// Mede quanto a GPU gasta em cada efeito da cadeia: um carimbo de tempo entre um efeito e o seguinte (cada carimbo é um command
/// buffer mínimo, intercalado com os dos efeitos no mesmo envio).
struct GpuTimer {
    pool: vk::QueryPool,
    command_pool: vk::CommandPool,
    /// `[imagem][limite]`: o command buffer que grava o carimbo `limite` (o primeiro também zera os da imagem).
    stamps: Vec<Vec<vk::CommandBuffer>>,
    /// A imagem já tem uma medição gravada para ler?
    written: Vec<bool>,
    /// Nanossegundos por tick do carimbo.
    period: f32,
    /// O tempo suavizado de cada efeito, em microssegundos, e o nome dele.
    steps: Vec<(String, f32)>,
    /// O tempo suavizado da cópia de profundidade do present (o intervalo antes da primeira etapa).
    depth_us: f32,
    /// Buffer de leitura dos carimbos, reutilizado: medir não aloca por quadro.
    ticks: Vec<u64>,
}

/// De onde uma etapa tira os uniforms a cada frame.
struct StepRuntime {
    /// Identifica os parâmetros do efeito nos blocos publicados pelo app de controle: igual em todas as
    /// resoluções, para um valor ajustado valer para todos os jogos.
    params_id: u64,
    source: StepSource,
}

enum StepSource {
    /// Os blocos publicados (do jogo, antes do global); só a escolha única de um efeito usa.
    Published(ParamState),
    /// A imagem do plano; `None` deixa os padrões do manifesto.
    Plan(PlanUniforms),
}

/// Os uniforms do plano de uma etapa: escritos uma vez por imagem do swapchain e de novo só
/// quando o plano muda (antes eram reescritos a cada present).
struct PlanUniforms {
    bytes: Option<Vec<u8>>,
    generation: u64,
    /// A geração já escrita em cada imagem do swapchain.
    written: Vec<u64>,
}

impl PlanUniforms {
    fn new(bytes: Option<Vec<u8>>) -> Self {
        Self { bytes, generation: 1, written: Vec::new() }
    }

    fn update(&mut self, new: &Option<Vec<u8>>) {
        if self.bytes != *new {
            self.bytes = new.clone();
            self.generation += 1;
        }
    }

    /// Os bytes a escrever na imagem `index` neste present, ou `None` se ela já os tem.
    fn take_for(&mut self, index: usize) -> Option<&[u8]> {
        if self.written.len() <= index {
            self.written.resize(index + 1, 0);
        }
        if self.written[index] == self.generation {
            return None;
        }
        self.written[index] = self.generation;
        self.bytes.as_deref()
    }
}

/// A assinatura de uma cadeia: o que identifica o que foi construído.
fn signature(steps: &[ResolvedStep]) -> Vec<(u64, usize)> {
    steps.iter().map(|s| (s.bundle.id, s.technique)).collect()
}

/// O que cada etapa é, sem a variante: o efeito (arquivo) e a técnica. Duas cadeias com os mesmos `kinds` e assinaturas diferentes diferem só
/// nas macros com que os efeitos foram compilados.
fn kinds(steps: &[ResolvedStep]) -> Vec<(String, usize)> {
    steps.iter().map(|s| (s.bundle.manifest.source.clone(), s.technique)).collect()
}

/// Quanto esperar a execução anterior de uma imagem antes de desistir de aplicar o efeito neste frame.
const FENCE_TIMEOUT_NS: u64 = 250_000_000;

/// Quanto um destroy espera uma criação de cadeia em andamento antes de entregá-la à limpeza em
/// segundo plano (e vazar o objeto de baixo, se for o caso). Compilar shaders leva segundos; mais
/// que isto é driver travado, e travar junto não ajuda.
const JOIN_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

/// Quanto um destroy espera as fences da cadeia antes de aposentá-la em vez de destruí-la.
const DESTROY_FENCE_TIMEOUT_NS: u64 = 5_000_000_000;

/// O que um destroy conseguiu fazer. `Retired`: alguma cadeia ficou aposentada (fence que não
/// sinalizou, criação lenta entregue à limpeza) e ainda referencia o objeto de baixo — quem ia
/// destruí-lo (swapchain, dispositivo, imagem de profundidade) vaza ele em vez de destruir.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DestroyOutcome {
    Done,
    Retired,
}

impl DestroyOutcome {
    fn and(self, other: Self) -> Self {
        if self == Self::Retired || other == Self::Retired { Self::Retired } else { Self::Done }
    }
}

/// Uma criação de cadeia rodando numa thread própria (a compilação dos shaders pelo driver leva segundos e não pode parar o
/// jogo). O resultado só é instalado no present seguinte ao fim dela, na thread que usa a fila.
struct Job {
    thread: Option<std::thread::JoinHandle<()>>,
    /// Por onde o resultado chega: quem destrói pode esperar com timeout (`recv_timeout`) em vez
    /// de um `join` sem prazo segurando o destroy do swapchain/dispositivo/imagem de profundidade.
    result: Option<std::sync::mpsc::Receiver<SendOut>>,
    /// As etapas deste trabalho (a montagem da cadeia usa estas, não as mais novas que `steps` possa ter).
    steps: Vec<ResolvedStep>,
    /// Só cria os efeitos que faltam; os outros vêm da cadeia aposentada (sem refazê-los, o histórico dos que não mudaram fica).
    incremental: bool,
    /// O que está sendo construído (bundle e técnica de cada etapa).
    signature: Vec<(u64, usize)>,
    /// A imagem de profundidade do jogo de que a cadeia tem uma view (se usa profundidade).
    depth_image: Option<u64>,
    /// A profundidade (imagem e layout) que a criação recebeu: uma falha só se repete com outra (ver `failed_depth`).
    depth_key: Option<(u64, i32)>,
    started: Instant,
}

/// O que a thread devolve: a cadeia inteira, ou só os efeitos novos (com as texturas compartilhadas que passaram para a thread).
enum Output {
    Full(Built),
    Partial(Partial),
}

/// Os efeitos novos de uma atualização incremental.
struct Partial {
    /// Um por etapa: `Some` para os criados agora.
    effects: Vec<Option<Effect>>,
    skipped: Vec<postfx::Skipped>,
    /// As texturas compartilhadas (tiradas da cadeia aposentada): os efeitos reaproveitados e os novos as apelidam.
    shared: postfx::shared::Shared,
    /// Para cada etapa, a posição do efeito que ela reaproveita na cadeia aposentada.
    reuse: Vec<Option<usize>>,
}

struct Failure {
    why: String,
    /// As texturas compartilhadas que a thread levou (voltam para ser destruídas depois da cadeia aposentada).
    shared: Option<postfx::shared::Shared>,
}

struct SendOut(Result<Output, Failure>);

// SAFETY: os handles do Vulkan são só inteiros e nada acessa o resultado entre a thread de criação e a do present.

unsafe impl Send for SendOut {}

struct SendPlan(Vec<Option<usize>>, postfx::shared::Shared);

// SAFETY: como acima; a cadeia aposentada não usa o `Shared` enquanto a thread o tem.

unsafe impl Send for SendPlan {}

enum Fx {
    Unbuilt,
    /// Sendo criada numa thread.
    Building(Job),
    Ready(Built),
    /// A criação falhou com este motivo; não tenta de novo até o bundle mudar (evita falhar a cada frame).
    Failed(String),
}

pub struct SwapchainFx {
    handle: u64,
    images: Vec<vk::Image>,
    format: vk::Format,
    extent: vk::Extent2D,
    /// `Some(motivo)` se este swapchain não aceita o efeito (a superfície não permite o uso extra, o
    /// formato é sRGB...). O motivo vai para o app de controle.
    unusable: Option<String>,
    fx: Fx,
    /// A cadeia anterior, que continua desenhando até a nova ficar pronta (sem isso o efeito some por alguns quadros a cada troca
    /// de ordem ou de efeito).
    retiring: Option<Built>,
    /// Cadeias já sem uso que esperam alguns presents antes de ser destruídas (`LINUX_RESHADE_LATE_FREE`), para testar se um Xid vem de um recurso
    /// destruído cedo demais: (cadeia, presents que faltam).
    graveyard: Vec<(Built, u32)>,
    /// Época da escolha de efeito (ver `bundle::epoch`) que este swapchain já resolveu.
    seen_epoch: u64,
    /// Profundidade escolhida quando a cadeia falhou: se mudar, vale tentar de novo.
    failed_depth: Option<(u64, i32)>,
    /// A cadeia que a escolha dá para a resolução deste swapchain (vazia = nenhuma).
    steps: Vec<ResolvedStep>,
    /// O que foi publicado para o app de controle.
    state: EffectState,
    /// Quando o present anterior deste swapchain começou (para o `frametime`).
    last_present: Option<Instant>,
}

// SAFETY: contém handles do Vulkan (inteiros/ponteiros opacos) e é sempre acessado sob o mutex
// próprio de cada swapchain (ver a ordem de locks em `DeviceData::swapchains`).

unsafe impl Send for SwapchainFx {}

/// Tudo o que a criação da cadeia precisa, copiado para poder rodar noutra thread.
struct BuildArgs {
    device: ash::Device,
    memory: vk::PhysicalDeviceMemoryProperties,
    images: Vec<vk::Image>,
    format: vk::Format,
    extent: vk::Extent2D,
    steps: Vec<ResolvedStep>,
    depth: Option<crate::depth::Chosen>,
    queue_family: u32,
    set_loader_data: vk_layer::abi::PfnSetDeviceLoaderData,
}
