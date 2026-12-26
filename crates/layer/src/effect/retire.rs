//! O que sai de uso mas só pode ser destruído mais tarde: os semáforos aposentados e as criações de cadeia descartadas em segundo plano.

use super::*;
use std::collections::HashMap;
use std::sync::Mutex;
use vk_layer::guard::MutexRecover as _;

/// Limpezas em segundo plano ainda correndo, por (dispositivo, swapchain dono) em handles
/// brutos: destruir um swapchain ou o dispositivo espera as dele, e só as dele — a limpeza de
/// outro jogo não segura este, e a de outro swapchain não segura o resize deste.
static PENDING_CLEANUPS: Mutex<Option<HashMap<(u64, u64), usize>>> = Mutex::new(None);

fn pending_cleanups(device: u64) -> usize {
    PENDING_CLEANUPS.lock_recover().as_ref().map_or(0, |map| map.iter().filter(|((d, _), _)| *d == device).map(|(_, count)| *count).sum())
}

fn pending_cleanups_owner(device: u64, owner: u64) -> usize {
    PENDING_CLEANUPS.lock_recover().as_ref().and_then(|map| map.get(&(device, owner))).copied().unwrap_or(0)
}

fn cleanup_started(device: u64, owner: u64) {
    *PENDING_CLEANUPS.lock_recover().get_or_insert_with(HashMap::new).entry((device, owner)).or_default() += 1;
}

fn cleanup_finished(device: u64, owner: u64) {
    if let Some(map) = PENDING_CLEANUPS.lock_recover().as_mut()
        && let Some(count) = map.get_mut(&(device, owner))
    {
        *count = count.saturating_sub(1);
        if *count == 0 {
            map.remove(&(device, owner));
        }
    }
}

/// Quantos objetos foram vazados de propósito (timeout de fence/cleanup): vazar é o mal menor
/// diante de destruir recurso que a GPU ainda pode usar, mas fica contado e registrado.
static LEAKED: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

pub fn note_leak(what: &str) {
    let total = LEAKED.fetch_add(1, std::sync::atomic::Ordering::AcqRel) + 1;
    log!("vazamento deliberado #{total}: {what}");
}

/// Espera as limpezas em segundo plano deste dispositivo acabarem (até `timeout`); devolve se
/// acabaram. Chamada antes de destruir um swapchain ou o dispositivo: a cadeia em criação guarda
/// views das imagens dele. Quem recebe `false` não destrói o objeto de baixo — vaza ele (ver
/// `note_leak`) em vez de deixar a thread de limpeza destruir recursos de um device já destruído.
pub fn wait_cleanups(device: u64, timeout: std::time::Duration) -> bool {
    let started = Instant::now();
    while pending_cleanups(device) > 0 && started.elapsed() < timeout {
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    let done = pending_cleanups(device) == 0;
    // Evento, não quadro: só registra quando esperou de verdade ou estourou o prazo.
    if started.elapsed() >= std::time::Duration::from_millis(10) || !done {
        log!("espera das limpezas em segundo plano do dispositivo {device:#x}: {} ms ({})", started.elapsed().as_millis(), if done { "terminaram" } else { "prazo estourado" });
    }
    done
}

/// O mesmo, só as limpezas do swapchain `owner`: o resize espera a criação descartada dele
/// antes de aposentar o antigo, sem esperar a limpeza de outro swapchain do mesmo jogo.
pub fn wait_cleanups_owner(device: u64, owner: u64, timeout: std::time::Duration) -> bool {
    let started = Instant::now();
    while pending_cleanups_owner(device, owner) > 0 && started.elapsed() < timeout {
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    pending_cleanups_owner(device, owner) == 0
}

/// Destrói o resultado de uma criação de cadeia que nunca foi enviada à GPU: a cadeia inteira, os
/// efeitos novos de uma atualização parcial (antes das texturas compartilhadas que apelidam; a
/// cadeia aposentada que também as apelida já saiu antes, ver os chamadores) ou só as texturas
/// compartilhadas de uma criação que falhou.
///
/// # Safety
/// `device` válido e nenhum trabalho da GPU usando o resultado.
pub(super) unsafe fn destroy_output(out: SendOut, device: &ash::Device, owner: u64) -> DestroyOutcome {
    unsafe {
        match out {
            SendOut(Ok(Output::Full(built))) => {
                let mut dead = Fx::Ready(built);
                SwapchainFx::destroy_fx(&mut dead, device, owner)
            }
            SendOut(Ok(Output::Partial(mut partial))) => {
                for effect in partial.effects.iter_mut().flatten() {
                    effect.destroy(device);
                }
                partial.shared.destroy(device);
                DestroyOutcome::Done
            }
            SendOut(Err(mut failure)) => {
                if let Some(shared) = failure.shared.as_mut() {
                    shared.destroy(device);
                }
                DestroyOutcome::Done
            }
        }
    }
}

/// Descarta uma criação em andamento sem parar o jogo: outra thread espera o fim da criação e
/// destrói o resultado (que a GPU nunca usou). Se nem a thread de limpeza nascer, a espera e a
/// destruição acontecem aqui mesmo — demoram, mas a thread de criação nunca fica desanexada
/// mexendo em handles de um swapchain/dispositivo que já pode ter sido destruído.
pub(super) fn discard_job_in_background(fx: &mut Fx, device: &ash::Device, owner: u64) {
    let Fx::Building(mut job) = std::mem::replace(fx, Fx::Unbuilt) else { return };
    discard_parts(job.thread.take(), job.result.take(), device, owner);
}

/// O mesmo descarte, a partir das peças de um job já retirado do swapchain (o caminho de destroy
/// que desistiu de esperar o `join`).
pub(super) fn discard_parts(thread: Option<std::thread::JoinHandle<()>>, result: Option<std::sync::mpsc::Receiver<SendOut>>, device: &ash::Device, owner: u64) {
    let (Some(thread), Some(result)) = (thread, result) else { return };
    let key = device.handle().as_raw();
    cleanup_started(key, owner);
    // A thread de criação só é entregue à de limpeza por este slot: se o spawn falhar, ela continua
    // aqui e é esperada nesta thread, em vez de ser desanexada junto com a closure descartada.
    let slot = std::sync::Arc::new(Mutex::new(Some((thread, result))));
    let spawned = std::thread::Builder::new().name("lr-cleanup".into()).spawn({
        let slot = slot.clone();
        let device = device.clone();
        move || {
            if let Some((thread, result)) = slot.lock_recover().take() {
                // SAFETY: a cadeia acabou de ser criada e nunca foi enviada à GPU.
                unsafe { finish_discard(thread, result, &device, owner) };
            }
            cleanup_finished(key, owner);
        }
    });
    if let Err(e) = spawned {
        log!("não consegui criar a thread de limpeza ({e}): espero a criação da cadeia aqui mesmo");
        if let Some((thread, result)) = slot.lock_recover().take() {
            // SAFETY: como acima.
            unsafe { finish_discard(thread, result, device, owner) };
        }
        cleanup_finished(key, owner);
    }
}

/// Espera o fim da criação e destrói o resultado, seja ele qual for.
///
/// # Safety
/// `device` válido durante toda a espera (quem destrói o dispositivo espera as limpezas, ou vaza ele).
unsafe fn finish_discard(thread: std::thread::JoinHandle<()>, result: std::sync::mpsc::Receiver<SendOut>, device: &ash::Device, owner: u64) {
    match result.recv() {
        Ok(out) => { unsafe { destroy_output(out, device, owner) }; }
        Err(_) => log!("a thread de criação da cadeia morreu sem entregar resultado"),
    }
    let _ = thread.join();
}

/// Uma cadeia cuja fence não sinalizou a tempo: fica viva, sem ser destruída, até as fences
/// sinalizarem (conferido a cada present) ou o dispositivo morrer. Destruir no timeout era
/// destruir imagens/views/pools que a GPU ainda podia estar executando.
struct RetiredChain {
    device: u64,
    /// Handle do swapchain dono (0 se nenhum): destruir esse swapchain com a cadeia aposentada
    /// vazaria as imagens debaixo das views dela, então ele vaza junto.
    owner: u64,
    built: Built,
}

// SAFETY: como `SwapchainFx`, só handles do Vulkan; o acesso é sob o mutex do registro e a
// destruição acontece numa thread de present/destroy do mesmo dispositivo.
unsafe impl Send for RetiredChain {}

static RETIRED_CHAINS: Mutex<Vec<RetiredChain>> = Mutex::new(Vec::new());

/// A espera de fence autoriza destruir? Só com sinalização confirmada: timeout e device perdido
/// significam "a GPU ainda pode usar", e o destino é aposentar, não destruir.
pub(super) fn may_destroy(wait: Result<(), vk::Result>) -> bool {
    wait.is_ok()
}

/// Aposenta a cadeia em vez de destruí-la (ver [`RetiredChain`]).
pub(super) fn retire_built(device: &ash::Device, owner: u64, built: Built, why: &str) {
    let mut retired = RETIRED_CHAINS.lock_recover();
    retired.push(RetiredChain { device: device.handle().as_raw(), owner, built });
    log!("cadeia aposentada sem destruir ({why}): {} aguardando as fences sinalizarem", retired.len());
}

fn fences_signaled(device: &ash::Device, built: &Built) -> bool {
    built.fences.is_empty() || may_destroy(unsafe { device.wait_for_fences(&built.fences, true, 0) })
}

/// Destrói as cadeias aposentadas deste dispositivo cujas fences já sinalizaram (todas, com
/// `all` — só com o dispositivo ocioso confirmado) e devolve quantas restam dele.
///
/// # Safety
/// `device` válido; com `all`, a GPU não pode estar executando trabalho dele.
pub unsafe fn reap_retired_chains(device: &ash::Device, all: bool) -> usize {
    let key = device.handle().as_raw();
    let (to_destroy, remaining) = {
        let mut retired = RETIRED_CHAINS.lock_recover();
        let (mut mine, mut keep) = (Vec::new(), Vec::new());
        for chain in retired.drain(..) {
            if chain.device == key && (all || fences_signaled(device, &chain.built)) {
                mine.push(chain.built);
            } else {
                keep.push(chain);
            }
        }
        let remaining = keep.iter().filter(|chain| chain.device == key).count();
        *retired = keep;
        (mine, remaining)
    };
    for built in to_destroy {
        unsafe { SwapchainFx::destroy_built_now(built, device) };
    }
    remaining
}

/// Quantas cadeias aposentadas deste dispositivo ainda referenciam o swapchain `owner` ou a
/// imagem de profundidade `depth_image` (o que for `Some`): destruir esse objeto agora deixaria
/// views da cadeia, ou a cópia de profundidade dela, apontando para imagem destruída.
pub fn retired_chains_touching(device: u64, owner: Option<u64>, depth_image: Option<u64>) -> usize {
    RETIRED_CHAINS
        .lock()
        .unwrap()
        .iter()
        .filter(|chain| chain.device == device && (owner.is_some_and(|o| o != 0 && chain.owner == o) || depth_image.is_some_and(|image| chain.built.depth_key.is_some_and(|key| key.0 == image) || !chain.built.fences_reading(image).is_empty())))
        .count()
}

/// Vaza de propósito as cadeias aposentadas deste dispositivo (ele vai vazar junto, ou já se
/// perdeu): devolve quantas eram.
pub fn leak_retired_chains(device: u64) -> usize {
    let mut retired = RETIRED_CHAINS.lock_recover();
    let (mine, keep): (Vec<_>, Vec<_>) = std::mem::take(&mut *retired).into_iter().partition(|chain| chain.device == device);
    *retired = keep;
    let count = mine.len();
    std::mem::forget(mine);
    count
}

pub(crate) fn retire_semaphores(device: &ash::Device, semaphores: impl Iterator<Item = vk::Semaphore>) {
    let key = device.handle().as_raw();
    let mut retired = RETIRED_SEMAPHORES.lock_recover();
    retired.extend(semaphores.map(|s| (key, s, SEMAPHORE_RETIRE_PRESENTS)));
}

/// Conta um present para os semáforos aposentados deste dispositivo e destrói os que chegaram ao fim (todos, com `all`).
pub unsafe fn reap_semaphores(device: &ash::Device, all: bool) {
    let key = device.handle().as_raw();
    let mut retired = RETIRED_SEMAPHORES.lock_recover();
    retired.retain_mut(|(owner, semaphore, left)| {
        if *owner != key {
            return true;
        }
        *left = left.saturating_sub(1);
        if all || *left == 0 {
            unsafe { device.destroy_semaphore(*semaphore, None) };
            false
        } else {
            true
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wait_cleanups_only_waits_for_its_own_device() {
        let (mine, other) = (0xC1EA_0001, 0xC1EA_0002);
        cleanup_started(mine, 7);
        assert!(wait_cleanups(other, std::time::Duration::from_millis(20)), "a limpeza de outro dispositivo não segura este");
        assert!(!wait_cleanups(mine, std::time::Duration::from_millis(20)), "com limpeza pendente, desiste e avisa");
        assert!(wait_cleanups_owner(mine, 8, std::time::Duration::from_millis(20)), "a limpeza de outro swapchain não segura o resize deste");
        assert!(!wait_cleanups_owner(mine, 7, std::time::Duration::from_millis(20)), "a limpeza do próprio swapchain segura");
        cleanup_finished(mine, 7);
        assert!(wait_cleanups(mine, std::time::Duration::from_millis(20)));
        assert!(wait_cleanups_owner(mine, 7, std::time::Duration::from_millis(20)));
    }
    #[test]
    fn only_a_signaled_fence_authorizes_destroying() {
        assert!(may_destroy(Ok(())));
        assert!(!may_destroy(Err(vk::Result::TIMEOUT)), "timeout: a GPU ainda pode usar");
        assert!(!may_destroy(Err(vk::Result::ERROR_DEVICE_LOST)));
    }

    /// Com Vulkan de verdade (lavapipe no ambiente de teste): uma cadeia cuja fence nunca
    /// sinaliza é aposentada sem destruir nada, continua aposentada nas conferências seguintes e
    /// só é destruída depois que a fence sinaliza. Sem dispositivo Vulkan, o teste se pula.
    #[test]
    fn a_chain_whose_fence_never_signals_is_retired_not_destroyed() {
        let Ok(entry) = (unsafe { ash::Entry::load() }) else {
            eprintln!("sem loader Vulkan: teste pulado");
            return;
        };
        // Validation ligada quando disponível: destruir a cadeia aposentada fora de ordem acusaria aqui.
        let validation = unsafe { entry.enumerate_instance_layer_properties() }.is_ok_and(|layers| layers.iter().any(|layer| layer.layer_name_as_c_str().is_ok_and(|name| name == c"VK_LAYER_KHRONOS_validation")));
        let layer_names: Vec<*const std::ffi::c_char> = if validation { vec![c"VK_LAYER_KHRONOS_validation".as_ptr()] } else { Vec::new() };
        let Ok(instance) = (unsafe { entry.create_instance(&vk::InstanceCreateInfo::default().enabled_layer_names(&layer_names), None) }) else {
            eprintln!("sem instância Vulkan: teste pulado");
            return;
        };
        let physical = unsafe { instance.enumerate_physical_devices() }.ok().and_then(|devices| devices.into_iter().next());
        let Some(physical) = physical else {
            eprintln!("sem dispositivo Vulkan: teste pulado");
            unsafe { instance.destroy_instance(None) };
            return;
        };
        unsafe {
            let priorities = [1.0];
            let queues = [vk::DeviceQueueCreateInfo::default().queue_family_index(0).queue_priorities(&priorities)];
            let device = instance.create_device(physical, &vk::DeviceCreateInfo::default().queue_create_infos(&queues), None).expect("dispositivo");
            let queue = device.get_device_queue(0, 0);
            // Fence que ninguém sinaliza: é o timeout do destroy, sem esperar os 5 s.
            let fence = device.create_fence(&vk::FenceCreateInfo::default(), None).expect("fence");
            assert!(!may_destroy(device.wait_for_fences(&[fence], true, 50_000_000)), "fence sem sinalizar não autoriza destruir");
            let owner = 0xFE11_CE00;
            let built = Built { chain: Chain::default(), signature: Vec::new(), origin: Vec::new(), depth_key: Some((0xDEAD, 0)), upside: None, skipped: Vec::new(), params: Vec::new(), semaphores: Vec::new(), fences: vec![fence], depth_sources: vec![0xBEEF], gpu: None, scratch: Default::default() };
            retire_built(&device, owner, built, "teste");
            assert_eq!(retired_chains_touching(device.handle().as_raw(), Some(owner), None), 1);
            assert_eq!(retired_chains_touching(device.handle().as_raw(), None, Some(0xDEAD)), 1);
            assert_eq!(retired_chains_touching(device.handle().as_raw(), None, Some(0xBEEF)), 1, "a cópia de profundidade dela pode ainda ler esta imagem");
            assert_eq!(reap_retired_chains(&device, false), 1, "sem sinalizar, nada é destruído e o fluxo segue");
            // Um envio vazio sinaliza a fence: agora a aposentadoria pode ser destruída.
            device.queue_submit(queue, &[vk::SubmitInfo::default()], fence).expect("envio vazio");
            device.wait_for_fences(&[fence], true, 5_000_000_000).expect("fence sinaliza");
            assert_eq!(reap_retired_chains(&device, false), 0, "sinalizou: a cadeia aposentada é destruída");
            assert_eq!(retired_chains_touching(device.handle().as_raw(), Some(owner), None), 0);
            device.destroy_device(None);
            instance.destroy_instance(None);
        }
    }
}
