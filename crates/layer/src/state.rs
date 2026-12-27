//! Dados por instance e por device, achados pela chave de dispatch dos handles.

use crate::effect::SwapchainFx;
use ash::vk;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64};
use std::sync::{Arc, LazyLock, Mutex};
use vk_layer::dispatch::Registry;
use vk_layer::guard::MutexRecover as _;

pub struct InstanceData {
    pub instance: ash::Instance,
    /// A versão do Vulkan que a aplicação pediu (0: não disse, vale a 1.0).
    pub api_version: u32,
    /// Funções de VK_KHR_surface (só válidas se a aplicação habilitou a extensão).
    pub surface: ash::khr::surface::InstanceFn,
    /// `vkGetInstanceProcAddr` do próximo elo da cadeia.
    pub next_gipa: vk::PFN_vkGetInstanceProcAddr,
}

pub struct DeviceData {
    pub instance: Arc<InstanceData>,
    pub physical_device: vk::PhysicalDevice,
    pub memory: vk::PhysicalDeviceMemoryProperties,
    pub device: ash::Device,
    /// Guarda do cache de pipelines dos efeitos: mantém o `VkPipelineCache` vivo pela vida do
    /// dispositivo (sem ela, ele seria destruído e recriado a cada troca de cadeia). Cai no
    /// `vkDestroyDevice`, depois dos efeitos; o `release` forçado continua como rede de segurança.
    pub pipeline_cache: std::sync::Mutex<Option<postfx::pipeline_cache::Guard>>,
    /// `vkGetDeviceProcAddr` do próximo elo da cadeia.
    pub next_gdpa: vk::PFN_vkGetDeviceProcAddr,
    /// Funções de VK_KHR_swapchain, carregadas pelo `next_gdpa` (nulas se a extensão não foi habilitada).
    pub swapchain: ash::khr::swapchain::DeviceFn,
    /// Callback do loader para inicializar os objetos despacháveis que a layer cria (command buffers).
    pub set_loader_data: vk_layer::abi::PfnSetDeviceLoaderData,
    pub presents: AtomicU64,
    /// Presents que não devolveram SUCCESS (inclui SUBOPTIMAL e OUT_OF_DATE).
    pub odd_presents: AtomicU64,
    /// Último valor visto da flag de efeitos, só para registrar as mudanças.
    pub last_effects: AtomicBool,
    /// Família de fila de cada `VkQueue` (chave: handle bruto), aprendida em `vkGetDeviceQueue*`.
    pub queues: Mutex<HashMap<u64, u32>>,
    /// Estado de efeito de cada swapchain (chave: handle bruto). Cada um tem o seu mutex: o do
    /// mapa só serve para achar e clonar o `Arc`, e nunca é segurado durante carga de bundle,
    /// espera de fence ou envio — um present lento não para os outros swapchains.
    ///
    /// Ordem de locks (única): mapa de swapchains -> mutex do swapchain -> locks da profundidade
    /// (`snapshot`, `chosen`, ...). Nunca o contrário: quem troca a foto de profundidade retira a
    /// antiga do slot, solta o `snapshot` e só depois avisa os efeitos (`on_depth_image_destroyed`).
    pub swapchains: Mutex<HashMap<u64, Arc<Mutex<SwapchainFx>>>>,
    /// Observação da profundidade do jogo (ligada só quando pedida).
    pub depth: crate::depth::Depth,
    /// Um pânico foi capturado num gancho deste dispositivo: o estado da layer pode estar
    /// inconsistente, então ela morre para este device — todo gancho só repassa a chamada
    /// original, sem efeito e sem tocar no estado (exceto destruir/limpar). O jogo segue.
    pub dead: AtomicBool,
}

// SAFETY: os handles do Vulkan são só inteiros/ponteiros opacos e as tabelas de funções são
// imutáveis depois de carregadas; a sincronização dos objetos é responsabilidade do Vulkan
// (externally synchronized) e do chamador, como em qualquer layer.
unsafe impl Send for InstanceData {}
unsafe impl Sync for InstanceData {}
unsafe impl Send for DeviceData {}
unsafe impl Sync for DeviceData {}

pub static INSTANCES: LazyLock<Registry<InstanceData>> = LazyLock::new(Registry::new);
pub static DEVICES: LazyLock<Registry<DeviceData>> = LazyLock::new(Registry::new);

/// Sobe a cada device criado ou destruído: invalida os caches de dispositivo das threads (ver `depth::hooks::data_of`).
pub static DEVICES_GENERATION: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

/// As funções do próximo elo vistas nas criações de instance/device, para repassar chamadas de
/// objetos que esta layer não registrou (criados antes de ela entrar, ou registro perdido):
/// sem repassar, um `vkDestroyInstance`/`vkDestroyDevice` válido simplesmente não destruía
/// nada, e um present devolvia `VK_ERROR_DEVICE_LOST` para um jogo saudável. Só vale enquanto
/// todos os ponteiros vistos para o mesmo comando forem o mesmo; com ponteiros diferentes
/// (duas cadeias no processo) repassar poderia chamar a layer errada, então vira ambíguo e
/// nada é repassado.
enum Remembered {
    One(usize),
    Ambiguous,
}

static NEXT_FUNCTIONS: Mutex<Option<HashMap<&'static str, Remembered>>> = Mutex::new(None);

/// Anota a função `name` do próximo elo (obtida do `vkGet*ProcAddr` dele num objeto registrado).
pub fn remember_next_function(name: &'static str, function: vk::PFN_vkVoidFunction) {
    let Some(function) = function else { return };
    let function = function as usize;
    let mut all = NEXT_FUNCTIONS.lock_recover();
    let all = all.get_or_insert_with(HashMap::new);
    match all.get(name) {
        None => {
            all.insert(name, Remembered::One(function));
        }
        Some(Remembered::One(previous)) if *previous == function => {}
        Some(_) => {
            all.insert(name, Remembered::Ambiguous);
        }
    }
}

/// A função `name` do próximo elo, se conhecida sem ambiguidade. Quem chama transmuta para o
/// tipo do comando e repassa os argumentos como vieram.
pub fn next_function(name: &str) -> Option<usize> {
    match NEXT_FUNCTIONS.lock_recover().as_ref()?.get(name) {
        Some(Remembered::One(function)) => Some(*function),
        _ => None,
    }
}

impl DeviceData {
    pub fn is_dead(&self) -> bool {
        self.dead.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Marca o dispositivo como morto para a layer (uma vez só no log) depois de um pânico
    /// capturado em `hook`.
    pub fn mark_dead(&self, hook: &str) {
        if !self.dead.swap(true, std::sync::atomic::Ordering::Relaxed) {
            crate::log::log!("pânico capturado em {hook}: a layer desliga neste dispositivo e só repassa as chamadas do jogo");
        }
    }
}
