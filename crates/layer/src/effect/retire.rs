//! O que sai de uso mas só pode ser destruído mais tarde: os semáforos aposentados e as criações de cadeia descartadas em segundo plano.

use super::*;
use std::collections::HashMap;
use std::sync::Mutex;

/// Limpezas em segundo plano ainda correndo, por dispositivo (handle bruto): destruir um swapchain
/// ou o dispositivo espera as dele, e só as dele — a limpeza de outro jogo não segura este.
static PENDING_CLEANUPS: Mutex<Option<HashMap<u64, usize>>> = Mutex::new(None);

fn pending_cleanups(device: u64) -> usize {
    PENDING_CLEANUPS.lock().unwrap().as_ref().and_then(|map| map.get(&device)).copied().unwrap_or(0)
}

fn cleanup_started(device: u64) {
    *PENDING_CLEANUPS.lock().unwrap().get_or_insert_with(HashMap::new).entry(device).or_default() += 1;
}

fn cleanup_finished(device: u64) {
    if let Some(map) = PENDING_CLEANUPS.lock().unwrap().as_mut()
        && let Some(count) = map.get_mut(&device)
    {
        *count = count.saturating_sub(1);
        if *count == 0 {
            map.remove(&device);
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
    pending_cleanups(device) == 0
}

/// Destrói o resultado de uma criação de cadeia que nunca foi enviada à GPU: a cadeia inteira, os
/// efeitos novos de uma atualização parcial (antes das texturas compartilhadas que apelidam; a
/// cadeia aposentada que também as apelida já saiu antes, ver os chamadores) ou só as texturas
/// compartilhadas de uma criação que falhou.
///
/// # Safety
/// `device` válido e nenhum trabalho da GPU usando o resultado.
pub(super) unsafe fn destroy_output(out: SendOut, device: &ash::Device, owner: u64) {
    unsafe {
        match out {
            SendOut(Ok(Output::Full(built))) => {
                let mut dead = Fx::Ready(built);
                SwapchainFx::destroy_fx(&mut dead, device, owner);
            }
            SendOut(Ok(Output::Partial(mut partial))) => {
                for effect in partial.effects.iter_mut().flatten() {
                    effect.destroy(device);
                }
                partial.shared.destroy(device);
            }
            SendOut(Err(mut failure)) => {
                if let Some(shared) = failure.shared.as_mut() {
                    shared.destroy(device);
                }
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
    cleanup_started(key);
    // A thread de criação só é entregue à de limpeza por este slot: se o spawn falhar, ela continua
    // aqui e é esperada nesta thread, em vez de ser desanexada junto com a closure descartada.
    let slot = std::sync::Arc::new(Mutex::new(Some((thread, result))));
    let spawned = std::thread::Builder::new().name("lr-cleanup".into()).spawn({
        let slot = slot.clone();
        let device = device.clone();
        move || {
            if let Some((thread, result)) = slot.lock().unwrap().take() {
                // SAFETY: a cadeia acabou de ser criada e nunca foi enviada à GPU.
                unsafe { finish_discard(thread, result, &device, owner) };
            }
            cleanup_finished(key);
        }
    });
    if let Err(e) = spawned {
        log!("não consegui criar a thread de limpeza ({e}): espero a criação da cadeia aqui mesmo");
        if let Some((thread, result)) = slot.lock().unwrap().take() {
            // SAFETY: como acima.
            unsafe { finish_discard(thread, result, device, owner) };
        }
        cleanup_finished(key);
    }
}

/// Espera o fim da criação e destrói o resultado, seja ele qual for.
///
/// # Safety
/// `device` válido durante toda a espera (quem destrói o dispositivo espera as limpezas, ou vaza ele).
unsafe fn finish_discard(thread: std::thread::JoinHandle<()>, result: std::sync::mpsc::Receiver<SendOut>, device: &ash::Device, owner: u64) {
    match result.recv() {
        Ok(out) => unsafe { destroy_output(out, device, owner) },
        Err(_) => log!("a thread de criação da cadeia morreu sem entregar resultado"),
    }
    let _ = thread.join();
}

pub(crate) fn retire_semaphores(device: &ash::Device, semaphores: impl Iterator<Item = vk::Semaphore>) {
    let key = device.handle().as_raw();
    let mut retired = RETIRED_SEMAPHORES.lock().unwrap();
    retired.extend(semaphores.map(|s| (key, s, SEMAPHORE_RETIRE_PRESENTS)));
}

/// Conta um present para os semáforos aposentados deste dispositivo e destrói os que chegaram ao fim (todos, com `all`).
pub unsafe fn reap_semaphores(device: &ash::Device, all: bool) {
    let key = device.handle().as_raw();
    let mut retired = RETIRED_SEMAPHORES.lock().unwrap();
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
        cleanup_started(mine);
        assert!(wait_cleanups(other, std::time::Duration::from_millis(20)), "a limpeza de outro dispositivo não segura este");
        assert!(!wait_cleanups(mine, std::time::Duration::from_millis(20)), "com limpeza pendente, desiste e avisa");
        cleanup_finished(mine);
        assert!(wait_cleanups(mine, std::time::Duration::from_millis(20)));
    }
}
