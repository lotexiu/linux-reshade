//! `vkCreateDevice` / `vkDestroyDevice`.

use crate::log::log;
use crate::state::{DEVICES, DeviceData, INSTANCES};
use std::collections::HashMap;
use std::sync::Mutex;
use ash::vk::{self, Handle};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use vk_layer::chain;
use vk_layer::dispatch::dispatch_key;
use vk_layer::guard::{MutexRecover as _, guarded};

/// Comandos de dispositivo que a layer intercepta e pode precisar repassar para um objeto que
/// não registrou (ver `state::remember_next_function`).
const FORWARDED_DEVICE_FUNCTIONS: &[&str] = &[
    "vkDestroyDevice",
    "vkGetDeviceQueue",
    "vkGetDeviceQueue2",
    "vkCreateSwapchainKHR",
    "vkDestroySwapchainKHR",
    "vkQueuePresentKHR",
    "vkQueueSubmit",
    "vkQueueSubmit2",
    "vkCreateImage",
    "vkDestroyImage",
    "vkCreateImageView",
    "vkDestroyImageView",
    "vkCreateFramebuffer",
    "vkDestroyFramebuffer",
    "vkCreateRenderPass",
    "vkCreateRenderPass2",
    "vkDestroyRenderPass",
    "vkCreateGraphicsPipelines",
    "vkDestroyPipeline",
    "vkCreateCommandPool",
    "vkDestroyCommandPool",
    "vkResetCommandPool",
    "vkAllocateCommandBuffers",
    "vkFreeCommandBuffers",
    "vkResetCommandBuffer",
    "vkCmdPipelineBarrier",
    "vkCmdPipelineBarrier2",
    "vkCmdSetDepthCompareOp",
    "vkCmdSetFrontFace",
    "vkCmdSetCullMode",
    "vkCmdExecuteCommands",
    "vkCmdClearAttachments",
    "vkCmdClearDepthStencilImage",
    "vkCmdBeginQuery",
    "vkCmdEndQuery",
    "vkCmdBeginQueryIndexedEXT",
    "vkCmdEndQueryIndexedEXT",
    "vkCmdBeginConditionalRenderingEXT",
    "vkCmdEndConditionalRenderingEXT",
    "vkCmdBeginTransformFeedbackEXT",
    "vkCmdEndTransformFeedbackEXT",
    "vkCmdBlitImage",
    "vkCmdCopyImage",
    "vkCmdResolveImage",
    "vkCmdClearColorImage",
    "vkCmdDraw",
    "vkCmdDrawIndexed",
    "vkCmdDrawIndirect",
    "vkCmdDrawIndexedIndirect",
    "vkCmdDrawIndirectCount",
    "vkCmdDrawIndexedIndirectCount",
    "vkCmdBindPipeline",
    "vkBeginCommandBuffer",
    "vkCmdBeginRenderPass",
    "vkCmdBeginRenderPass2",
    "vkCmdEndRenderPass",
    "vkCmdEndRenderPass2",
    "vkCmdBeginRendering",
    "vkCmdEndRendering",
];

/// Os nomes das extensões que o jogo ligou no dispositivo.
unsafe fn enabled_extensions(info: &vk::DeviceCreateInfo<'_>) -> Vec<String> {
    (0..info.enabled_extension_count as usize).map(|i| unsafe { std::ffi::CStr::from_ptr(*info.pp_enabled_extension_names.add(i)) }.to_string_lossy().into_owned()).collect()
}

/// Um passe de renderização deste dispositivo pode resolver a profundidade? Pode no Vulkan 1.2 (se o jogo pediu essa versão e a GPU a tem) ou
/// com `VK_KHR_depth_stencil_resolve`.
fn has_depth_resolve(extensions: &[String], app_version: u32, device_version: u32) -> bool {
    app_version.min(device_version) >= vk::API_VERSION_1_2 || extensions.iter().any(|name| name == "VK_KHR_depth_stencil_resolve")
}

pub unsafe extern "system" fn create_device(
    physical_device: vk::PhysicalDevice,
    p_create_info: *const vk::DeviceCreateInfo<'_>,
    p_allocator: *const vk::AllocationCallbacks<'_>,
    p_device: *mut vk::Device,
) -> vk::Result {
    unsafe {
        // Classe create (instance/device): ver `instance::create_instance`.
        // O PhysicalDevice compartilha a chave de dispatch do Instance.
        let Some(instance) = INSTANCES.get(dispatch_key(physical_device.as_raw())) else {
            // Instance que esta layer não registrou: repassa a criação ao próximo elo, sem
            // efeito neste dispositivo, em vez de fazer o jogo falhar ao abrir.
            if let Some(next) = crate::proc_addr::forward::<vk::PFN_vkCreateDevice>("vkCreateDevice") {
                log!("vkCreateDevice de instance não registrado: repassando ao próximo elo, sem efeito");
                return next(physical_device, p_create_info, p_allocator, p_device);
            }
            return vk::Result::ERROR_INITIALIZATION_FAILED;
        };
        let prepared = guarded(|| {
            let link = chain::device_link(p_create_info)?;
            // Precisa ser lido antes da criação: a struct só é válida durante esta chamada.
            let set_loader_data = chain::device_loader_data(p_create_info)?;
            let layer_info = (*link).u.p_layer_info;
            let next_gdpa = (*layer_info).pfn_next_get_device_proc_addr;
            (*link).u.p_layer_info = (*layer_info).p_next;

            // Os efeitos pedem alguns recursos opcionais (gather com offset, imagens de armazenamento de formatos estendidos e
            // sem formato); a layer os liga se a GPU os tem e o jogo não ligou.
            let supported = instance.instance.get_physical_device_features(physical_device);
            let mut patched = *p_create_info;
            let mut features = vk::PhysicalDeviceFeatures::default();
            let mut local_features = false;
            // A cadeia copiada vive até a chamada ao próximo elo terminar.
            let mut chain_copy = None;
            if features2_in_chain(p_create_info).is_some() {
                // O jogo usa `VkPhysicalDeviceFeatures2`: copia a cadeia inteira e liga as features
                // extras na cópia. Escrever na struct dele seria escrever através de ponteiro
                // `const` (pode ser memória somente-leitura) e a alteração persistiria numa nova
                // tentativa depois de uma falha.
                match chain::copy_chain((*p_create_info).p_next) {
                    Ok(mut copy) => {
                        if let Some(f2) = copy.find_mut(vk::StructureType::PHYSICAL_DEVICE_FEATURES_2) {
                            enable_extra_features(&mut (*f2.cast::<vk::PhysicalDeviceFeatures2<'_>>()).features, &supported);
                        }
                        patched.p_next = copy.head();
                        chain_copy = Some(copy);
                    }
                    Err(s_type) => {
                        // Struct de tamanho desconhecido na cadeia: não dá para copiar sem perder
                        // structs do jogo. Degrada sem as features extras (algum efeito pode ser
                        // recusado com motivo) em vez de escrever na memória dele.
                        log!("vkCreateDevice: cadeia com struct desconhecida (sType {}); features extras dos efeitos não ligadas neste dispositivo", s_type.as_raw());
                    }
                }
            } else {
                if !(*p_create_info).p_enabled_features.is_null() {
                    features = *(*p_create_info).p_enabled_features;
                }
                enable_extra_features(&mut features, &supported);
                local_features = true;
            }
            Some((link, layer_info, next_gdpa, set_loader_data, patched, features, local_features, chain_copy))
        });
        let (link, layer_info, next_gdpa, set_loader_data, mut patched, features, local_features, chain_copy) = match prepared {
            Ok(Some(prepared)) => prepared,
            Ok(None) => return vk::Result::ERROR_INITIALIZATION_FAILED,
            Err(()) => {
                log!("pânico capturado em vkCreateDevice (antes do repasse)");
                return vk::Result::ERROR_INITIALIZATION_FAILED;
            }
        };
        if local_features {
            patched.p_enabled_features = &features;
        }

        // `vkCreateDevice` do próximo elo, carregado junto com o Instance.
        let result = (instance.instance.fp_v1_0().create_device)(physical_device, &patched, p_allocator, p_device);
        drop(chain_copy);
        if result != vk::Result::SUCCESS {
            // Restaura o elo para uma nova tentativa com o mesmo create-info não pular esta layer.
            (*link).u.p_layer_info = layer_info;
            return result;
        }
        // Anota as funções do próximo elo para repassar chamadas de objetos não registrados.
        for name in FORWARDED_DEVICE_FUNCTIONS {
            crate::state::remember_next_function(name, next_gdpa(*p_device, std::ffi::CString::new(*name).unwrap().as_ptr()));
        }

        let handle = *p_device;
        let registered = guarded(|| {
        // Os pipelines dos efeitos ficam num cache em arquivo (a segunda cadeia igual monta muito mais rápido).
        // Em disco (não em /dev/shm, que some a cada reinicialização): o cache de pipelines dos efeitos sobrevive e o primeiro minuto do jogo
        // não compila tudo de novo. A gravação é atômica (arquivo temporário e `rename`), então vários jogos abertos não o corrompem.
        let cache_dir = paths::cache_home().map(|d| d.join("linux-reshade"));
        postfx::pipeline_cache::set_path(cache_dir.map_or_else(|| ipc::state_dir().join("pipeline-cache.bin"), |d| d.join("pipeline-cache.bin")));
        let device = ash::Device::load_with(
            |name| std::mem::transmute(next_gdpa(handle, name.as_ptr())),
            handle,
        );
        // SAFETY: dispositivo recém-criado e vivo até o `vkDestroyDevice`, onde a guarda cai.
        let pipeline_cache = postfx::pipeline_cache::acquire(&device);
        let swapchain = ash::khr::swapchain::DeviceFn::load(|name| std::mem::transmute(next_gdpa(handle, name.as_ptr())));
        let memory = instance.instance.get_physical_device_memory_properties(physical_device);
        // GPU/driver sem custo extra: uma consulta na criação do dispositivo, para o cabeçalho
        // de sessão poder ser lido junto do hardware que rodou o jogo.
        let props = instance.instance.get_physical_device_properties(physical_device);
        let gpu_name: Vec<u8> = props.device_name.iter().take_while(|&&c| c != 0).map(|&c| c as u8).collect();
        let gpu = format!("GPU: {} (vendor {:#06x}, device {:#06x}, tipo {}); driver {:#010x}; Vulkan {}.{}.{}", String::from_utf8_lossy(&gpu_name), props.vendor_id, props.device_id, props.device_type.as_raw(), props.driver_version, vk::api_version_major(props.api_version), vk::api_version_minor(props.api_version), vk::api_version_patch(props.api_version));
        let extensions = enabled_extensions(&*p_create_info);
        let depth = crate::depth::Depth::new(next_gdpa, handle, has_depth_resolve(&extensions, instance.api_version, props.api_version));
        DEVICES.insert(
            dispatch_key(handle.as_raw()),
            DeviceData {
                instance,
                physical_device,
                memory,
                device,
                pipeline_cache: Mutex::new(Some(pipeline_cache)),
                next_gdpa,
                swapchain,
                set_loader_data,
                presents: AtomicU64::new(0),
                odd_presents: AtomicU64::new(0),
                last_effects: AtomicBool::new(false),
                queues: Mutex::new(HashMap::new()),
                swapchains: Mutex::new(HashMap::new()),
                depth,
                dead: AtomicBool::new(false),
            },
        );
        crate::state::DEVICES_GENERATION.fetch_add(1, Ordering::AcqRel);
        {
            let info = &*p_create_info;
            let queues: Vec<String> = (0..info.queue_create_info_count as usize).map(|i| { let q = &*info.p_queue_create_infos.add(i); format!("família {} x{}", q.queue_family_index, q.queue_count) }).collect();
            log!("vkCreateDevice ok: filas [{}]; extensões [{}]; estruturas encadeadas {:?}", queues.join(", "), extensions.join(" "), crate::log::chain_types(info.p_next));
            log!("{gpu}");
        }
        });
        if registered.is_err() {
            log!("pânico capturado em vkCreateDevice (registrando): destruindo o device criado");
            DEVICES.remove(dispatch_key(handle.as_raw()));
            crate::state::DEVICES_GENERATION.fetch_add(1, Ordering::AcqRel);
            if let Some(destroy) = std::mem::transmute::<vk::PFN_vkVoidFunction, Option<vk::PFN_vkDestroyDevice>>(
                next_gdpa(handle, c"vkDestroyDevice".as_ptr()),
            ) {
                destroy(handle, p_allocator);
            }
            return vk::Result::ERROR_INITIALIZATION_FAILED;
        }
        vk::Result::SUCCESS
    }
}

pub unsafe extern "system" fn destroy_device(device: vk::Device, p_allocator: *const vk::AllocationCallbacks<'_>) {
    unsafe {
        if device == vk::Device::null() {
            return;
        }
        if let Some(data) = DEVICES.remove(dispatch_key(device.as_raw())) {
            crate::state::DEVICES_GENERATION.fetch_add(1, Ordering::AcqRel);
            // Classe destroy: a limpeza é guardada. O repasse acontece quando a limpeza termina
            // limpa; onde ela decide vazar de propósito (limpeza pendente, device não ocioso,
            // cadeia aposentada), destruir o dispositivo seria uso após destruição — vaza ele
            // inteiro, contado. Pânico na limpeza cai no mesmo vazamento: o estado ficou
            // desconhecido e não dá para afirmar que nada mais usa o dispositivo.
            let forward = guarded(|| {
                log!("vkDestroyDevice (presents={})", data.presents.load(Ordering::Relaxed));
                // Os efeitos dos swapchains que o jogo não destruiu ainda usam o dispositivo. Com
                // limpeza pendente depois do prazo, o dispositivo vaza inteiro: destruí-lo deixaria a
                // thread de limpeza destruindo recursos de um device que não existe mais.
                if !crate::effect::wait_cleanups(device.as_raw(), std::time::Duration::from_secs(10)) {
                    crate::effect::note_leak(&format!("dispositivo {:#x} com limpeza em segundo plano pendente", device.as_raw()));
                    for (handle, _) in data.swapchains.lock_recover().drain() {
                        crate::status::remove(handle);
                    }
                    return false;
                }
                // Sem o dispositivo ocioso confirmado, nada é destruído: com device perdido as
                // destruições são inúteis no mínimo, e com trabalho pendente seriam uso em execução.
                let idle = data.device.device_wait_idle();
                let drained: Vec<_> = data.swapchains.lock_recover().drain().collect();
                if let Err(e) = idle {
                    crate::effect::note_leak(&format!("dispositivo {:#x}: device_wait_idle falhou (erro {})", device.as_raw(), e.as_raw()));
                    for (handle, _) in drained {
                        crate::status::remove(handle);
                    }
                    crate::effect::leak_retired_chains(device.as_raw());
                    return false;
                }
                for (_, fx) in drained {
                    fx.lock_recover().destroy(&data.device);
                }
                // O destroy de um swapchain pode ter entregue criação lenta à limpeza; e cadeias
                // aposentadas por fence agora sinalizam (dispositivo ocioso): destrói todas.
                let clean = crate::effect::wait_cleanups(device.as_raw(), std::time::Duration::from_secs(10));
                let remaining = crate::effect::reap_retired_chains(&data.device, true);
                if !clean || remaining > 0 {
                    crate::effect::note_leak(&format!("dispositivo {:#x} com limpeza pendente ou {remaining} cadeia(s) aposentada(s)", device.as_raw()));
                    crate::effect::leak_retired_chains(device.as_raw());
                    return false;
                }
                crate::effect::reap_semaphores(&data.device, true);
                crate::depth::destroy(&data);
                // Solta a guarda do dispositivo (grava e destrói o cache se era a última) e força o
                // resto: nenhum `VkPipelineCache` pode sobrar para o `vkDestroyDevice` abaixo.
                drop(data.pipeline_cache.lock_recover().take());
                postfx::pipeline_cache::release(&data.device);
                true
            });
            match forward {
                Ok(true) => {}
                Ok(false) => {
                    std::mem::forget(data);
                    return;
                }
                Err(()) => {
                    crate::effect::note_leak(&format!("dispositivo {:#x}: pânico capturado na limpeza do vkDestroyDevice", device.as_raw()));
                    std::mem::forget(data);
                    return;
                }
            }
            (data.device.fp_v1_0().destroy_device)(device, p_allocator);
        } else if let Some(next) = crate::proc_addr::forward::<vk::PFN_vkDestroyDevice>("vkDestroyDevice") {
            log!("vkDestroyDevice de dispositivo não registrado: repassando ao próximo elo");
            next(device, p_allocator);
        }
    }
}

/// Aprende a família de cada fila para saber onde gravar os command buffers do efeito.
pub unsafe extern "system" fn get_device_queue(
    device: vk::Device,
    queue_family_index: u32,
    queue_index: u32,
    p_queue: *mut vk::Queue,
) {
    unsafe {
        let Some(data) = DEVICES.get(dispatch_key(device.as_raw())) else {
            if let Some(next) = crate::proc_addr::forward::<vk::PFN_vkGetDeviceQueue>("vkGetDeviceQueue") {
                next(device, queue_family_index, queue_index, p_queue);
            }
            return;
        };
        (data.device.fp_v1_0().get_device_queue)(device, queue_family_index, queue_index, p_queue);
        if guarded(|| data.queues.lock_recover().insert((*p_queue).as_raw(), queue_family_index)).is_err() {
            data.mark_dead("vkGetDeviceQueue");
        }
    }
}

pub unsafe extern "system" fn get_device_queue2(
    device: vk::Device,
    p_queue_info: *const vk::DeviceQueueInfo2<'_>,
    p_queue: *mut vk::Queue,
) {
    unsafe {
        let Some(data) = DEVICES.get(dispatch_key(device.as_raw())) else {
            if let Some(next) = crate::proc_addr::forward::<vk::PFN_vkGetDeviceQueue2>("vkGetDeviceQueue2") {
                next(device, p_queue_info, p_queue);
            }
            return;
        };
        (data.device.fp_v1_1().get_device_queue2)(device, p_queue_info, p_queue);
        if *p_queue != vk::Queue::null()
            && guarded(|| data.queues.lock_recover().insert((*p_queue).as_raw(), (*p_queue_info).queue_family_index)).is_err()
        {
            data.mark_dead("vkGetDeviceQueue2");
        }
    }
}

/// A `VkPhysicalDeviceFeatures2` da cadeia `pNext` do jogo, se houver.
unsafe fn features2_in_chain(info: *const vk::DeviceCreateInfo<'_>) -> Option<*mut vk::PhysicalDeviceFeatures2<'static>> {
    unsafe {
        let mut next = (*info).p_next as *const vk::BaseInStructure<'_>;
        while !next.is_null() {
            if (*next).s_type == vk::StructureType::PHYSICAL_DEVICE_FEATURES_2 {
                return Some(next as *mut vk::PhysicalDeviceFeatures2<'static>);
            }
            next = (*next).p_next;
        }
        None
    }
}

/// Liga o que os efeitos usam e o jogo não pediu, só se a GPU suporta.
fn enable_extra_features(wanted: &mut vk::PhysicalDeviceFeatures, supported: &vk::PhysicalDeviceFeatures) {
    let on = |have: &mut vk::Bool32, can: vk::Bool32| {
        if can == vk::TRUE {
            *have = vk::TRUE;
        }
    };
    on(&mut wanted.shader_image_gather_extended, supported.shader_image_gather_extended);
    on(&mut wanted.shader_storage_image_extended_formats, supported.shader_storage_image_extended_formats);
    on(&mut wanted.shader_storage_image_read_without_format, supported.shader_storage_image_read_without_format);
    on(&mut wanted.shader_storage_image_write_without_format, supported.shader_storage_image_write_without_format);
}
