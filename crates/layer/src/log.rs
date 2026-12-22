//! Log em arquivo, ligado só quando `LINUX_RESHADE_LOG` aponta um caminho. Sem a variável a
//! layer não escreve nada (nem em stderr), para não poluir a saída de um jogo.
//!
//! O arquivo tem teto com rotação para `<caminho>.1` (uma geração): um jogo patológico logando em
//! caminho quente não enche o disco. Symlink no caminho não é seguido (o log simplesmente não
//! abre), e o arquivo nasce 0600 — pode conter caminhos e nomes de jogo.

use std::fmt;
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::PathBuf;
use std::os::fd::AsRawFd;
use std::sync::atomic::{AtomicI32, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use vk_layer::guard::MutexRecover as _;

/// Teto do arquivo de log antes de rotacionar para `.1`.
const MAX_LOG_BYTES: u64 = 8 << 20;
// Flags do Linux (o projeto é Linux): não seguir symlink, não bloquear em FIFO.
const O_NOFOLLOW: i32 = 0o400000;
const O_NONBLOCK: i32 = 0o4000;

struct Sink {
    path: PathBuf,
    file: File,
    written: u64,
    cap: u64,
}

fn open_log(path: &std::path::Path) -> Option<File> {
    let file = OpenOptions::new().create(true).append(true).mode(0o600).custom_flags(O_NOFOLLOW | O_NONBLOCK).open(path).ok()?;
    file.metadata().ok().filter(|m| m.is_file()).map(|_| file)
}

impl Sink {
    fn open(path: PathBuf, cap: u64) -> Option<Self> {
        let file = open_log(&path)?;
        let written = file.metadata().map(|m| m.len()).unwrap_or(0);
        Some(Self { path, file, written, cap })
    }

    fn write_line(&mut self, line: &str) {
        if self.written > 0 && self.written + line.len() as u64 > self.cap {
            self.rotate();
        }
        if self.file.write_all(line.as_bytes()).is_ok() {
            self.written += line.len() as u64;
        }
    }

    fn rotate(&mut self) {
        let mut backup = self.path.clone().into_os_string();
        backup.push(".1");
        // O rename substitui o backup anterior sem seguir symlink dele; o arquivo novo abre com
        // O_NOFOLLOW, então um link plantado no caminho na corrida faz o log parar, não escrever
        // no alvo. Se reabrir falhar, segue no arquivo renomeado (melhor que perder o log).
        if std::fs::rename(&self.path, &backup).is_ok()
            && let Some(file) = open_log(&self.path)
        {
            self.file = file;
            // O fd de crash acompanha a rotação: sem isto ele apontaria para o backup `.1`.
            CRASH_FD.store(self.file.as_raw_fd(), Ordering::Relaxed);
        }
        self.written = 0;
    }
}

static SINK: OnceLock<Option<Mutex<Sink>>> = OnceLock::new();

fn sink() -> &'static Option<Mutex<Sink>> {
    SINK.get_or_init(|| {
        let path = PathBuf::from(std::env::var_os("LINUX_RESHADE_LOG")?);
        Sink::open(path, MAX_LOG_BYTES).map(Mutex::new)
    })
}

/// Linhas descartadas porque outra thread estava escrevendo: o log é diagnóstico, nunca pode
/// travar um present esperando o mutex (a escrita em si é curta, mas a rotação abre arquivo).
static DROPPED: AtomicU64 = AtomicU64::new(0);

fn try_write(sink: &Mutex<Sink>, line: &str) {
    // Sem cascata de poison: um pânico formatando uma linha não cala o log pelo resto da sessão.
    let mut sink = match sink.try_lock() {
        Ok(sink) => sink,
        Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner(),
        Err(std::sync::TryLockError::WouldBlock) => {
            DROPPED.fetch_add(1, Ordering::Relaxed);
            return;
        }
    };
    let dropped = DROPPED.swap(0, Ordering::Relaxed);
    if dropped > 0 {
        sink.write_line(&format!("[linux_reshade pid={} {}] log: {dropped} linha(s) descartada(s) com o mutex ocupado\n", std::process::id(), ipc::clock()));
    }
    sink.write_line(line);
}

pub fn write(args: fmt::Arguments<'_>) {
    if let Some(sink) = sink() {
        // Formata fora do mutex: dentro dele só a escrita curta.
        let line = format!("[linux_reshade pid={} {}] {args}\n", std::process::id(), ipc::clock());
        try_write(sink, &line);
    }
}

/// Cabeçalho de sessão, uma vez por processo: o que um relatório de bug precisa saber antes da
/// primeira linha de evento (versão/commit da layer, executável, ambiente gráfico e de
/// Proton/Steam quando presente). GPU/driver entram no `vkCreateDevice`, onde são detectáveis
/// sem custo; aqui nada é consultado na GPU.
fn session_header() -> String {
    let exe = std::env::current_exe().map_or_else(|_| "?".into(), |p| p.display().to_string());
    let commit = option_env!("LINUX_RESHADE_BUILD_COMMIT").unwrap_or("sem commit de build");
    let mut env: Vec<String> = ["DISPLAY", "WAYLAND_DISPLAY", "XDG_SESSION_TYPE", "SteamAppId", "SteamGameId", "STEAM_COMPAT_DATA_PATH", "STEAM_COMPAT_TOOL_PATHS", "PROTON_VERSION", "PROTONPATH", "UMU_ID", "WINEPREFIX", "DXVK_HUD"]
        .iter()
        .filter_map(|name| std::env::var_os(name).map(|v| format!("{name}={}", v.to_string_lossy())))
        .collect();
    let mut own: Vec<String> = std::env::vars_os()
        .filter(|(name, _)| name.to_string_lossy().starts_with("LINUX_RESHADE_"))
        .map(|(name, value)| format!("{}={}", name.to_string_lossy(), value.to_string_lossy()))
        .collect();
    own.sort();
    env.extend(own);
    format!(
        "sessão: layer {} ({commit}); executável {exe}; ambiente [{}]",
        env!("CARGO_PKG_VERSION"),
        if env.is_empty() { "sem variáveis relevantes".into() } else { env.join(" ") }
    )
}

/// O fd do arquivo de log, guardado à parte para o caminho de falha (ver `crash`): escrever nele
/// não pega o mutex do log nem aloca, então um pânico/sinal com o mutex preso (ex.: pânico
/// formatando uma linha de log) não trava o processo em vez de deixá-lo morrer/degradar.
/// -1 = sem log (ou ainda não preparado). O `File` vive no `SINK` pelo resto do processo, então
/// o fd nunca fecha por baixo daqui.
static CRASH_FD: AtomicI32 = AtomicI32::new(-1);

/// Abre o arquivo de log já e guarda o fd para [`write_crash`]. Chamado na instalação do
/// registro de falhas, antes de qualquer gancho rodar: o handler de sinal nunca abre arquivo.
pub fn prime_crash_fd() {
    if let Some(file) = sink() {
        CRASH_FD.store(file.lock_recover().file.as_raw_fd(), Ordering::Relaxed);
        static HEADER: std::sync::Once = std::sync::Once::new();
        HEADER.call_once(|| write(format_args!("{}", session_header())));
    }
}

/// Escreve direto no fd pré-aberto do log, sem mutex e sem alocação: é o caminho do gancho de
/// pânico e do handler de sinal. Pode intercalar com uma linha normal em escrita — aceitável
/// numa falha, e o arquivo é aberto com `O_APPEND`, então nada é sobrescrito.
pub fn write_crash(bytes: &[u8]) {
    let fd = CRASH_FD.load(Ordering::Relaxed);
    if fd >= 0 {
        write_all_fd(fd, bytes);
    }
}

unsafe extern "C" {
    #[link_name = "write"]
    fn write_sys(fd: i32, buf: *const std::ffi::c_void, count: usize) -> isize;
    fn __errno_location() -> *mut i32;
}

/// `write(2)` até acabar ou falhar de verdade (só `EINTR` repete). Sem alocação nem lock:
/// seguro de chamar de um handler de sinal.
fn write_all_fd(fd: i32, mut bytes: &[u8]) {
    while !bytes.is_empty() {
        // SAFETY: `bytes` é válido durante a chamada; `fd` é o do log (ou inválido, e o
        // `write` só devolve erro).
        let written = unsafe { write_sys(fd, bytes.as_ptr().cast(), bytes.len()) };
        if written > 0 {
            bytes = &bytes[written as usize..];
        } else if written < 0 && unsafe { *__errno_location() } == libc_eintr() {
            continue;
        } else {
            break;
        }
    }
}

/// `EINTR` no Linux (o valor é o mesmo em todas as arquiteturas suportadas).
const fn libc_eintr() -> i32 {
    4
}

macro_rules! log {
    ($($arg:tt)*) => { $crate::log::write(format_args!($($arg)*)) };
}
pub(crate) use log;

/// Os tipos (`sType`) das estruturas encadeadas em `p_next`, para o log (extensões que o jogo usa no present, no swapchain, no dispositivo).
///
/// # Safety
/// `p_next` é nulo ou o começo de uma cadeia de estruturas Vulkan válida.
pub unsafe fn chain_types(mut p_next: *const std::ffi::c_void) -> Vec<i32> {
    let mut out = Vec::new();
    while !p_next.is_null() && out.len() < 16 {
        let base = p_next.cast::<ash::vk::BaseInStructure<'_>>();
        out.push(unsafe { (*base).s_type }.as_raw());
        p_next = unsafe { (*base).p_next }.cast();
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("lr-log-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn the_log_rotates_at_the_cap_and_keeps_one_backup() {
        let path = dir("rotate").join("layer.log");
        let mut sink = Sink::open(path.clone(), 18).unwrap();
        sink.write_line("12345678\n");
        sink.write_line("abcdefgh\n");
        sink.write_line("nova-geracao\n");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "nova-geracao\n");
        let backup = path.with_extension("log.1");
        assert_eq!(std::fs::read_to_string(&backup).unwrap(), "12345678\nabcdefgh\n");
        sink.write_line("outra-linha-longa\n");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "outra-linha-longa\n", "segunda rotação substitui o backup");
    }

    #[test]
    fn a_symlinked_log_path_is_refused_and_a_planted_backup_is_not_written() {
        let d = dir("symlink");
        let victim = d.join("victim");
        std::fs::write(&victim, [7u8; 17]).unwrap();
        let path = d.join("layer.log");
        std::os::unix::fs::symlink(&victim, &path).unwrap();
        assert!(Sink::open(path.clone(), 16).is_none(), "symlink no caminho: log não abre");
        assert_eq!(std::fs::read(&victim).unwrap(), [7u8; 17]);

        std::fs::remove_file(&path).unwrap();
        std::os::unix::fs::symlink(&victim, d.join("layer.log.1")).unwrap();
        let mut sink = Sink::open(path.clone(), 8).unwrap();
        sink.write_line("12345678\n");
        sink.write_line("abcdefgh\n");
        assert_eq!(std::fs::read(&victim).unwrap(), [7u8; 17], "backup symlink não recebe o log");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "abcdefgh\n");
    }

    #[test]
    fn write_all_fd_writes_everything_without_the_log_mutex() {
        let path = std::env::temp_dir().join(format!("linux-reshade-log-test-{}", std::process::id()));
        let file = OpenOptions::new().create(true).truncate(true).write(true).open(&path).unwrap();
        write_all_fd(file.as_raw_fd(), b"SINAL 11\n");
        write_all_fd(file.as_raw_fd(), b"segunda linha\n");
        drop(file);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "SINAL 11\nsegunda linha\n");
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn a_busy_log_mutex_drops_the_line_instead_of_blocking() {
        let path = dir("try-lock").join("layer.log");
        let sink = Mutex::new(Sink::open(path.clone(), 1 << 20).unwrap());
        let held = sink.lock().unwrap();
        try_write(&sink, "descartada\n");
        drop(held);
        try_write(&sink, "escrita\n");
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(!text.lines().any(|l| l == "descartada"), "linha com mutex ocupado é descartada, não espera: {text}");
        assert!(text.contains("1 linha(s) descartada(s)"), "o descarte é contado na próxima escrita: {text}");
        assert!(text.contains("escrita"));
    }

    #[test]
    fn the_session_header_names_the_layer_and_the_executable() {
        let header = session_header();
        assert!(header.starts_with("sessão: layer "), "{header}");
        assert!(header.contains("executável "), "{header}");
        assert!(header.contains("ambiente ["), "{header}");
    }

    #[test]
    fn write_all_fd_with_a_bad_fd_only_fails() {
        // Não panica nem trava: é o que o handler de sinal pode encontrar.
        write_all_fd(-1, b"ninguem ouve\n");
    }
}
