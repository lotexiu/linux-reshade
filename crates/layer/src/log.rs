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

pub fn write(args: fmt::Arguments<'_>) {
    if let Some(sink) = sink() {
        // Sem cascata de poison: um pânico formatando uma linha não cala o log pelo resto da sessão.
        let mut sink = sink.lock_recover();
        sink.write_line(&format!("[linux_reshade pid={} {}] {args}\n", std::process::id(), ipc::clock()));
    }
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
}
