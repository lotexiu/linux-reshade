//! O que a layer conta ao app de controle: o jogo, e o tamanho e o estado do efeito de cada swapchain.
//!
//! Há um arquivo de status por processo (ver `ipc::status`), criado no primeiro swapchain e apagado
//! quando a última instância Vulkan é destruída. Só se escreve quando alguma coisa mudou.

use crate::log::log;
use ipc::{LayerStatus, StatusWriter, SwapchainStatus, TechniqueStatus};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use vk_layer::guard::MutexRecover as _;

struct State {
    app: String,
    /// `(handle do swapchain, estado)`, na ordem de criação.
    swapchains: Vec<(u64, SwapchainStatus)>,
    /// A cadeia que a layer construiu (do swapchain mais recente que construiu uma).
    techniques: Vec<TechniqueStatus>,
    depth: Vec<ipc::DepthStatus>,
    depth_passes: String,
    depth_diag: Option<ipc::DepthDiag>,
    depth_clears: Vec<ipc::DepthClearStatus>,
    depth_pass_list: Vec<ipc::DepthPassStatus>,
    /// O último diagnóstico gravado em arquivo.
    diag_written: String,
    depth_pace: Pace,
    writer: Option<StatusWriter>,
    /// O desempenho medido (só com a medição ligada).
    perf: Option<ipc::PerfStats>,
    /// Já tentamos criar o arquivo e falhou: não insiste (e já logou).
    writer_failed: bool,
}

static STATE: Mutex<State> = Mutex::new(State { app: String::new(), swapchains: Vec::new(), techniques: Vec::new(), depth: Vec::new(), depth_passes: String::new(), depth_diag: None, depth_clears: Vec::new(), depth_pass_list: Vec::new(), diag_written: String::new(), depth_pace: Pace(None), perf: None, writer: None, writer_failed: false });
static INSTANCES: AtomicUsize = AtomicUsize::new(0);

/// Registra uma instância Vulkan criada. `app` é o nome que o jogo deu (ou vazio).
pub fn instance_created(app: &str) {
    INSTANCES.fetch_add(1, Ordering::AcqRel);
    let mut state = STATE.lock_recover();
    if state.app.is_empty() || state.app == "?" {
        state.app = if app.is_empty() || app == "?" { process_name() } else { app.to_string() };
    }
}

/// A última instância foi destruída: o arquivo de status deixa de fazer sentido.
pub fn instance_destroyed() {
    if INSTANCES.fetch_sub(1, Ordering::AcqRel) == 1 {
        let mut state = STATE.lock_recover();
        state.swapchains.clear();
        state.writer = None; // o Drop apaga o arquivo
        state.writer_failed = false;
    }
}

/// O nome do executável do jogo, sem extensão. Sob Wine/Proton o processo é o do Wine; o `.exe` do jogo está no
/// primeiro argumento (`Z:\\...\\RocketLeague.exe`), então ele vale mais que o nome do binário.
/// O id do jogo para o app de controle (o nome do executável), como em `LayerStatus::game_id`.
pub fn game_id() -> String {
    exe_name()
}

fn exe_name() -> String {
    let from_cmdline = std::fs::read("/proc/self/cmdline").ok().and_then(|bytes| {
        let first = bytes.split(|b| *b == 0).next()?;
        exe_stem(&String::from_utf8_lossy(first)).filter(|_| first.windows(4).any(|w| w.eq_ignore_ascii_case(b".exe")))
    });
    from_cmdline.or_else(|| exe_stem(&process_name())).unwrap_or_default()
}

/// `Z:\\jogo\\Rocket League.exe` e `/usr/bin/vkcube` viram `Rocket League` e `vkcube`.
fn exe_stem(path: &str) -> Option<String> {
    let file = path.rsplit(['/', '\\']).next()?;
    let stem = match file.rsplit_once('.') {
        Some((stem, ext)) if ext.eq_ignore_ascii_case("exe") => stem,
        _ => file,
    };
    (!stem.is_empty()).then(|| stem.to_string())
}

fn process_name() -> String {
    std::env::current_exe().ok().and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned())).unwrap_or_else(|| "?".into())
}

/// Em qual Proton este processo está, detectado uma vez de `/proc/self` (o pid publicado pode
/// ser o do contêiner da Steam, então quem sabe é a própria layer). Na primeira publicação o
/// swapchain já existe e o `winevulkan` já está carregado, que é o sinal mais forte.
fn proton() -> ipc::proton::Detection {
    static DETECTION: std::sync::OnceLock<ipc::proton::Detection> = std::sync::OnceLock::new();
    DETECTION
        .get_or_init(|| {
            let detection = ipc::proton::detect_self();
            log!("proton: {}", detection.summary());
            detection
        })
        .clone()
}

fn publish(state: &mut State) {
    if state.writer.is_none() && !state.writer_failed {
        match StatusWriter::create() {
            Ok(w) => state.writer = Some(w),
            Err(e) => {
                log!("não consegui criar o arquivo de status: {e}");
                state.writer_failed = true;
            }
        }
    }
    if let Some(writer) = &state.writer {
        let status = LayerStatus { perf: state.perf.clone(), depth: state.depth.clone(), depth_passes: state.depth_passes.clone(), depth_diag: state.depth_diag.clone(), depth_clears: state.depth_clears.clone(), depth_pass_list: state.depth_pass_list.clone(), techniques: state.techniques.clone(), exe: exe_name(), app: state.app.clone(), proton: Some(proton()), swapchains: state.swapchains.iter().map(|(_, s)| s.clone()).collect() };
        if let Err(e) = writer.publish(&status) {
            log!("não consegui publicar o status: {e}");
        }
    }
}

/// Conta ao app de controle o que aconteceu com cada técnica da cadeia (vazio: nenhuma cadeia construída).
pub fn set_techniques(techniques: Vec<TechniqueStatus>) {
    let mut state = STATE.lock_recover();
    if state.techniques != techniques {
        state.techniques = techniques;
        publish(&mut state);
    }
}

/// O que decide a profundidade de um quadro: a escolhida, o ponto de captura e o estado da regra.
pub type DepthKey = (Option<ipc::DepthSignature>, crate::depth::shadow::Capture, &'static str);

/// De quantos em quantos quadros a profundidade é contada ao app de controle enquanto a decisão é a mesma.
const DEPTH_EVERY: u64 = 30;

/// O último quadro contado e a decisão dele.
struct Pace(Option<(u64, DepthKey)>);

impl Pace {
    /// Decisão nova sai na hora; a mesma, de [`DEPTH_EVERY`] em [`DEPTH_EVERY`] quadros. Um quadro anterior ao último é de outro
    /// dispositivo, que conta do zero (o Roblox recria a instância no mesmo processo).
    fn due(&mut self, frame: u64, key: DepthKey) -> bool {
        let due = self.0.is_none_or(|(last, told)| told != key || frame < last || frame - last >= DEPTH_EVERY);
        if due {
            self.0 = Some((frame, key));
        }
        due
    }
}

/// É hora de contar a profundidade deste quadro ([`set_depth`])? Quem chama só monta o diagnóstico quando isto diz que sim.
pub fn depth_due(frame: u64, key: DepthKey) -> bool {
    STATE.lock_recover().depth_pace.due(frame, key)
}

/// Conta ao app de controle as candidatas a profundidade da cena, o estado da regra e o diagnóstico completo (este num arquivo separado).
/// Só nos quadros em que [`depth_due`] diz que é hora.
pub fn set_depth(depth: Vec<ipc::DepthStatus>, passes: String, diag: ipc::DepthDiag, clears: Vec<ipc::DepthClearStatus>, pass_list: Vec<ipc::DepthPassStatus>, diagnostic: ipc::DepthDiagnostic) {
    let mut state = STATE.lock_recover();
    let changed = state.depth != depth || state.depth_passes != passes || state.depth_diag.as_ref() != Some(&diag) || state.depth_clears != clears || state.depth_pass_list != pass_list;
    if changed {
        state.depth = depth;
        state.depth_passes = passes;
        state.depth_diag = Some(diag);
        state.depth_clears = clears;
        state.depth_pass_list = pass_list;
        publish(&mut state);
    }
    let json = diagnostic.to_json();
    if json != state.diag_written
        && let Some(id) = state.writer.as_ref().map(StatusWriter::id)
        && ipc::write_depth_diagnostic_in(&ipc::state_dir(), &id, &diagnostic).is_ok()
    {
        state.diag_written = json;
    }
}

/// Conta ao app de controle o desempenho medido (`None`: a medição foi desligada).
pub fn set_perf(perf: Option<ipc::PerfStats>) {
    let mut state = STATE.lock_recover();
    if state.perf != perf {
        state.perf = perf;
        publish(&mut state);
    }
}

/// O identificador desta layer para o app de controle; só existe depois do primeiro swapchain.
pub fn id() -> Option<String> {
    STATE.lock_recover().writer.as_ref().map(StatusWriter::id)
}

/// Registra ou atualiza o estado de um swapchain. Não escreve se nada mudou.
pub fn update(handle: u64, status: SwapchainStatus) {
    let mut state = STATE.lock_recover();
    match state.swapchains.iter_mut().find(|(h, _)| *h == handle) {
        Some((_, current)) if *current == status => return,
        Some((_, current)) => *current = status,
        None => state.swapchains.push((handle, status)),
    }
    publish(&mut state);
}

/// O swapchain foi destruído.
pub fn remove(handle: u64) {
    let mut state = STATE.lock_recover();
    let before = state.swapchains.len();
    state.swapchains.retain(|(h, _)| *h != handle);
    if state.swapchains.len() != before {
        publish(&mut state);
    }
}

#[cfg(test)]
mod tests {
    use super::{DepthKey, Pace, exe_stem};
    use crate::depth::shadow::Capture;

    /// Montar o diagnóstico custa várias vezes mais que decidir a profundidade: contado a cada quadro, dobrava a CPU da layer.
    #[test]
    fn the_depth_is_told_at_once_when_the_decision_changes_and_now_and_then_when_it_does_not() {
        let mut pace = Pace(None);
        let live: DepthKey = (None, Capture::Live, "automatic");
        let told: Vec<u64> = (0..100).filter(|&frame| pace.due(frame, live)).collect();
        assert_eq!(told, [0, 30, 60, 90]);
        let clear: DepthKey = (None, Capture::Clear(2), "automatic");
        assert!(pace.due(91, clear), "decisão nova sai na hora");
        assert!(!pace.due(92, clear));
        assert!(pace.due(3, clear), "um dispositivo novo conta do zero, sem esperar o quadro alcançar o do anterior");
    }

    #[test]
    fn the_executable_name_loses_the_directory_and_the_exe_extension() {
        assert_eq!(exe_stem("Z:\\home\\u\\Rocket League\\RocketLeague.exe").as_deref(), Some("RocketLeague"));
        assert_eq!(exe_stem("/usr/bin/vkcube").as_deref(), Some("vkcube"));
        assert_eq!(exe_stem("C:\\Game\\GAME.EXE").as_deref(), Some("GAME"));
        assert_eq!(exe_stem("/opt/app.bin").as_deref(), Some("app.bin"), "só .exe é extensão de verdade");
        assert_eq!(exe_stem(""), None);
    }
}
