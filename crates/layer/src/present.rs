//! `vkQueuePresentKHR`: ponto onde o efeito é aplicado, no mesmo frame que o jogo acabou de desenhar.
//!
//! Classe de degradação (pânico capturado): o trabalho da layer (captura, efeito, fim de quadro
//! da profundidade) roda dentro de um guard; se panicar, o dispositivo é marcado como morto e o
//! present original do jogo é repassado sem efeito. O repasse fica fora do guard para nunca
//! acontecer duas vezes. Janela residual conhecida: um pânico depois de o submit do efeito/captura
//! já ter consumido os semáforos do jogo e antes de o semáforo substituto voltar faria o present
//! original esperar semáforo gasto — por isso o código pós-submit não indexa nem desembrulha
//! nada (ver `effect::process`), e o pânico forçado de teste fica antes de qualquer submit.

use crate::control::effects_enabled;
use crate::effect;
use crate::log::log;
use crate::state::{DEVICES, DeviceData};
use ash::vk::{self, Handle};
use std::sync::OnceLock;
use std::sync::atomic::Ordering;
use vk_layer::dispatch::dispatch_key;
use vk_layer::guard::{MutexRecover as _, guarded};

/// Um log a cada tantos presents (a primeira apresentação sempre é registrada).
const PRESENT_LOG_EVERY: u64 = 300;
/// Quantos presents com resultado diferente de SUCCESS registrar (evita inundar o log).
const ODD_PRESENT_LOG_MAX: u64 = 20;

/// Teste do guard: `LINUX_RESHADE_TEST_PANIC=present` faz o trabalho do present panicar (antes de
/// qualquer submit) para provar que o jogo segue apresentando sem efeito. Lido uma vez só.
fn test_panic() -> bool {
    static TEST_PANIC: OnceLock<bool> = OnceLock::new();
    *TEST_PANIC.get_or_init(|| std::env::var_os("LINUX_RESHADE_TEST_PANIC").is_some_and(|v| v == "present"))
}

/// O que o trabalho guardado do present decidiu: qual semáforo o present espera no lugar dos do
/// jogo (`None` = apresenta como o jogo pediu) e os tempos para a medição.
struct Plan {
    wait: Option<vk::Semaphore>,
    n: u64,
    process_time: Option<std::time::Duration>,
    depth_time: Option<std::time::Duration>,
    before_driver: Option<std::time::Duration>,
}

/// O trabalho da layer num present (tudo menos o repasse ao próximo elo).
///
/// # Safety
/// `p_present_info` é o `VkPresentInfoKHR` recebido do jogo, e `queue` a fila do present.
unsafe fn plan(data: &DeviceData, queue: vk::Queue, p_present_info: *const vk::PresentInfoKHR<'_>) -> Plan {
    unsafe {
        if test_panic() {
            panic!("pânico forçado de teste no present (LINUX_RESHADE_TEST_PANIC=present)");
        }
        let measure = crate::stats::enabled();
        let started = measure.then(std::time::Instant::now);
        let n = data.presents.fetch_add(1, Ordering::Relaxed) + 1;
        if n == 1 || n % PRESENT_LOG_EVERY == 0 {
            log!("vkQueuePresentKHR #{n}");
        }
        if n <= 2 {
            let info = &*p_present_info;
            log!("vkQueuePresentKHR #{n}: swapchains={} esperas={} fila={:#x} estruturas encadeadas {:?}", info.swapchain_count, info.wait_semaphore_count, queue.as_raw(), crate::log::chain_types(info.p_next));
        }
        let enabled = effects_enabled(n);
        if data.last_effects.swap(enabled, Ordering::Relaxed) != enabled {
            log!("efeitos {} (present #{n})", if enabled { "LIGADOS" } else { "DESLIGADOS" });
        }

        // Captura de tela pedida: a cópia do quadro do jogo (sem efeitos) entra na fila antes do efeito, que passa a esperar por ela.
        let info = &*p_present_info;
        let mut effect_info = *info;
        let mut before = None;
        let mut also_without = false;
        let mut number = 0;
        let pre_wait;
        if info.swapchain_count == 1
            && let Some(request) = crate::screenshot::poll()
        {
            let (swapchain, index) = (*info.p_swapchains, *info.p_image_indices as usize);
            let family = data.queues.lock_recover().get(&queue.as_raw()).copied();
            if let (Some(target), Some(family)) = (effect::frame_target(data, swapchain.as_raw(), index), family) {
                let waits = std::slice::from_raw_parts(info.p_wait_semaphores, info.wait_semaphore_count as usize);
                before = crate::screenshot::capture(data, queue, family, target, waits, request.number);
                also_without = request.also_without_effects;
                number = request.number;
            }
        }
        if let Some(capture) = &before {
            pre_wait = [capture.semaphore];
            effect_info.wait_semaphore_count = 1;
            effect_info.p_wait_semaphores = pre_wait.as_ptr();
        }

        // Com o efeito aplicado, o present passa a esperar o semáforo do efeito, não os do jogo
        // (que o submit do efeito já consumiu).
        let process_started = measure.then(std::time::Instant::now);
        let effect_semaphore = effect::process(data, queue, &effect_info, enabled, before.is_none());
        let process_time = process_started.map(|t| t.elapsed());
        if enabled {
            data.depth.fx_presents[usize::from(effect_semaphore.is_some() || data.depth.resignal_applied.swap(false, Ordering::Relaxed))].fetch_add(1, Ordering::Relaxed);
        }
        // O que o present espera: o efeito; ou, sem efeito mas com captura, a cópia (que consumiu os semáforos do jogo).
        let mut final_wait = effect_semaphore.or(before.as_ref().map(|c| c.semaphore));
        if let Some(pre) = before {
            let family = data.queues.lock_recover().get(&queue.as_raw()).copied().unwrap_or(0);
            match (effect_semaphore, effect::frame_target(data, (*info.p_swapchains).as_raw(), *info.p_image_indices as usize)) {
                (Some(effect_done), Some(target)) => {
                    // Com efeitos: a cópia do resultado espera o efeito e o present espera a cópia.
                    let after = crate::screenshot::capture(data, queue, family, target, &[effect_done], number);
                    if let Some(after) = &after {
                        final_wait = Some(after.semaphore);
                    }
                    if also_without {
                        crate::screenshot::finish(data, pre, ipc::shot::Kind::WithoutEffects);
                    } else {
                        crate::screenshot::finish_discard(data, pre);
                    }
                    if let Some(after) = after {
                        crate::screenshot::finish(data, after, ipc::shot::Kind::WithEffects);
                    }
                }
                _ => crate::screenshot::finish(data, pre, ipc::shot::Kind::WithEffects),
            }
        }

        let depth_started = measure.then(std::time::Instant::now);
        // O fim de quadro da profundidade degrada sozinho: um pânico aqui mata a observação,
        // não os efeitos nem o present.
        if guarded(|| crate::depth::end_frame(data, effect::largest_extent(data))).is_err() {
            data.depth.mark_dead("vkQueuePresentKHR (fim de quadro da profundidade)");
        }
        let depth_time = depth_started.map(|t| t.elapsed());
        Plan { wait: final_wait, n, process_time, depth_time, before_driver: started.map(|t| t.elapsed()) }
    }
}

pub unsafe extern "system" fn queue_present(
    queue: vk::Queue,
    p_present_info: *const vk::PresentInfoKHR<'_>,
) -> vk::Result {
    unsafe {
        // A Queue compartilha a chave de dispatch do Device.
        let Some(data) = DEVICES.get(dispatch_key(queue.as_raw())) else {
            // Fila de dispositivo não registrado: apresenta sem efeito em vez de DEVICE_LOST.
            if let Some(next) = crate::proc_addr::forward::<vk::PFN_vkQueuePresentKHR>("vkQueuePresentKHR") {
                return next(queue, p_present_info);
            }
            return vk::Result::ERROR_DEVICE_LOST;
        };
        if data.is_dead() {
            return (data.swapchain.queue_present_khr)(queue, p_present_info);
        }
        let plan = match guarded(|| plan(&data, queue, p_present_info)) {
            Ok(plan) => plan,
            Err(()) => {
                data.mark_dead("vkQueuePresentKHR");
                return (data.swapchain.queue_present_khr)(queue, p_present_info);
            }
        };
        let wait = [plan.wait.unwrap_or_default()];
        let patched;
        let p_info = if plan.wait.is_some() {
            let mut copy = *p_present_info;
            copy.wait_semaphore_count = 1;
            copy.p_wait_semaphores = wait.as_ptr();
            patched = copy;
            &patched as *const vk::PresentInfoKHR<'_>
        } else {
            p_present_info
        };
        let result = (data.swapchain.queue_present_khr)(queue, p_info);
        // Diagnóstico pós-present: se panicar, perde-se o diagnóstico, não o jogo nem os efeitos.
        let _ = guarded(|| {
            if let (Some(layer), Some(process), Some(depth)) = (plan.before_driver, plan.process_time, plan.depth_time) {
                crate::stats::frame_done(layer, process, depth);
            }
            if result != vk::Result::SUCCESS && data.odd_presents.fetch_add(1, Ordering::Relaxed) < ODD_PRESENT_LOG_MAX {
                log!("vkQueuePresentKHR #{} devolveu {}", plan.n, result.as_raw());
            }
        });
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// O desenho do present sem GPU: trabalho que panica vira present original, e o seguinte
    /// nem tenta o trabalho de novo (dispositivo morto só repassa).
    #[test]
    fn a_panic_in_the_present_work_falls_back_to_the_original_present() {
        let dead = std::sync::atomic::AtomicBool::new(false);
        let mut forwarded = Vec::new();
        for frame in 0..3 {
            if dead.load(Ordering::Relaxed) {
                forwarded.push((frame, "original"));
                continue;
            }
            match guarded(|| -> Option<u64> { panic!("defeito forçado no efeito") }) {
                Ok(_) => forwarded.push((frame, "com efeito")),
                Err(()) => {
                    dead.store(true, Ordering::Relaxed);
                    forwarded.push((frame, "original"));
                }
            }
        }
        assert_eq!(forwarded, [(0, "original"), (1, "original"), (2, "original")]);
    }
}
