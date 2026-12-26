//! Leitura do estado escrito pelo app de controle (ver o crate `ipc`).

use crate::log::log;
use std::io;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicPtr, Ordering};

/// De quantos em quantos presents tentar abrir o estado compartilhado enquanto o app de controle
/// ainda não o criou (uma chamada `open`, barata).
const STATE_RETRY_EVERY: u64 = 120;

/// De quantos em quantos presents procurar o canal desta layer enquanto o app de controle não o criou.
/// Procurar é uma chamada `open` que falha (barata); o intervalo curto faz uma escolha por jogo aparecer logo.
const CHANNEL_RETRY_EVERY: u64 = 30;

/// Depois de aberto, é lido por `load` atômico, sem lock.
static CONTROL: OnceLock<ipc::Reader> = OnceLock::new();

/// Um canal aberto e o nome da layer a que ele pertence.
struct OpenChannel {
    id: String,
    reader: ipc::ChannelReader,
}

/// O canal só desta layer (escolha e parâmetros próprios), criado pelo app de controle quando o usuário
/// configura este jogo. Vale antes do canal global. Nulo até ele aparecer.
///
/// O nome da layer muda quando o jogo destrói a última instância Vulkan e cria outra no mesmo processo (o Roblox
/// faz isso ao entrar numa experiência). O app de controle passa a escrever no canal do nome novo, e a layer troca
/// de canal junto. O antigo nunca é liberado, porque outra thread pode estar lendo dele: são uns 150 KB por troca,
/// e trocas são raras.
static CHANNEL: AtomicPtr<OpenChannel> = AtomicPtr::new(std::ptr::null_mut());

fn open_channel() -> Option<&'static OpenChannel> {
    // SAFETY: o ponteiro é nulo ou veio de `Box::leak` em `find_channel`, e nada o libera.
    unsafe { CHANNEL.load(Ordering::Acquire).as_ref() }
}

/// O canal com o app de controle, se já foi aberto (por `effects_enabled`, a cada present).
pub fn reader() -> Option<&'static ipc::Reader> {
    CONTROL.get()
}

/// O canal próprio desta layer, se o app de controle já o criou.
pub fn channel() -> Option<&'static ipc::ChannelReader> {
    open_channel().map(|c| &c.reader)
}

/// O canal que passa a valer para a layer `id`, ou `None` se nada muda: já é o dela, o app de controle ainda não o
/// criou ou, numa troca, ainda não publicou nada nele (até lá vale o antigo, para os efeitos não piscarem).
fn follow(current: Option<&OpenChannel>, id: &str, open: impl FnOnce(&str) -> io::Result<Option<ipc::ChannelReader>>) -> io::Result<Option<OpenChannel>> {
    if current.is_some_and(|c| c.id == id) {
        return Ok(None);
    }
    let Some(reader) = open(id)? else { return Ok(None) };
    let empty = reader.plan_generation() == 0 && reader.selection_generation() == 0;
    if current.is_some() && empty {
        return Ok(None);
    }
    Ok(Some(OpenChannel { id: id.to_string(), reader }))
}

/// Procura o canal desta layer de tempos em tempos, e troca de canal se a layer mudou de nome. Só existe depois do
/// primeiro swapchain (é quando a layer ganha um identificador).
fn find_channel(present_number: u64) {
    if present_number % CHANNEL_RETRY_EVERY != 1 {
        return;
    }
    let Some(id) = crate::status::id() else { return };
    match follow(open_channel(), &id, ipc::ChannelReader::open) {
        Ok(Some(channel)) => {
            log!("canal próprio aberto: {id}");
            CHANNEL.store(Box::leak(Box::new(channel)), Ordering::Release);
        }
        Ok(None) => {}
        Err(e) => log!("falha ao abrir o canal próprio: {e}"),
    }
}

/// Valor atual da flag de efeitos. Enquanto o app de controle não existe, os efeitos ficam desligados.
pub fn effects_enabled(present_number: u64) -> bool {
    find_channel(present_number);
    if let Some(reader) = CONTROL.get() {
        return reader.effects_enabled();
    }
    if present_number % STATE_RETRY_EVERY == 1 {
        match ipc::Reader::open() {
            Ok(Some(reader)) => {
                log!("estado compartilhado aberto: {}", ipc::state_path().display());
                return CONTROL.get_or_init(|| reader).effects_enabled();
            }
            Ok(None) => {}
            Err(e) => log!("falha ao abrir o estado compartilhado: {e}"),
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("lr-layer-control-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn a_layer_that_changes_its_name_follows_the_new_channel_once_it_has_something() {
        let dir = dir("follow");
        let open = |id: &str| ipc::ChannelReader::open_in(&dir, id);
        // O primeiro canal vale mesmo vazio: não há outro para manter.
        assert!(follow(None, "layer-1-1", open).unwrap().is_none(), "ainda não existe");
        let first = ipc::ChannelWriter::create_in(&dir, "layer-1-1").unwrap();
        let old = follow(None, "layer-1-1", open).unwrap().expect("o canal da layer");
        first.publish_plan(&ipc::Plan::default()).unwrap();
        assert!(follow(Some(&old), "layer-1-1", open).unwrap().is_none(), "já é o dela");

        // A instância nova no mesmo processo tem outro nome. Enquanto o canal dela não existe ou está vazio, fica o antigo.
        assert!(follow(Some(&old), "layer-1-2", open).unwrap().is_none());
        let second = ipc::ChannelWriter::create_in(&dir, "layer-1-2").unwrap();
        assert!(follow(Some(&old), "layer-1-2", open).unwrap().is_none(), "vazio: nada a mostrar ainda");
        second.publish_plan(&ipc::Plan::default()).unwrap();
        let new = follow(Some(&old), "layer-1-2", open).unwrap().expect("o canal novo");
        assert_eq!(new.id, "layer-1-2");
        // As gerações dos dois coincidem: quem compara só a geração não vê a troca (ver `bundle::epoch`).
        assert_eq!(new.reader.plan_generation(), old.reader.plan_generation());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
