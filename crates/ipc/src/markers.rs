//! Marcadores na pasta de estado que a layer lê: "processando" (o vigia compilando), o controle que a pessoa edita (overlay) e a medição ligada.

use super::*;

/// Quem está compilando efeitos para os jogos (o vigia do daemon) deixa um marcador `busy-<pid>-<n>` na pasta de estado enquanto trabalha: a layer
/// o vê e mostra o ícone de "processando" no jogo. O marcador some ao soltar o guarda; um que ficou para trás (processo morto) vale só por
/// [`BUSY_MAX_AGE`].
pub struct BusyGuard {
    path: Option<PathBuf>,
}

impl Drop for BusyGuard {
    fn drop(&mut self) {
        if let Some(path) = self.path.take() {
            let _ = fs::remove_file(path);
        }
    }
}

/// Quanto tempo um marcador de "processando" é crível sem ser renovado.
pub const BUSY_MAX_AGE: std::time::Duration = std::time::Duration::from_secs(120);

pub fn busy_guard_in(dir: &std::path::Path) -> BusyGuard {
    static COUNTER: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    if ensure_private_dir(dir).is_err() {
        return BusyGuard { path: None };
    }
    let path = dir.join(format!("busy-{}-{}", std::process::id(), COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed)));
    // create_new + O_NOFOLLOW: nome ocupado/plantado não vira escrita no alvo.
    let created = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32)
        .open(&path)
        .is_ok();
    BusyGuard { path: created.then_some(path) }
}

pub fn busy_guard() -> BusyGuard {
    busy_guard_in(&state_dir())
}

/// Há alguém compilando para os jogos agora?
pub fn busy_now_in(dir: &std::path::Path) -> bool {
    let Ok(entries) = fs::read_dir(dir) else { return false };
    entries.flatten().any(|e| {
        // symlink_metadata: link plantado para arquivo novo não finge "processando".
        e.file_name().to_string_lossy().starts_with("busy-")
            && e.path().symlink_metadata().is_ok_and(|m| {
                m.is_file() && m.uid() == rustix::process::getuid().as_raw() && m.modified().ok().and_then(|t| t.elapsed().ok()).is_some_and(|age| age < BUSY_MAX_AGE)
            })
    })
}

pub fn busy_now() -> bool {
    busy_now_in(&state_dir())
}

/// O controle que a pessoa está editando no painel, para os efeitos que mostram um auxílio visual enquanto se edita
/// (`source = "overlay_active"`, como os pontos do autofoco do Depth of Field). O arquivo guarda o efeito e o uniform; vale
/// por pouco tempo depois da última edição.
fn overlay_file(dir: &std::path::Path, game: &str) -> Option<PathBuf> {
    (!game.is_empty() && !game.starts_with('.') && !game.contains(['/', '\\', '\0'])).then(|| dir.join(format!("overlay-{game}")))
}

pub fn set_overlay_in(dir: &std::path::Path, game: &str, effect: &str, uniform: &str) -> io::Result<()> {
    let Some(file) = overlay_file(dir, game) else { return Ok(()) };
    ensure_private_dir(dir)?;
    write_private_file(&file, format!("{effect}\n{uniform}\n").as_bytes())
}

pub fn set_overlay(game: &str, effect: &str, uniform: &str) -> io::Result<()> {
    set_overlay_in(&state_dir(), game, effect, uniform)
}

/// `(efeito, uniform)` editado nos últimos `max_age`; `None` se faz mais tempo (ou nunca).
pub fn overlay_in(dir: &std::path::Path, game: &str, max_age: std::time::Duration) -> Option<(String, String)> {
    let file = overlay_file(dir, game)?;
    let age = fs::symlink_metadata(&file).and_then(|m| m.modified()).ok()?.elapsed().unwrap_or_default();
    if age > max_age {
        return None;
    }
    let text = read_control_file(&file, 4096)?;
    let mut lines = text.lines();
    Some((lines.next()?.to_string(), lines.next()?.to_string()))
}

pub fn overlay(game: &str, max_age: std::time::Duration) -> Option<(String, String)> {
    overlay_in(&state_dir(), game, max_age)
}

/// A medição de desempenho da layer liga e desliga por um marcador no estado compartilhado (medir custa um pouco: a layer só mede
/// quando alguém pediu).
const STATS_FILE: &str = "stats-on";

pub fn stats_on_in(dir: &std::path::Path) -> bool {
    private_file_exists(&dir.join(STATS_FILE))
}

pub fn stats_on() -> bool {
    stats_on_in(&state_dir())
}

pub fn set_stats_on_in(dir: &std::path::Path, on: bool) -> io::Result<()> {
    match (on, stats_on_in(dir)) {
        (true, false) => {
            ensure_private_dir(dir)?;
            write_private_file(&dir.join(STATS_FILE), b"")
        }
        (false, true) => fs::remove_file(dir.join(STATS_FILE)),
        _ => Ok(()),
    }
}

pub fn set_stats_on(on: bool) -> io::Result<()> {
    set_stats_on_in(&state_dir(), on)
}

/// O marcador "há mudança de preset/definições esperando a próxima abertura" (`safe-pending-<jogo>`,
/// com o id da layer dentro): o vigia o cria quando o modo seguro adia uma troca que recriaria a
/// cadeia com o jogo aberto, e o painel o lê para mostrar o pendente. O id dentro separa um
/// pendente de verdade de um marcador velho de uma sessão que já fechou.
fn safe_pending_file(dir: &std::path::Path, game: &str) -> Option<PathBuf> {
    (!game.is_empty() && !game.starts_with('.') && !game.contains(['/', '\\', '\0'])).then(|| dir.join(format!("safe-pending-{game}")))
}

pub fn set_safe_pending_in(dir: &std::path::Path, game: &str, layer_id: Option<&str>) -> io::Result<()> {
    let Some(file) = safe_pending_file(dir, game) else { return Ok(()) };
    match layer_id {
        Some(id) => {
            ensure_private_dir(dir)?;
            write_private_file(&file, format!("{id}\n").as_bytes())
        }
        None => match fs::remove_file(&file) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        },
    }
}

pub fn set_safe_pending(game: &str, layer_id: Option<&str>) -> io::Result<()> {
    set_safe_pending_in(&state_dir(), game, layer_id)
}

/// O id da layer para a qual há mudança pendente neste jogo, se houver marcador.
pub fn safe_pending_in(dir: &std::path::Path, game: &str) -> Option<String> {
    let file = safe_pending_file(dir, game)?;
    let text = read_control_file(&file, 1024)?;
    let id = text.lines().next()?.trim();
    (!id.is_empty()).then(|| id.to_string())
}

pub fn safe_pending(game: &str) -> Option<String> {
    safe_pending_in(&state_dir(), game)
}
