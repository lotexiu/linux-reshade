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
    /// O último diagnóstico gravado em arquivo e o quadro dele (grava no máximo a cada 30 quadros).
    diag_written: String,
    diag_key: String,
    diag_frame: u64,
    writer: Option<StatusWriter>,
    /// O desempenho medido (só com a medição ligada).
    perf: Option<ipc::PerfStats>,
    /// Já tentamos criar o arquivo e falhou: não insiste (e já logou).
    writer_failed: bool,
}

static STATE: Mutex<State> = Mutex::new(State { app: String::new(), swapchains: Vec::new(), techniques: Vec::new(), depth: Vec::new(), depth_passes: String::new(), depth_diag: None, depth_clears: Vec::new(), depth_pass_list: Vec::new(), diag_written: String::new(), diag_key: String::new(), diag_frame: 0, perf: None, writer: None, writer_failed: false });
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

/// Conta ao app de controle as candidatas a profundidade da cena do último quadro, o estado da
/// regra e o diagnóstico completo (arquivo separado, gravado no máximo a cada 30 quadros ou
/// quando a decisão muda).
pub fn set_depth(depth: Vec<ipc::DepthStatus>, passes: String, diag: ipc::DepthDiag, clears: Vec<ipc::DepthClearStatus>, pass_list: Vec<ipc::DepthPassStatus>, diagnostic: ipc::DepthDiagnostic) {
    let mut state = STATE.lock_recover();
    let changed = state.depth != depth || state.depth_passes != passes || state.depth_diag.as_ref() != Some(&diag) || state.depth_clears != clears || state.depth_pass_list != pass_list;
    if changed {
        state.depth = depth;
        state.depth_passes = passes;
        state.depth_diag = Some(diag.clone());
        state.depth_clears = clears;
        state.depth_pass_list = pass_list;
        publish(&mut state);
    }
    let json = diagnostic.to_json();
    // Decisão nova grava na hora; o resto, no máximo a cada 30 quadros.
    let key = format!("{}|{}|{}", diagnostic.state, diagnostic.capture, diagnostic.candidates.iter().find(|c| c.chosen).and_then(|c| c.signature).map_or_else(|| "none".to_string(), |s| s.text()));
    if state.diag_written.is_empty() || key != state.diag_key || (json != state.diag_written && diag.frame.saturating_sub(state.diag_frame) >= 30) {
        if let Some(id) = state.writer.as_ref().map(|w| w.id()) {
            if ipc::write_depth_diagnostic_in(&ipc::state_dir(), &id, &diagnostic).is_ok() {
                state.diag_written = json;
                state.diag_key = key;
                state.diag_frame = diag.frame;
            }
        }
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
    use super::exe_stem;

    #[test]
    fn the_executable_name_loses_the_directory_and_the_exe_extension() {
        assert_eq!(exe_stem("Z:\\home\\u\\Rocket League\\RocketLeague.exe").as_deref(), Some("RocketLeague"));
        assert_eq!(exe_stem("/usr/bin/vkcube").as_deref(), Some("vkcube"));
        assert_eq!(exe_stem("C:\\Game\\GAME.EXE").as_deref(), Some("GAME"));
        assert_eq!(exe_stem("/opt/app.bin").as_deref(), Some("app.bin"), "só .exe é extensão de verdade");
        assert_eq!(exe_stem(""), None);
    }
}
