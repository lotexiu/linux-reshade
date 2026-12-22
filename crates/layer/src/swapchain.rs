//! `vkCreateSwapchainKHR` / `vkDestroySwapchainKHR`.

use crate::effect::SwapchainFx;
use crate::log::log;
use crate::state::{DEVICES, DeviceData};
use ash::vk::{self, Handle};
use std::sync::{Arc, Mutex};
use vk_layer::dispatch::dispatch_key;
use vk_layer::guard::guarded;
use vk_layer::guard::MutexRecover as _;

/// Criação patcheada com volta ao pedido original: a layer acrescenta uso/flags para o efeito
/// funcionar, mas capacidade declarada não garante criação (formato, memória, combinação
/// inválida). Se a criação patcheada falhar, tenta o pedido do jogo como veio: o jogo abre sem
/// efeito neste recurso em vez de não abrir. Devolve `(resultado, caiu_para_o_original)`;
/// `create(true)` cria patcheado, `create(false)` cria o original. Sem patch, uma tentativa só.
pub(crate) fn create_with_fallback(patched: bool, mut create: impl FnMut(bool) -> vk::Result) -> (vk::Result, bool) {
    let result = create(patched);
    if patched && result != vk::Result::SUCCESS {
        return (create(false), true);
    }
    (result, false)
}

/// Uso extra que o efeito precisa: escrever no swapchain (anexo de cor), copiá-lo e receber cópias (alvo sRGB, escrita sRGB).
const EFFECT_USAGE: vk::ImageUsageFlags = vk::ImageUsageFlags::from_raw(
    vk::ImageUsageFlags::COLOR_ATTACHMENT.as_raw() | vk::ImageUsageFlags::TRANSFER_SRC.as_raw() | vk::ImageUsageFlags::TRANSFER_DST.as_raw(),
);

/// A superfície aceita o uso extra?
unsafe fn surface_supports_effect(data: &DeviceData, surface: vk::SurfaceKHR) -> bool {
    let mut caps = vk::SurfaceCapabilitiesKHR::default();
    let result = unsafe {
        (data.instance.surface.get_physical_device_surface_capabilities_khr)(data.physical_device, surface, &mut caps)
    };
    result == vk::Result::SUCCESS && caps.supported_usage_flags.contains(EFFECT_USAGE)
}

unsafe fn swapchain_images(data: &DeviceData, device: vk::Device, swapchain: vk::SwapchainKHR) -> Vec<vk::Image> {
    let get = data.swapchain.get_swapchain_images_khr;
    let mut count = 0;
    unsafe {
        if get(device, swapchain, &mut count, std::ptr::null_mut()) != vk::Result::SUCCESS {
            return Vec::new();
        }
        let mut images = vec![vk::Image::null(); count as usize];
        if get(device, swapchain, &mut count, images.as_mut_ptr()) != vk::Result::SUCCESS {
            return Vec::new();
        }
        images.truncate(count as usize);
        images
    }
}

pub unsafe extern "system" fn create_swapchain(
    device: vk::Device,
    p_create_info: *const vk::SwapchainCreateInfoKHR<'_>,
    p_allocator: *const vk::AllocationCallbacks<'_>,
    p_swapchain: *mut vk::SwapchainKHR,
) -> vk::Result {
    unsafe {
        let Some(data) = DEVICES.get(dispatch_key(device.as_raw())) else {
            // Dispositivo não registrado: cria como o jogo pediu, sem efeito.
            if let Some(next) = crate::proc_addr::forward::<vk::PFN_vkCreateSwapchainKHR>("vkCreateSwapchainKHR") {
                return next(device, p_create_info, p_allocator, p_swapchain);
            }
            return vk::Result::ERROR_DEVICE_LOST;
        };
        // Resize: aposentar o antigo no driver com a criação da cadeia dele ainda gravando
        // command buffers sobre as imagens dele é o segfault da RTX 3060. Encerra a criação
        // pendente do antigo antes de qualquer coisa ir ao driver (ver `settle_old_swapchain`).
        let old_swapchain = (*p_create_info).old_swapchain.as_raw();
        if old_swapchain != 0 && !data.is_dead() && guarded(|| crate::effect::settle_old_swapchain(&data, old_swapchain)).is_err() {
            data.mark_dead("vkCreateSwapchainKHR (resize)");
        }
        // Classe create (swapchain/objetos do jogo): pânico preparando vira o pedido original
        // sem o uso extra (sem efeito); pânico anotando depois da criação mantém o sucesso
        // (swapchain sem registro só não recebe efeito). Nunca erro por defeito nosso aqui:
        // o jogo criaria o swapchain normalmente sem a layer.
        let prepared = if data.is_dead() {
            None
        } else {
            match guarded(|| {
                // Cópia do pedido do jogo, com o uso extra se a superfície aceitar; senão, sem efeito neste swapchain.
                let mut info = *p_create_info;
                // A layer só está no processo porque o usuário a ligou para este jogo (LINUX_RESHADE=1); o efeito pode
                // ser escolhido a qualquer momento, e o uso extra só pode ser pedido na criação do swapchain.
                let supported = info.image_array_layers == 1 && surface_supports_effect(&data, info.surface);
                if supported {
                    info.image_usage |= EFFECT_USAGE;
                }
                // `pre_transform` entra no diagnóstico de depth: rotação da superfície é um dos
                // sinais de upside-down (fraco em desktop, onde quase sempre é IDENTITY).
                data.depth.pre_transform.store(info.pre_transform.as_raw(), std::sync::atomic::Ordering::Relaxed);
                log!("vkCreateSwapchainKHR pedido: {}x{} uso={:#x} flags={:#x} imagens>={} modo={} formato={} pre_transform={:#x} antigo={:#x}{} estruturas encadeadas {:?}", info.image_extent.width, info.image_extent.height, info.image_usage.as_raw(), info.flags.as_raw(), info.min_image_count, info.present_mode.as_raw(), info.image_format.as_raw(), info.pre_transform.as_raw(), info.old_swapchain.as_raw(), if info.old_swapchain.as_raw() != 0 { " (resize: a cadeia é reconstruída no swapchain novo)" } else { "" }, crate::log::chain_types(info.p_next));
                (info, supported)
            }) {
                Ok(prepared) => Some(prepared),
                Err(()) => {
                    data.mark_dead("vkCreateSwapchainKHR");
                    None
                }
            }
        };
        let (info, supported) = match &prepared {
            Some((info, supported)) => (*info, *supported),
            None => (*p_create_info, false),
        };
        // Capacidade declarada não garante criação: se a patcheada falhar, volta ao pedido
        // original e o swapchain fica sem efeito (motivo no log e no status).
        let patched_usage = info.image_usage;
        let mut patched_result = vk::Result::SUCCESS;
        let (result, fell_back) = create_with_fallback(supported && patched_usage != (*p_create_info).image_usage, |patched| {
            let attempt = if patched { &info } else { &*p_create_info };
            let result = (data.swapchain.create_swapchain_khr)(device, attempt, p_allocator, p_swapchain);
            if patched {
                patched_result = result;
            }
            result
        });
        if result != vk::Result::SUCCESS || prepared.is_none() {
            return result;
        }
        if fell_back {
            log!("vkCreateSwapchainKHR com uso extra falhou ({}); criado com o pedido original, sem efeito neste swapchain", patched_result.as_raw());
        }
        let swapchain = *p_swapchain;
        if guarded(|| {
            let images = swapchain_images(&data, device, swapchain);
            let unusable = if fell_back {
                Some(format!("creating the swapchain with the extra usage the effect needs failed ({}); it was created as the game asked, without effect", patched_result.as_raw()))
            } else if !supported {
                Some("the swapchain does not accept the extra usage the effect needs (COLOR_ATTACHMENT | TRANSFER_SRC | TRANSFER_DST)".to_string())
            } else if images.is_empty() {
                Some("could not get the swapchain images".to_string())
            } else {
                None
            };
            log!(
                "vkCreateSwapchainKHR ok: {}x{} format={} images={} present_mode={} efeito={}",
                info.image_extent.width,
                info.image_extent.height,
                info.image_format.as_raw(),
                images.len(),
                info.present_mode.as_raw(),
                if unusable.is_none() { "possível" } else { "indisponível" },
            );
            let fx = SwapchainFx::new(swapchain.as_raw(), images, info.image_format, info.image_extent, unusable);
            data.swapchains.lock_recover().insert(swapchain.as_raw(), Arc::new(Mutex::new(fx)));
        }).is_err() {
            data.mark_dead("vkCreateSwapchainKHR (anotando)");
        }
        vk::Result::SUCCESS
    }
}

pub unsafe extern "system" fn destroy_swapchain(
    device: vk::Device,
    swapchain: vk::SwapchainKHR,
    p_allocator: *const vk::AllocationCallbacks<'_>,
) {
    unsafe {
        if swapchain == vk::SwapchainKHR::null() {
            return;
        }
        let Some(data) = DEVICES.get(dispatch_key(device.as_raw())) else {
            if let Some(next) = crate::proc_addr::forward::<vk::PFN_vkDestroySwapchainKHR>("vkDestroySwapchainKHR") {
                next(device, swapchain, p_allocator);
            }
            return;
        };
        // Classe destroy: limpeza guardada. O repasse acontece quando a limpeza termina limpa;
        // com limpeza pendente ou cadeia aposentada referenciando as imagens, destruir seria
        // uso após destruição — o swapchain vaza (contado). Pânico na limpeza cai no mesmo
        // vazamento, com o dispositivo marcado morto.
        let clean = guarded(|| {
            // Uma criação descartada em segundo plano guarda views das imagens do swapchain: espera ela acabar.
            let mut clean = crate::effect::wait_cleanups(device.as_raw(), std::time::Duration::from_secs(10));
            let removed = data.swapchains.lock_recover().remove(&swapchain.as_raw());
            if let Some(fx) = removed {
                let mut fx = fx.lock_recover();
                // As imagens morrem com o swapchain: a resposta cacheada de "é imagem de swapchain?"
                // não pode valer para um handle reusado depois.
                for image in fx.image_handles() {
                    data.depth.screen.forget_image(image);
                }
                // Um present anterior pode ainda estar executando o efeito: `destroy` espera as fences da cadeia.
                clean = fx.destroy(&data.device) == crate::effect::DestroyOutcome::Done && clean;
                drop(fx);
                // O próprio `destroy` pode ter entregue uma criação lenta à limpeza em segundo plano,
                // e uma cadeia aposentada por fence ainda tem views das imagens deste swapchain.
                clean = clean && crate::effect::wait_cleanups(device.as_raw(), std::time::Duration::from_secs(10));
                clean = clean && crate::effect::retired_chains_touching(device.as_raw(), Some(swapchain.as_raw()), None) == 0;
            }
            clean
        });
        match clean {
            Ok(true) => (data.swapchain.destroy_swapchain_khr)(device, swapchain, p_allocator),
            Ok(false) => {
                crate::effect::note_leak(&format!("swapchain {:#x} com limpeza pendente ou cadeia aposentada", swapchain.as_raw()));
            }
            Err(()) => {
                data.mark_dead("vkDestroySwapchainKHR");
                crate::effect::note_leak(&format!("swapchain {:#x}: pânico capturado na limpeza do vkDestroySwapchainKHR", swapchain.as_raw()));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn patched_creation_failure_retries_the_original_request() {
        // Falha injetada na criação patcheada: o pedido original é tentado e vale.
        let mut attempts = Vec::new();
        let (result, fell_back) = create_with_fallback(true, |patched| {
            attempts.push(patched);
            if patched { vk::Result::ERROR_OUT_OF_DEVICE_MEMORY } else { vk::Result::SUCCESS }
        });
        assert_eq!(result, vk::Result::SUCCESS);
        assert!(fell_back);
        assert_eq!(attempts, [true, false]);

        // Sem patch, uma tentativa só; com patch que funciona, idem.
        let mut attempts = Vec::new();
        let (result, fell_back) = create_with_fallback(false, |patched| {
            attempts.push(patched);
            vk::Result::ERROR_OUT_OF_DEVICE_MEMORY
        });
        assert_eq!(result, vk::Result::ERROR_OUT_OF_DEVICE_MEMORY);
        assert!(!fell_back);
        assert_eq!(attempts, [false]);

        let (result, fell_back) = create_with_fallback(true, |_| vk::Result::SUCCESS);
        assert_eq!((result, fell_back), (vk::Result::SUCCESS, false));

        // Se o original também falha, o erro devolvido é o do pedido do jogo.
        let (result, fell_back) = create_with_fallback(true, |patched| if patched { vk::Result::ERROR_OUT_OF_HOST_MEMORY } else { vk::Result::ERROR_OUT_OF_DEVICE_MEMORY });
        assert_eq!((result, fell_back), (vk::Result::ERROR_OUT_OF_DEVICE_MEMORY, true));
    }
}
