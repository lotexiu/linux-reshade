//! Negociação com o loader e as tabelas de `vkGet*ProcAddr`: o que a layer intercepta e o que
//! repassa ao próximo elo.

use crate::state::{DEVICES, INSTANCES};
use crate::{device, instance, present, swapchain};
use ash::vk::{self, Handle};
use std::ffi::{CStr, CString, c_char};
use vk_layer::abi::*;
use vk_layer::dispatch::dispatch_key;
use vk_layer::guard::guarded;

/// Apaga o tipo de um ponteiro de função para devolvê-lo como `PFN_vkVoidFunction`.
pub fn erase<F: Copy>(f: F) -> vk::PFN_vkVoidFunction {
    assert_eq!(size_of::<F>(), size_of::<unsafe extern "system" fn()>());
    // SAFETY: `F` é um ponteiro de função (checado pelo tamanho e pelo uso nos chamadores).
    Some(unsafe { std::mem::transmute_copy::<F, unsafe extern "system" fn()>(&f) })
}

/// A função do próximo elo para repassar uma chamada de objeto não registrado (ver
/// `state::remember_next_function`), já no tipo do comando. `None` se o elo é desconhecido ou
/// ambíguo: aí não repassar é mais seguro que chamar a layer errada.
///
/// # Safety
/// `T` é o tipo de ponteiro de função do comando `name`.
pub unsafe fn forward<T: Copy>(name: &str) -> Option<T> {
    assert_eq!(size_of::<T>(), size_of::<usize>());
    let function = crate::state::next_function(name)?;
    Some(unsafe { std::mem::transmute_copy::<usize, T>(&function) })
}

fn name_of<'a>(p: *const c_char) -> &'a [u8] {
    if p.is_null() {
        return b"";
    }
    // SAFETY: o loader sempre passa um nome terminado em NUL.
    unsafe { CStr::from_ptr(p) }.to_bytes()
}

/// Comandos de dispositivo que a layer intercepta.
fn intercept_device(name: &[u8]) -> vk::PFN_vkVoidFunction {
    match name {
        b"vkGetDeviceProcAddr" => erase(get_device_proc_addr as vk::PFN_vkGetDeviceProcAddr),
        b"vkDestroyDevice" => erase(device::destroy_device as vk::PFN_vkDestroyDevice),
        b"vkGetDeviceQueue" => erase(device::get_device_queue as vk::PFN_vkGetDeviceQueue),
        b"vkGetDeviceQueue2" => erase(device::get_device_queue2 as vk::PFN_vkGetDeviceQueue2),
        b"vkCreateSwapchainKHR" => erase(swapchain::create_swapchain as vk::PFN_vkCreateSwapchainKHR),
        b"vkDestroySwapchainKHR" => erase(swapchain::destroy_swapchain as vk::PFN_vkDestroySwapchainKHR),
        b"vkQueuePresentKHR" => erase(present::queue_present as vk::PFN_vkQueuePresentKHR),
        _ => None,
    }
}

/// Comandos de instância que a layer intercepta.
fn intercept_instance(name: &[u8]) -> vk::PFN_vkVoidFunction {
    match name {
        b"vkGetInstanceProcAddr" => erase(get_instance_proc_addr as vk::PFN_vkGetInstanceProcAddr),
        b"vkCreateInstance" => erase(instance::create_instance as vk::PFN_vkCreateInstance),
        b"vkDestroyInstance" => erase(instance::destroy_instance as vk::PFN_vkDestroyInstance),
        b"vkCreateDevice" => erase(device::create_device as vk::PFN_vkCreateDevice),
        _ => None,
    }
}

/// Ponto de entrada que o loader procura (ver `functions` no manifesto).
///
/// # Safety
/// Chamada pelo loader com um `VkNegotiateLayerInterface` válido.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn vkNegotiateLoaderLayerInterfaceVersion(
    interface: *mut NegotiateLayerInterface,
) -> vk::Result {
    guarded(|| {
        crate::crash::install();
        crate::log::log!("negociação com o loader");
        if interface.is_null() {
            return vk::Result::ERROR_INITIALIZATION_FAILED;
        }
        let interface = unsafe { &mut *interface };
        if interface.s_type != NEGOTIATE_INTERFACE_STRUCT
            || interface.loader_layer_interface_version < LOADER_LAYER_INTERFACE_VERSION
        {
            return vk::Result::ERROR_INITIALIZATION_FAILED;
        }
        interface.loader_layer_interface_version = LOADER_LAYER_INTERFACE_VERSION;
        interface.pfn_get_instance_proc_addr = Some(get_instance_proc_addr);
        interface.pfn_get_device_proc_addr = Some(get_device_proc_addr);
        interface.pfn_get_physical_device_proc_addr = None;
        vk::Result::SUCCESS
    }).unwrap_or(vk::Result::ERROR_INITIALIZATION_FAILED)
}

/// Também exportada pelo nome, porque alguns loaders a procuram na biblioteca.
///
/// # Safety
/// Contrato de `vkGetInstanceProcAddr`.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn vkGetInstanceProcAddr(
    instance: vk::Instance,
    name: *const c_char,
) -> vk::PFN_vkVoidFunction {
    unsafe { get_instance_proc_addr(instance, name) }
}

/// # Safety
/// Contrato de `vkGetDeviceProcAddr`.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn vkGetDeviceProcAddr(
    device: vk::Device,
    name: *const c_char,
) -> vk::PFN_vkVoidFunction {
    unsafe { get_device_proc_addr(device, name) }
}

/// Comandos de dispositivo que existem sem extensão: interceptar mesmo sem conferir o próximo
/// elo é seguro. Os de extensão (swapchain, present, fila 1.1) só são interceptados se o
/// próximo elo os oferece — senão o gancho chamaria função nula da tabela.
fn intercept_device_always(name: &[u8]) -> bool {
    matches!(name, b"vkGetDeviceProcAddr" | b"vkDestroyDevice" | b"vkGetDeviceQueue")
}

/// O gancho para `name`, se a layer intercepta e o próximo elo oferece o comando (`next`).
fn hook_for(name: &[u8], next: vk::PFN_vkVoidFunction) -> vk::PFN_vkVoidFunction {
    if let Some(f) = intercept_device(name)
        && (intercept_device_always(name) || next.is_some())
    {
        return Some(f);
    }
    // Quem pede função de dispositivo pelo `vkGetInstanceProcAddr` (comum) também passa pelos
    // ganchos de profundidade — sem isto, criar/destruir por esse caminho escapava dos mapas.
    if next.is_some()
        && let Some(hook) = crate::depth::intercept_name(name)
    {
        return Some(hook);
    }
    None
}

/// A função do próximo elo anotada numa criação anterior (objeto não registrado), como
/// `PFN_vkVoidFunction`.
fn remembered(name: &[u8]) -> vk::PFN_vkVoidFunction {
    let name = std::str::from_utf8(name).ok()?;
    let function = crate::state::next_function(name)?;
    // SAFETY: o endereço guardado é um ponteiro de função do próximo elo.
    Some(unsafe { std::mem::transmute::<usize, unsafe extern "system" fn()>(function) })
}

pub unsafe extern "system" fn get_instance_proc_addr(
    instance: vk::Instance,
    name: *const c_char,
) -> vk::PFN_vkVoidFunction {
    // Classe proc-addr: pânico vira "não tenho" (nulo), nunca aborta o loader/jogo.
    guarded(|| unsafe { get_instance_proc_addr_inner(instance, name) }).unwrap_or(None)
}

unsafe fn get_instance_proc_addr_inner(
    instance: vk::Instance,
    name: *const c_char,
) -> vk::PFN_vkVoidFunction {
    let name = name_of(name);
    if let Some(f) = intercept_instance(name) {
        return Some(f);
    }
    if instance == vk::Instance::null() {
        // Comandos globais: os interceptados acima e os que o próximo elo ofereceu numa
        // criação anterior (ex.: `vkEnumerateInstanceVersion`).
        return remembered(name);
    }
    let Some(data) = INSTANCES.get(unsafe { dispatch_key(instance.as_raw()) }) else {
        // Instance não registrado: o gancho (que repassa ao próximo elo conhecido) ou a função
        // anotada do próximo elo, em vez de nulo para um comando que existe.
        return hook_for(name, remembered(name)).or_else(|| remembered(name));
    };
    // Reconstrói a string com NUL: aqui só temos os bytes.
    let cname = CString::new(name).ok()?;
    let next = unsafe { (data.next_gipa)(instance, cname.as_ptr()) };
    hook_for(name, next).or(next)
}

pub unsafe extern "system" fn get_device_proc_addr(
    device: vk::Device,
    name: *const c_char,
) -> vk::PFN_vkVoidFunction {
    guarded(|| unsafe { get_device_proc_addr_inner(device, name) }).unwrap_or(None)
}

unsafe fn get_device_proc_addr_inner(
    device: vk::Device,
    name: *const c_char,
) -> vk::PFN_vkVoidFunction {
    let name_bytes = name_of(name);
    if device == vk::Device::null() {
        return None;
    }
    let Some(data) = DEVICES.get(unsafe { dispatch_key(device.as_raw()) }) else {
        return hook_for(name_bytes, remembered(name_bytes)).or_else(|| remembered(name_bytes));
    };
    let next = unsafe { (data.next_gdpa)(device, name) };
    hook_for(name_bytes, next).or(next)
}
