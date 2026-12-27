//! A trava do daemon: um só daemon por usuário, e o carimbo do executável que o painel confere para trocar um daemon de versão antiga.

use rustix::fs::{FlockOperation, flock};
use std::fs::File;
use std::path::{Path, PathBuf};

fn lock_path() -> PathBuf {
    super::state_dir().join("daemon.lock")
}

/// Abre a trava só para perguntar, sem criar nada. Aceita permissões largas, ao contrário de `open_private_read`: os daemons de antes
/// da série de segurança a criavam 0644, e recusá-la fazia o programa novo achar que não havia daemon (o antigo seguia rodando). O que
/// se lê daqui é só um carimbo para comparar, o dono continua conferido e o diretório é 0700.
fn open_to_ask(path: &Path) -> std::io::Result<File> {
    use std::os::unix::fs::OpenOptionsExt;
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags((rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::NONBLOCK).bits() as i32)
        .open(path)?;
    super::check_private_file(path, &file.metadata()?)?;
    Ok(file)
}

fn open() -> std::io::Result<File> {
    let dir = super::state_dir();
    super::ensure_private_dir(&dir)?;
    super::open_private_file(&dir.join("daemon.lock"))
}

/// Pega a trava do daemon. `None` se outro daemon já a tem. Quem pega deve guardar o `File` enquanto viver.
pub fn acquire() -> Option<File> {
    let file = open().ok()?;
    flock(&file, FlockOperation::NonBlockingLockExclusive).ok().map(|()| file)
}

/// O "carimbo" de um executável (tamanho e data): dois daemons de builds diferentes têm carimbos diferentes.
pub fn exe_stamp(path: &std::path::Path) -> Option<String> {
    let meta = std::fs::metadata(path).ok()?;
    let secs = meta.modified().ok()?.duration_since(std::time::UNIX_EPOCH).ok()?.as_secs();
    Some(format!("{}:{secs}", meta.len()))
}

/// O daemon que pegou a trava diz aqui de que build ele é (para o painel notar um daemon antigo sobrevivendo a uma atualização).
pub fn publish(file: &File, stamp: &str) {
    use std::os::unix::fs::FileExt;
    let _ = file.set_len(0);
    let _ = file.write_all_at(stamp.as_bytes(), 0);
}

/// O carimbo que o daemon em execução publicou (vazio: um daemon de antes de existir o carimbo). `None` se não há daemon.
pub fn running_stamp() -> Option<String> {
    stamp_at(&lock_path())
}

fn stamp_at(path: &Path) -> Option<String> {
    if !is_held(path) {
        return None;
    }
    // Leitura limitada e sem seguir symlink: o carimbo tem dezenas de bytes.
    let text = open_to_ask(path)
        .and_then(|file| {
            use std::io::Read;
            let mut text = String::new();
            file.take(256).read_to_string(&mut text)?;
            Ok(text)
        })
        .unwrap_or_default();
    Some(text.trim().to_string())
}

/// O processo que segura a trava (lido de `/proc/locks`: vale também para daemons que não publicaram nada).
pub fn holder_pid() -> Option<u32> {
    use std::os::unix::fs::MetadataExt;
    let inode = std::fs::metadata(super::state_dir().join("daemon.lock")).ok()?.ino();
    let locks = std::fs::read_to_string("/proc/locks").ok()?;
    locks.lines().find_map(|line| {
        let f: Vec<&str> = line.split_whitespace().collect();
        let id = f.iter().find(|w| w.matches(':').count() == 2)?;
        (f.get(1) == Some(&"FLOCK") && id.rsplit(':').next()?.parse::<u64>().ok()? == inode).then(|| f.get(4)?.parse().ok())?
    })
}

/// Há um daemon rodando?
pub fn is_running() -> bool {
    is_held(&lock_path())
}

fn is_held(path: &Path) -> bool {
    // Só pergunta: não cria diretório nem arquivo como efeito colateral.
    let Ok(file) = open_to_ask(path) else { return false };
    // Se a trava compartilhada vem, ninguém a segura de forma exclusiva: não há daemon.
    flock(&file, FlockOperation::NonBlockingLockShared).is_err()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    /// Um daemon da versão de novembro segura uma trava 0644: o programa novo tem de vê-lo e ler o carimbo, senão não o troca.
    #[test]
    fn a_lock_left_by_an_older_daemon_with_wide_permissions_is_seen() {
        let dir = std::env::temp_dir().join(format!("lr-daemon-lock-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("daemon.lock");
        std::fs::write(&path, "123:456").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert!(!is_held(&path), "ninguém a segura ainda");
        assert_eq!(stamp_at(&path), None);

        let held = File::options().read(true).write(true).open(&path).unwrap();
        flock(&held, FlockOperation::NonBlockingLockExclusive).unwrap();
        assert!(is_held(&path));
        assert_eq!(stamp_at(&path).as_deref(), Some("123:456"));

        drop(held);
        assert!(!is_held(&path), "o daemon saiu");

        // Um symlink plantado no lugar dela continua sem valer.
        let link = dir.join("link.lock");
        std::os::unix::fs::symlink(&path, &link).unwrap();
        assert!(!is_held(&link));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
