//! Aplicativo de teste da layer: renderização dinâmica com limpezas de profundidade DENTRO do passe (`vkCmdClearAttachments`),
//! como o DXVK faz, num swapchain "headless". Serve para rodar com a validation layer e a layer ligada
//! (`scripts/dev.sh smoke-dynamic`): confere que partir o passe numa limpeza (fechar, copiar a profundidade, reabrir)
//! não gera erros de validação nem corrompe os anexos.
//!
//! Variantes (variáveis de ambiente): `DYN_QUERY` (consulta aberta: não partir; `bursts`: só em 6 de cada 20 quadros), `DYN_STENCIL_CLEAR`
//! (as limpezas no meio do passe só apagam o estêncil, como as do Rocket League), `DYN_DONTCARE` (profundidade
//! `DONT_CARE`), `DYN_MSAA=N`, `DYN_COLOR_DONTCARE` (cor `DONT_CARE` + readback do pixel que só a primeira metade
//! desenha), `DYN_ATTACH_PNEXT` (estrutura encadeada que a layer não conhece no anexo de cor: não partir), `DYN_FEEDBACK_LOOP`
//! (`VkAttachmentFeedbackLoopInfoEXT` em todos os anexos, como o DXVK 3: partir e repeti-la), `DYN_LOCAL_READ` (a flag de passe
//! `LOCAL_READ_CONCURRENT_ACCESS_CONTROL`, como o DXVK 3.1: partir e repeti-la), `DYN_STENCIL_DONTCARE` (anexo de estêncil separado
//! `DONT_CARE`), `DYN_COLOR_TRANSIENT` (cor transitória `DONT_CARE`: não dá para preservar, não partir), `DYN_DEPTH_FORMAT=d24|d16`
//! (formato da profundidade; com `DYN_MSAA`, a foto resolvida da layer e o formato publicado têm de concordar),
//! `DYN_RECREATE=N` (um passe só, sem limpezas no meio, e a profundidade destruída e recriada a cada N quadros, depois de um quadro sem cena),
//! `DYN_KEEP_STATE` (depois da cena, outro passe apaga a cor e desenha sem ligar nada de novo, como o DXVK: o que a layer grava entre os
//! dois não pode trocar o pipeline, o viewport nem os descritores do aplicativo; readback do pixel final) e `DYN_WINDING=cw|ccw` (a cena só
//! na metade de cima, com os triângulos à vista no sentido horário ou, como a Unity numa textura, no anti-horário; no fim lê de volta o que o
//! efeito deixou em cima e embaixo da imagem apresentada) e `DYN_SECOND_SCENE=full|corner|flat` (depois da cena, outro passe apaga a
//! profundidade e desenha por cima, na mesma cor: na tela toda, num canto, ou na tela toda com uma profundidade só) e `DYN_LONE_CLEAR` (em 6
//! de cada 20 quadros não há limpeza no meio do passe, só a do começo do quadro, como numa troca de câmera do Rocket League).
//!
//! `DYN_SESSIONS=N` roda tudo N vezes no mesmo processo, criando e destruindo a instância Vulkan a cada vez, como o Roblox ao entrar numa
//! experiência. Com `DYN_PLAN_TEMPLATE` o app faz também o papel do app de controle: publica em cada sessão um plano com uma etapa a mais
//! que o da anterior, no canal da layer daquela sessão.

use ash::{ext, khr, vk};
use std::ffi::CStr;

const COLOR: vk::Format = vk::Format::B8G8R8A8_UNORM;
/// `DYN_DEPTH_FORMAT=d24|d16`: profundidade D24_UNORM_S8/D16_UNORM em vez de D32_SFLOAT_S8.
fn depth_format() -> vk::Format {
    match std::env::var("DYN_DEPTH_FORMAT").ok().as_deref() {
        Some("d24") => vk::Format::D24_UNORM_S8_UINT,
        Some("d16") => vk::Format::D16_UNORM,
        _ => vk::Format::D32_SFLOAT_S8_UINT,
    }
}
const SIZE: vk::Extent2D = vk::Extent2D { width: 256, height: 256 };
const FRAMES: usize = 150;

/// `DYN_MSAA=4`: renderiza com MSAA (cor e profundidade com 4 amostras, cor resolvida no swapchain), como um jogo em qualidade máxima.
fn samples() -> vk::SampleCountFlags {
    match std::env::var("DYN_MSAA").ok().as_deref() {
        Some("2") => vk::SampleCountFlags::TYPE_2,
        Some("4") => vk::SampleCountFlags::TYPE_4,
        Some("8") => vk::SampleCountFlags::TYPE_8,
        _ => vk::SampleCountFlags::TYPE_1,
    }
}

fn flag(name: &str) -> bool {
    std::env::var_os(name).is_some_and(|v| v != "0")
}

/// O pixel do triângulo, (0,2; 0,6; 0,9), em BGRA.
fn is_triangle_color(px: [u8; 4]) -> bool {
    px[0].abs_diff(230) <= 2 && px[1].abs_diff(153) <= 2 && px[2].abs_diff(51) <= 2 && px[3] == 255
}

/// `DYN_WINDING=cw|ccw`: o sentido em que se veem os triângulos (o descarte por face esconderia os do outro). `Some(true)` = horário.
fn winding() -> Option<bool> {
    match std::env::var("DYN_WINDING").ok().as_deref() {
        Some("cw") => Some(true),
        Some("ccw") => Some(false),
        _ => None,
    }
}

/// `DYN_RECREATE=N`: a cada N quadros a profundidade é destruída e recriada, como um motor faz ao trocar de cena. O aplicativo
/// espera só os envios dele; a cópia que a layer faz da profundidade no present vai depois, e ninguém avisou o aplicativo dela.
fn recreate_every() -> Option<usize> {
    std::env::var("DYN_RECREATE").ok().and_then(|v| v.parse().ok()).filter(|&n| n > 0)
}

/// Uma estrutura encadeada no `pNext` de um anexo: um cabeçalho e um inteiro. Com um `sType` que ninguém conhece (`DYN_ATTACH_PNEXT`), a
/// layer tem de recusar partir o passe em vez de a descartar em silêncio ao reabri-lo; com o de `VkAttachmentFeedbackLoopInfoEXT`
/// (`DYN_FEEDBACK_LOOP`), tem de repeti-la. O `ash` desta versão não expõe nenhuma das duas.
#[repr(C)]
struct AttachmentStruct {
    s_type: vk::StructureType,
    p_next: *const std::ffi::c_void,
    value: u32,
}

/// `VkPhysicalDeviceUnifiedImageLayoutsFeaturesKHR`: a extensão que define `VkAttachmentFeedbackLoopInfoEXT`.
#[repr(C)]
struct UnifiedImageLayoutsFeatures {
    s_type: vk::StructureType,
    p_next: *mut std::ffi::c_void,
    unified_image_layouts: vk::Bool32,
    unified_image_layouts_video: vk::Bool32,
}
unsafe impl vk::ExtendsDeviceCreateInfo for UnifiedImageLayoutsFeatures {}

/// `VkPhysicalDeviceMaintenance10FeaturesKHR`: a extensão que define a flag de `DYN_LOCAL_READ`.
#[repr(C)]
struct Maintenance10Features {
    s_type: vk::StructureType,
    p_next: *mut std::ffi::c_void,
    maintenance10: vk::Bool32,
}
unsafe impl vk::ExtendsDeviceCreateInfo for Maintenance10Features {}
/// `VK_RENDERING_LOCAL_READ_CONCURRENT_ACCESS_CONTROL_BIT_KHR`: o `ash` desta versão não a expõe.
const LOCAL_READ_CONCURRENT_ACCESS_CONTROL: vk::RenderingFlags = vk::RenderingFlags::from_raw(0x100);

fn spv(bytes: &[u8]) -> Vec<u32> {
    ash::util::read_spv(&mut std::io::Cursor::new(bytes)).expect("SPIR-V")
}

/// Publica o plano da sessão `session` (a partir de 0) no canal da layer que está aberta agora, como o app de controle faria.
fn publish_plan(session: usize) {
    let Ok(template) = std::env::var("DYN_PLAN_TEMPLATE") else { return };
    let dir = std::path::PathBuf::from(std::env::var_os("LINUX_RESHADE_STATE_DIR").expect("DYN_PLAN_TEMPLATE pede LINUX_RESHADE_STATE_DIR"));
    let own = format!("layer-{}-", std::process::id());
    let ids: Vec<String> = std::fs::read_dir(&dir).unwrap().filter_map(|f| f.unwrap().file_name().into_string().ok()).filter(|n| n.starts_with(&own)).collect();
    let [id] = &ids[..] else { panic!("esperava um status desta layer, achei {ids:?}") };
    let step = ipc::PlanStep { template, technique: String::new(), params_id: 0, uniforms: Vec::new() };
    let writer = ipc::ChannelWriter::create_in(&dir, id).expect("canal");
    writer.publish_plan(&ipc::Plan { steps: vec![step; session + 1] }).expect("plano");
    println!("dynamic_clear: sessão {session}, plano de {} etapa(s) publicado para {id}", session + 1);
}

fn main() {
    let sessions = std::env::var("DYN_SESSIONS").ok().and_then(|v| v.parse().ok()).unwrap_or(1);
    for session in 0..sessions {
        unsafe { run(session) }
    }
}

unsafe fn run(session: usize) {
    unsafe {
        let entry = ash::Entry::load().expect("loader Vulkan");
        let app = vk::ApplicationInfo::default().application_name(c"dynclear").api_version(if std::env::var_os("DYN_API14").is_some() { vk::make_api_version(0, 1, 4, 0) } else { vk::make_api_version(0, 1, 3, 0) });
        let extensions = [khr::surface::NAME.as_ptr(), ext::headless_surface::NAME.as_ptr()];
        let instance = entry.create_instance(&vk::InstanceCreateInfo::default().application_info(&app).enabled_extension_names(&extensions), None).expect("instância");
        let hardware = std::env::var_os("DYN_HARDWARE").is_some_and(|v| v != "0");
        let physical = instance
            .enumerate_physical_devices()
            .unwrap()
            .into_iter()
            .find(|&p| {
                let kind = instance.get_physical_device_properties(p).device_type;
                if hardware { kind == vk::PhysicalDeviceType::DISCRETE_GPU } else { kind == vk::PhysicalDeviceType::CPU }
            })
            .expect("dispositivo");
        let surface_fn = khr::surface::Instance::new(&entry, &instance);
        let headless = ext::headless_surface::Instance::new(&entry, &instance);
        let surface = headless.create_headless_surface(&vk::HeadlessSurfaceCreateInfoEXT::default(), None).expect("superfície headless");
        let family = instance
            .get_physical_device_queue_family_properties(physical)
            .iter()
            .enumerate()
            .position(|(i, q)| q.queue_flags.contains(vk::QueueFlags::GRAPHICS) && surface_fn.get_physical_device_surface_support(physical, i as u32, surface).unwrap_or(false))
            .expect("fila gráfica") as u32;
        let priorities = [1.0];
        let queues = [vk::DeviceQueueCreateInfo::default().queue_family_index(family).queue_priorities(&priorities)];
        let mut v13 = vk::PhysicalDeviceVulkan13Features::default().dynamic_rendering(true);
        // `DYN_ATTACH_PNEXT`: a extensão que define a estrutura encadeada do anexo de cor.
        let attach_pnext = flag("DYN_ATTACH_PNEXT");
        let mut local_read = vk::PhysicalDeviceDynamicRenderingLocalReadFeaturesKHR::default().dynamic_rendering_local_read(true);
        let mut device_extensions = vec![khr::swapchain::NAME.as_ptr()];
        let read_flag = flag("DYN_LOCAL_READ");
        if attach_pnext || read_flag {
            device_extensions.push(c"VK_KHR_dynamic_rendering_local_read".as_ptr());
        }
        let mut maintenance10 = Maintenance10Features { s_type: vk::StructureType::from_raw(1_000_630_000), p_next: std::ptr::null_mut(), maintenance10: vk::TRUE };
        if read_flag {
            device_extensions.push(c"VK_KHR_maintenance10".as_ptr());
        }
        let feedback_loop = flag("DYN_FEEDBACK_LOOP");
        assert!(!feedback_loop || !attach_pnext, "DYN_FEEDBACK_LOOP não combina com DYN_ATTACH_PNEXT");
        let mut unified = UnifiedImageLayoutsFeatures { s_type: vk::StructureType::from_raw(1_000_527_000), p_next: std::ptr::null_mut(), unified_image_layouts: vk::TRUE, unified_image_layouts_video: vk::FALSE };
        if feedback_loop {
            device_extensions.push(c"VK_KHR_unified_image_layouts".as_ptr());
        }
        let mut device_info = vk::DeviceCreateInfo::default().queue_create_infos(&queues).enabled_extension_names(&device_extensions).push_next(&mut v13);
        if attach_pnext || read_flag {
            device_info = device_info.push_next(&mut local_read);
        }
        if read_flag {
            device_info = device_info.push_next(&mut maintenance10);
        }
        if feedback_loop {
            device_info = device_info.push_next(&mut unified);
        }
        let device = instance.create_device(physical, &device_info, None).expect("dispositivo lógico");
        let queue = device.get_device_queue(family, 0);
        let memory = instance.get_physical_device_memory_properties(physical);
        let swapchain_fn = khr::swapchain::Device::new(&instance, &device);

        // Swapchain.
        let caps = surface_fn.get_physical_device_surface_capabilities(physical, surface).unwrap();
        let swapchain = swapchain_fn
            .create_swapchain(
                &vk::SwapchainCreateInfoKHR::default()
                    .surface(surface)
                    .min_image_count(caps.min_image_count.max(2))
                    .image_format(COLOR)
                    .image_color_space(vk::ColorSpaceKHR::SRGB_NONLINEAR)
                    .image_extent(SIZE)
                    .image_array_layers(1)
                    .image_usage(vk::ImageUsageFlags::COLOR_ATTACHMENT | vk::ImageUsageFlags::TRANSFER_DST | if flag("DYN_COLOR_DONTCARE") || flag("DYN_KEEP_STATE") || winding().is_some() { vk::ImageUsageFlags::TRANSFER_SRC } else { vk::ImageUsageFlags::empty() })
                    .pre_transform(vk::SurfaceTransformFlagsKHR::IDENTITY)
                    .composite_alpha(vk::CompositeAlphaFlagsKHR::OPAQUE)
                    .present_mode(vk::PresentModeKHR::FIFO)
                    .clipped(winding().is_none()),
                None,
            )
            .expect("swapchain");
        let images = swapchain_fn.get_swapchain_images(swapchain).unwrap();
        let color_views: Vec<vk::ImageView> = images
            .iter()
            .map(|&image| {
                device
                    .create_image_view(&vk::ImageViewCreateInfo::default().image(image).view_type(vk::ImageViewType::TYPE_2D).format(COLOR).subresource_range(vk::ImageSubresourceRange { aspect_mask: vk::ImageAspectFlags::COLOR, level_count: 1, layer_count: 1, ..Default::default() }), None)
                    .unwrap()
            })
            .collect();

        // Profundidade (como um jogo a cria: só `DEPTH_STENCIL_ATTACHMENT`; a layer acrescenta o resto).
        // D16 não tem estêncil: view e barreira só com o aspecto de profundidade (com
        // `DEPTH | STENCIL` a validation acusa `InvalidImageAspect` na barreira, mesmo sem a layer).
        let depth_aspect = if depth_format() == vk::Format::D16_UNORM { vk::ImageAspectFlags::DEPTH } else { vk::ImageAspectFlags::DEPTH | vk::ImageAspectFlags::STENCIL };
        let create_depth = || {
            let image = device
                .create_image(
                    &vk::ImageCreateInfo::default()
                        .image_type(vk::ImageType::TYPE_2D)
                        .format(depth_format())
                        .extent(vk::Extent3D { width: SIZE.width, height: SIZE.height, depth: 1 })
                        .mip_levels(1)
                        .array_layers(1)
                        .samples(samples())
                        .tiling(vk::ImageTiling::OPTIMAL)
                        .usage(vk::ImageUsageFlags::DEPTH_STENCIL_ATTACHMENT)
                        .initial_layout(vk::ImageLayout::UNDEFINED),
                    None,
                )
                .unwrap();
            let req = device.get_image_memory_requirements(image);
            let type_index = (0..memory.memory_type_count).find(|&i| req.memory_type_bits & (1 << i) != 0 && memory.memory_types[i as usize].property_flags.contains(vk::MemoryPropertyFlags::DEVICE_LOCAL)).unwrap_or(0);
            let mem = device.allocate_memory(&vk::MemoryAllocateInfo::default().allocation_size(req.size).memory_type_index(type_index), None).unwrap();
            device.bind_image_memory(image, mem, 0).unwrap();
            let view = device
                .create_image_view(&vk::ImageViewCreateInfo::default().image(image).view_type(vk::ImageViewType::TYPE_2D).format(depth_format()).subresource_range(vk::ImageSubresourceRange { aspect_mask: depth_aspect, level_count: 1, layer_count: 1, ..Default::default() }), None)
                .unwrap();
            (image, mem, view)
        };
        let (mut depth_image, mut depth_memory, mut depth_view) = create_depth();

        // Cor MSAA (só com `DYN_MSAA`): resolve para a imagem do swapchain.
        let msaa = samples() != vk::SampleCountFlags::TYPE_1;
        let (msaa_image, msaa_memory, msaa_view) = if msaa {
            let image = device
                .create_image(
                    &vk::ImageCreateInfo::default()
                        .image_type(vk::ImageType::TYPE_2D)
                        .format(COLOR)
                        .extent(vk::Extent3D { width: SIZE.width, height: SIZE.height, depth: 1 })
                        .mip_levels(1)
                        .array_layers(1)
                        .samples(samples())
                        .tiling(vk::ImageTiling::OPTIMAL)
                        .usage(vk::ImageUsageFlags::COLOR_ATTACHMENT)
                        .initial_layout(vk::ImageLayout::UNDEFINED),
                    None,
                )
                .unwrap();
            let req = device.get_image_memory_requirements(image);
            let type_index = (0..memory.memory_type_count).find(|&i| req.memory_type_bits & (1 << i) != 0 && memory.memory_types[i as usize].property_flags.contains(vk::MemoryPropertyFlags::DEVICE_LOCAL)).unwrap_or(0);
            let mem = device.allocate_memory(&vk::MemoryAllocateInfo::default().allocation_size(req.size).memory_type_index(type_index), None).unwrap();
            device.bind_image_memory(image, mem, 0).unwrap();
            let view = device
                .create_image_view(&vk::ImageViewCreateInfo::default().image(image).view_type(vk::ImageViewType::TYPE_2D).format(COLOR).subresource_range(vk::ImageSubresourceRange { aspect_mask: vk::ImageAspectFlags::COLOR, level_count: 1, layer_count: 1, ..Default::default() }), None)
                .unwrap();
            (image, mem, view)
        } else {
            (vk::Image::null(), vk::DeviceMemory::null(), vk::ImageView::null())
        };

        // Cor transitória (`DYN_COLOR_TRANSIENT`): anexo fora do swapchain, com memória que pode nem existir fora do
        // passe (tile). O conteúdo não sobrevive ao fim do passe: partir o passe leria lixo, então a layer tem de recusar.
        let color_transient = flag("DYN_COLOR_TRANSIENT");
        assert!(!color_transient || !msaa, "DYN_COLOR_TRANSIENT não combina com DYN_MSAA");
        let (transient_image, transient_memory, transient_view) = if color_transient {
            let image = device
                .create_image(
                    &vk::ImageCreateInfo::default()
                        .image_type(vk::ImageType::TYPE_2D)
                        .format(COLOR)
                        .extent(vk::Extent3D { width: SIZE.width, height: SIZE.height, depth: 1 })
                        .mip_levels(1)
                        .array_layers(1)
                        .samples(vk::SampleCountFlags::TYPE_1)
                        .tiling(vk::ImageTiling::OPTIMAL)
                        .usage(vk::ImageUsageFlags::COLOR_ATTACHMENT | vk::ImageUsageFlags::TRANSIENT_ATTACHMENT)
                        .initial_layout(vk::ImageLayout::UNDEFINED),
                    None,
                )
                .unwrap();
            let req = device.get_image_memory_requirements(image);
            let type_index = (0..memory.memory_type_count)
                .find(|&i| req.memory_type_bits & (1 << i) != 0 && memory.memory_types[i as usize].property_flags.contains(vk::MemoryPropertyFlags::LAZILY_ALLOCATED))
                .or_else(|| (0..memory.memory_type_count).find(|&i| req.memory_type_bits & (1 << i) != 0 && memory.memory_types[i as usize].property_flags.contains(vk::MemoryPropertyFlags::DEVICE_LOCAL)))
                .unwrap_or(0);
            let mem = device.allocate_memory(&vk::MemoryAllocateInfo::default().allocation_size(req.size).memory_type_index(type_index), None).unwrap();
            device.bind_image_memory(image, mem, 0).unwrap();
            let view = device
                .create_image_view(&vk::ImageViewCreateInfo::default().image(image).view_type(vk::ImageViewType::TYPE_2D).format(COLOR).subresource_range(vk::ImageSubresourceRange { aspect_mask: vk::ImageAspectFlags::COLOR, level_count: 1, layer_count: 1, ..Default::default() }), None)
                .unwrap();
            (image, mem, view)
        } else {
            (vk::Image::null(), vk::DeviceMemory::null(), vk::ImageView::null())
        };

        // Readback da cor (`DYN_COLOR_DONTCARE` e `DYN_KEEP_STATE`): copia a imagem do swapchain para um buffer visível à CPU depois do
        // último passe, para conferir a cor final.
        let color_dontcare = flag("DYN_COLOR_DONTCARE");
        let keep_state = flag("DYN_KEEP_STATE");
        assert!(!keep_state || !(color_dontcare || color_transient), "DYN_KEEP_STATE não combina com DYN_COLOR_DONTCARE nem DYN_COLOR_TRANSIENT");
        let winding = winding();
        assert!(winding.is_none() || !(color_dontcare || color_transient || keep_state), "DYN_WINDING não combina com DYN_COLOR_DONTCARE, DYN_COLOR_TRANSIENT nem DYN_KEEP_STATE");
        let readback = color_dontcare || keep_state;
        let readback_size = u64::from(SIZE.width) * u64::from(SIZE.height) * 4;
        let (readback_buffer, readback_memory) = if readback || winding.is_some() {
            let buffer = device.create_buffer(&vk::BufferCreateInfo::default().size(readback_size).usage(vk::BufferUsageFlags::TRANSFER_DST).sharing_mode(vk::SharingMode::EXCLUSIVE), None).unwrap();
            let req = device.get_buffer_memory_requirements(buffer);
            let type_index = (0..memory.memory_type_count)
                .find(|&i| req.memory_type_bits & (1 << i) != 0 && memory.memory_types[i as usize].property_flags.contains(vk::MemoryPropertyFlags::HOST_VISIBLE | vk::MemoryPropertyFlags::HOST_COHERENT))
                .expect("memória visível à CPU");
            let mem = device.allocate_memory(&vk::MemoryAllocateInfo::default().allocation_size(req.size).memory_type_index(type_index), None).unwrap();
            device.bind_buffer_memory(buffer, mem, 0).unwrap();
            (buffer, mem)
        } else {
            (vk::Buffer::null(), vk::DeviceMemory::null())
        };

        // Pipeline.
        let vert = device.create_shader_module(&vk::ShaderModuleCreateInfo::default().code(&spv(include_bytes!("data/tri.vert.spv"))), None).unwrap();
        let frag = device.create_shader_module(&vk::ShaderModuleCreateInfo::default().code(&spv(include_bytes!("data/tri.frag.spv"))), None).unwrap();
        let layout = device.create_pipeline_layout(&vk::PipelineLayoutCreateInfo::default(), None).unwrap();
        let main: &CStr = c"main";
        let stages = [
            vk::PipelineShaderStageCreateInfo::default().stage(vk::ShaderStageFlags::VERTEX).module(vert).name(main),
            vk::PipelineShaderStageCreateInfo::default().stage(vk::ShaderStageFlags::FRAGMENT).module(frag).name(main),
        ];
        let blend_attachments = [vk::PipelineColorBlendAttachmentState::default().color_write_mask(vk::ColorComponentFlags::RGBA)];
        let color_formats = [COLOR];
        let stencil_clear = flag("DYN_STENCIL_CLEAR");
        let stencil_attached = stencil_clear || flag("DYN_STENCIL_DONTCARE");
        let mut rendering = vk::PipelineRenderingCreateInfo::default().color_attachment_formats(&color_formats).depth_attachment_format(depth_format());
        if stencil_attached {
            rendering = rendering.stencil_attachment_format(depth_format());
        }
        let dynamic = [vk::DynamicState::VIEWPORT, vk::DynamicState::SCISSOR];
        let mut rasterization = vk::PipelineRasterizationStateCreateInfo::default().polygon_mode(vk::PolygonMode::FILL).cull_mode(vk::CullModeFlags::NONE).line_width(1.0);
        if let Some(clockwise) = winding {
            rasterization = rasterization.cull_mode(vk::CullModeFlags::BACK).front_face(if clockwise { vk::FrontFace::CLOCKWISE } else { vk::FrontFace::COUNTER_CLOCKWISE });
        }
        let pipeline = device
            .create_graphics_pipelines(
                vk::PipelineCache::null(),
                &[vk::GraphicsPipelineCreateInfo::default()
                    .stages(&stages)
                    .vertex_input_state(&vk::PipelineVertexInputStateCreateInfo::default())
                    .input_assembly_state(&vk::PipelineInputAssemblyStateCreateInfo::default().topology(vk::PrimitiveTopology::TRIANGLE_LIST))
                    .viewport_state(&vk::PipelineViewportStateCreateInfo::default().viewport_count(1).scissor_count(1))
                    .rasterization_state(&rasterization)
                    .multisample_state(&vk::PipelineMultisampleStateCreateInfo::default().rasterization_samples(samples()))
                    .depth_stencil_state(&vk::PipelineDepthStencilStateCreateInfo::default().depth_test_enable(true).depth_write_enable(true).depth_compare_op(vk::CompareOp::GREATER_OR_EQUAL))
                    .color_blend_state(&vk::PipelineColorBlendStateCreateInfo::default().attachments(&blend_attachments))
                    .dynamic_state(&vk::PipelineDynamicStateCreateInfo::default().dynamic_states(&dynamic))
                    .layout(layout)
                    .push_next(&mut rendering)],
                None,
            )
            .map_err(|(_, e)| e)
            .expect("pipeline")[0];

        let pool = device.create_command_pool(&vk::CommandPoolCreateInfo::default().queue_family_index(family).flags(vk::CommandPoolCreateFlags::RESET_COMMAND_BUFFER), None).unwrap();
        let cb = device.allocate_command_buffers(&vk::CommandBufferAllocateInfo::default().command_pool(pool).command_buffer_count(1)).unwrap()[0];
        let acquire = device.create_semaphore(&vk::SemaphoreCreateInfo::default(), None).unwrap();
        // Um semáforo de "pronto" por imagem do swapchain: a apresentação o segura até a imagem voltar.
        let render_done: Vec<vk::Semaphore> = images.iter().map(|_| device.create_semaphore(&vk::SemaphoreCreateInfo::default(), None).unwrap()).collect();
        let fence = device.create_fence(&vk::FenceCreateInfo::default(), None).unwrap();

        let barrier = |image: vk::Image, aspect: vk::ImageAspectFlags, old: vk::ImageLayout, new: vk::ImageLayout| {
            vk::ImageMemoryBarrier::default()
                .image(image)
                .old_layout(old)
                .new_layout(new)
                .src_access_mask(vk::AccessFlags::MEMORY_WRITE)
                .dst_access_mask(vk::AccessFlags::MEMORY_READ | vk::AccessFlags::MEMORY_WRITE)
                .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                .subresource_range(vk::ImageSubresourceRange { aspect_mask: aspect, level_count: 1, layer_count: 1, ..Default::default() })
        };
        let area = vk::Rect2D { offset: vk::Offset2D::default(), extent: SIZE };
        // O triângulo do teste cobre a tela toda no sentido horário; com o viewport de altura negativa ele se espelha e fica anti-horário.
        let (viewport_y, viewport_height) = if winding == Some(false) { (SIZE.height as f32, -(SIZE.height as f32)) } else { (0.0, SIZE.height as f32) };
        let viewport = vk::Viewport { x: 0.0, y: viewport_y, width: SIZE.width as f32, height: viewport_height, min_depth: 0.0, max_depth: 1.0 };
        // Com `DYN_WINDING` a cena ocupa só a metade de cima da imagem, para dar para ver se a foto da profundidade saiu espelhada.
        let scene = if winding.is_some() { vk::Rect2D { offset: vk::Offset2D::default(), extent: vk::Extent2D { width: SIZE.width, height: SIZE.height / 2 } } } else { area };
        let all = vk::PipelineStageFlags::ALL_COMMANDS;

        // `DYN_QUERY=1`: uma consulta de oclusão aberta atravessa as limpezas (partir o passe ali seria inválido: a layer não deve partir).
        let query = std::env::var_os("DYN_QUERY").is_some_and(|v| v != "0");
        let query_bursts = std::env::var("DYN_QUERY").is_ok_and(|v| v == "bursts");
        let query_pool = if query { Some(device.create_query_pool(&vk::QueryPoolCreateInfo::default().query_type(vk::QueryType::OCCLUSION).query_count(1), None).expect("pool de consultas")) } else { None };
        let recreate = recreate_every();
        // A profundidade do segundo passe de `DYN_KEEP_STATE`: outra imagem, com um desenho só, para o ponto de captura da layer continuar
        // sendo o fim da cena.
        let overlay = keep_state.then(&create_depth);
        let second_scene = std::env::var("DYN_SECOND_SCENE").ok();
        let lone_clear = std::env::var_os("DYN_LONE_CLEAR").is_some_and(|v| v != "0");
        for frame in 0..FRAMES {
            if frame == 5 {
                publish_plan(session);
            }
            let new_depth = frame == 0 || recreate.is_some_and(|n| frame % n == 0);
            if new_depth && frame > 0 {
                // O quadro anterior do aplicativo terminou (a fence dele já foi esperada): para ele a imagem está livre.
                device.destroy_image_view(depth_view, None);
                device.destroy_image(depth_image, None);
                device.free_memory(depth_memory, None);
                (depth_image, depth_memory, depth_view) = create_depth();
            }
            let (index, _) = swapchain_fn.acquire_next_image(swapchain, u64::MAX, acquire, vk::Fence::null()).expect("acquire");
            let color = images[index as usize];
            device.reset_command_buffer(cb, vk::CommandBufferResetFlags::empty()).unwrap();
            device.begin_command_buffer(cb, &vk::CommandBufferBeginInfo::default()).unwrap();
            // `DYN_WINDING`: no último quadro, a imagem recebida ainda tem o que foi apresentado nela da outra vez, já com o efeito.
            let whole_image = [vk::BufferImageCopy::default()
                .image_subresource(vk::ImageSubresourceLayers { aspect_mask: vk::ImageAspectFlags::COLOR, mip_level: 0, base_array_layer: 0, layer_count: 1 })
                .image_extent(vk::Extent3D { width: SIZE.width, height: SIZE.height, depth: 1 })];
            let presented = winding.is_some() && frame == FRAMES - 1;
            if presented {
                device.cmd_pipeline_barrier(cb, all, all, vk::DependencyFlags::empty(), &[], &[], &[barrier(color, vk::ImageAspectFlags::COLOR, vk::ImageLayout::PRESENT_SRC_KHR, vk::ImageLayout::TRANSFER_SRC_OPTIMAL)]);
                device.cmd_copy_image_to_buffer(cb, color, vk::ImageLayout::TRANSFER_SRC_OPTIMAL, readback_buffer, &whole_image);
            }
            let depth_old = if new_depth { vk::ImageLayout::UNDEFINED } else { vk::ImageLayout::DEPTH_STENCIL_ATTACHMENT_OPTIMAL };
            device.cmd_pipeline_barrier(
                cb,
                all,
                all,
                vk::DependencyFlags::empty(),
                &[],
                &[],
                &[barrier(color, vk::ImageAspectFlags::COLOR, vk::ImageLayout::UNDEFINED, if color_transient { vk::ImageLayout::TRANSFER_DST_OPTIMAL } else { vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL }), barrier(depth_image, depth_aspect, depth_old, vk::ImageLayout::DEPTH_STENCIL_ATTACHMENT_OPTIMAL)],
            );
            if msaa {
                let old = if frame == 0 { vk::ImageLayout::UNDEFINED } else { vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL };
                device.cmd_pipeline_barrier(cb, all, all, vk::DependencyFlags::empty(), &[], &[], &[barrier(msaa_image, vk::ImageAspectFlags::COLOR, old, vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL)]);
            }
            if color_transient {
                // A imagem do swapchain só é apresentada (limpa fora do passe); quem recebe os desenhos é a transitória.
                device.cmd_pipeline_barrier(cb, all, all, vk::DependencyFlags::empty(), &[], &[], &[barrier(transient_image, vk::ImageAspectFlags::COLOR, vk::ImageLayout::UNDEFINED, vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL)]);
                device.cmd_clear_color_image(cb, color, vk::ImageLayout::TRANSFER_DST_OPTIMAL, &vk::ClearColorValue { float32: [0.0, 0.0, 0.0, 1.0] }, &[vk::ImageSubresourceRange { aspect_mask: vk::ImageAspectFlags::COLOR, level_count: 1, layer_count: 1, ..Default::default() }]);
            }
            let color_store = if msaa || color_dontcare || color_transient { vk::AttachmentStoreOp::DONT_CARE } else { vk::AttachmentStoreOp::STORE };
            let mut color_info = vk::RenderingAttachmentInfo::default()
                .image_view(if msaa { msaa_view } else if color_transient { transient_view } else { color_views[index as usize] })
                .image_layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL)
                .load_op(vk::AttachmentLoadOp::CLEAR)
                .store_op(color_store)
                .clear_value(vk::ClearValue { color: vk::ClearColorValue { float32: [0.0, 0.0, 0.0, 1.0] } });
            if msaa {
                color_info = color_info.resolve_mode(vk::ResolveModeFlags::AVERAGE).resolve_image_view(color_views[index as usize]).resolve_image_layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL);
            }
            let chained = AttachmentStruct { s_type: vk::StructureType::from_raw(if feedback_loop { 1_000_527_001 } else { 1_000_232_003 }), p_next: std::ptr::null(), value: 0 };
            let chained: *const std::ffi::c_void = std::ptr::from_ref(&chained).cast();
            if attach_pnext || feedback_loop {
                color_info.p_next = chained;
            }
            let color_attachment = [color_info];
            let mut depth_attachment = vk::RenderingAttachmentInfo::default()
                .image_view(depth_view)
                .image_layout(vk::ImageLayout::DEPTH_STENCIL_ATTACHMENT_OPTIMAL)
                .load_op(vk::AttachmentLoadOp::CLEAR)
                .store_op(if std::env::var_os("DYN_DONTCARE").is_some_and(|v| v != "0") { vk::AttachmentStoreOp::DONT_CARE } else { vk::AttachmentStoreOp::STORE })
                .clear_value(vk::ClearValue { depth_stencil: vk::ClearDepthStencilValue { depth: 0.0, stencil: 0 } });
            if feedback_loop {
                depth_attachment.p_next = chained;
            }
            if let Some(query_pool) = query_pool {
                device.cmd_reset_query_pool(cb, query_pool, 0, 1);
            }
            let stencil_attachment = vk::RenderingAttachmentInfo::default()
                .image_view(depth_view)
                .image_layout(vk::ImageLayout::DEPTH_STENCIL_ATTACHMENT_OPTIMAL)
                .load_op(vk::AttachmentLoadOp::CLEAR)
                .store_op(vk::AttachmentStoreOp::DONT_CARE)
                .clear_value(vk::ClearValue { depth_stencil: vk::ClearDepthStencilValue { depth: 0.0, stencil: 0 } });
            let mut rendering_info = vk::RenderingInfo::default().render_area(area).layer_count(1).color_attachments(&color_attachment).depth_attachment(&depth_attachment);
            if stencil_attached {
                rendering_info = rendering_info.stencil_attachment(&stencil_attachment);
            }
            if read_flag {
                rendering_info = rendering_info.flags(LOCAL_READ_CONCURRENT_ACCESS_CONTROL);
            }
            // O quadro antes da troca não desenha a cena, como uma tela de carregamento: nele o ponto de captura dentro do quadro não chega
            // (nem o do resolve MSAA) e quem lê a profundidade é a cópia do present.
            let loading = recreate.is_some_and(|n| (frame + 1) % n == 0);
            if !loading {
                device.cmd_begin_rendering(cb, &rendering_info);
                device.cmd_bind_pipeline(cb, vk::PipelineBindPoint::GRAPHICS, pipeline);
                device.cmd_set_viewport(cb, 0, &[viewport]);
                device.cmd_set_scissor(cb, 0, &[scene]);
                let clear_depth = [vk::ClearAttachment { aspect_mask: if stencil_clear { vk::ImageAspectFlags::STENCIL } else { vk::ImageAspectFlags::DEPTH }, color_attachment: 0, clear_value: vk::ClearValue { depth_stencil: vk::ClearDepthStencilValue { depth: 0.0, stencil: 0 } } }];
                let rect = [vk::ClearRect { rect: area, base_array_layer: 0, layer_count: 1 }];
                let query_pool = query_pool.filter(|_| !query_bursts || frame % 20 >= 14);
                if let Some(query_pool) = query_pool {
                    device.cmd_begin_query(cb, query_pool, 0, vk::QueryControlFlags::empty());
                }
                // Três segmentos separados por limpezas de profundidade dentro do passe: 40, 3 e 1 desenhos (a regra automática exige pelo menos 32).
                for _ in 0..40 {
                    device.cmd_draw(cb, 3, 1, 0, 0);
                }
                // Com `DYN_RECREATE` não há limpeza no meio: sem ponto de captura dentro do quadro, a layer copia a profundidade no present.
                if recreate.is_none() && !(lone_clear && frame % 20 >= 14) {
                    device.cmd_clear_attachments(cb, &clear_depth, &rect);
                    if color_dontcare {
                        // Depois da limpeza escolhida, só um canto é desenhado: o resto da cor final é o que a primeira metade
                        // deixou (e que um `storeOp` DONT_CARE sem preservação apagaria ao partir o passe).
                        device.cmd_set_scissor(cb, 0, &[vk::Rect2D { offset: vk::Offset2D::default(), extent: vk::Extent2D { width: 16, height: 16 } }]);
                    }
                    for _ in 0..3 {
                        device.cmd_draw(cb, 3, 1, 0, 0);
                    }
                    device.cmd_clear_attachments(cb, &clear_depth, &rect);
                    device.cmd_draw(cb, 3, 1, 0, 0);
                }
                if let Some(query_pool) = query_pool {
                    device.cmd_end_query(cb, query_pool, 0);
                }
                device.cmd_end_rendering(cb);
            }
            if let Some(second) = &second_scene {
                let (color_layout, depth_layout) = (vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL, vk::ImageLayout::DEPTH_STENCIL_ATTACHMENT_OPTIMAL);
                device.cmd_pipeline_barrier(cb, all, all, vk::DependencyFlags::empty(), &[], &[], &[barrier(color, vk::ImageAspectFlags::COLOR, color_layout, color_layout), barrier(depth_image, depth_aspect, depth_layout, depth_layout)]);
                let over = [vk::RenderingAttachmentInfo { load_op: vk::AttachmentLoadOp::LOAD, ..color_attachment[0] }];
                device.cmd_begin_rendering(cb, &vk::RenderingInfo::default().render_area(area).layer_count(1).color_attachments(&over).depth_attachment(&depth_attachment));
                // Dezesseis colunas, cada uma com a sua profundidade.
                let size = if second == "corner" { vk::Extent2D { width: SIZE.width / 4, height: SIZE.height / 4 } } else { SIZE };
                for column in 0..16 {
                    let depth = if second == "flat" { 0.5 } else { (column + 1) as f32 / 20.0 };
                    device.cmd_set_viewport(cb, 0, &[vk::Viewport { min_depth: depth, max_depth: depth, ..viewport }]);
                    device.cmd_set_scissor(cb, 0, &[vk::Rect2D { offset: vk::Offset2D { x: (column * size.width / 16) as i32, y: 0 }, extent: vk::Extent2D { width: size.width / 16, height: size.height } }]);
                    device.cmd_draw(cb, 3, 1, 0, 0);
                }
                device.cmd_end_rendering(cb);
            }
            if let Some((overlay_image, _, overlay_view)) = overlay {
                device.cmd_pipeline_barrier(cb, all, all, vk::DependencyFlags::empty(), &[], &[], &[barrier(overlay_image, depth_aspect, vk::ImageLayout::UNDEFINED, vk::ImageLayout::DEPTH_STENCIL_ATTACHMENT_OPTIMAL)]);
                let overlay_attachment = vk::RenderingAttachmentInfo { image_view: overlay_view, ..depth_attachment };
                let overlay_info = vk::RenderingInfo::default().render_area(area).layer_count(1).color_attachments(&color_attachment).depth_attachment(&overlay_attachment);
                // Apaga a cor e desenha: o pipeline, o viewport e o recorte são os que o aplicativo ligou no passe da cena.
                device.cmd_begin_rendering(cb, &overlay_info);
                device.cmd_draw(cb, 3, 1, 0, 0);
                device.cmd_end_rendering(cb);
            }
            if readback {
                device.cmd_pipeline_barrier(cb, all, all, vk::DependencyFlags::empty(), &[], &[], &[barrier(color, vk::ImageAspectFlags::COLOR, vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL, vk::ImageLayout::TRANSFER_SRC_OPTIMAL)]);
                device.cmd_copy_image_to_buffer(cb, color, vk::ImageLayout::TRANSFER_SRC_OPTIMAL, readback_buffer, &whole_image);
                device.cmd_pipeline_barrier(cb, all, all, vk::DependencyFlags::empty(), &[], &[], &[barrier(color, vk::ImageAspectFlags::COLOR, vk::ImageLayout::TRANSFER_SRC_OPTIMAL, vk::ImageLayout::PRESENT_SRC_KHR)]);
            } else {
                device.cmd_pipeline_barrier(cb, all, all, vk::DependencyFlags::empty(), &[], &[], &[barrier(color, vk::ImageAspectFlags::COLOR, if color_transient { vk::ImageLayout::TRANSFER_DST_OPTIMAL } else { vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL }, vk::ImageLayout::PRESENT_SRC_KHR)]);
            }
            device.end_command_buffer(cb).unwrap();

            let waits = [acquire];
            let stages_wait = [vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT];
            let cbs = [cb];
            let signals = [render_done[index as usize]];
            device.queue_submit(queue, &[vk::SubmitInfo::default().wait_semaphores(&waits).wait_dst_stage_mask(&stages_wait).command_buffers(&cbs).signal_semaphores(&signals)], fence).unwrap();
            let swapchains = [swapchain];
            let indices = [index];
            let _ = swapchain_fn.queue_present(queue, &vk::PresentInfoKHR::default().wait_semaphores(&signals).swapchains(&swapchains).image_indices(&indices));
            device.wait_for_fences(&[fence], true, u64::MAX).unwrap();
            device.reset_fences(&[fence]).unwrap();
            if (readback && frame == FRAMES - 1) || presented {
                let ptr = device.map_memory(readback_memory, 0, readback_size, vk::MemoryMapFlags::empty()).unwrap() as *const u8;
                let pixel = |x: usize, y: usize| {
                    let offset = (y * SIZE.width as usize + x) * 4;
                    [*ptr.add(offset), *ptr.add(offset + 1), *ptr.add(offset + 2), *ptr.add(offset + 3)]
                };
                if presented {
                    println!("dynamic_clear: apresentado em cima BGRA={:?} embaixo BGRA={:?}", pixel(128, 32), pixel(128, 224));
                } else {
                    // `DYN_COLOR_DONTCARE`: o canto (200, 200) só foi desenhado antes da limpeza; o (8, 8), nas duas metades. `DYN_KEEP_STATE`:
                    // os dois só pelo segundo passe.
                    let (corner, center) = (pixel(200, 200), pixel(8, 8));
                    println!("dynamic_clear: cor final canto BGRA={corner:?} centro BGRA={center:?}");
                    for (name, px) in [("canto", corner), ("centro", center)] {
                        assert!(is_triangle_color(px), "cor final do {name} errada: {px:?}");
                    }
                }
                device.unmap_memory(readback_memory);
            }
        }
        device.device_wait_idle().unwrap();
        if let Some(query_pool) = query_pool {
            device.destroy_query_pool(query_pool, None);
        }
        println!("dynamic_clear: {FRAMES} quadros");

        device.destroy_fence(fence, None);
        for s in render_done {
            device.destroy_semaphore(s, None);
        }
        device.destroy_semaphore(acquire, None);
        device.destroy_command_pool(pool, None);
        device.destroy_pipeline(pipeline, None);
        device.destroy_pipeline_layout(layout, None);
        device.destroy_shader_module(frag, None);
        device.destroy_shader_module(vert, None);
        if msaa {
            device.destroy_image_view(msaa_view, None);
            device.destroy_image(msaa_image, None);
            device.free_memory(msaa_memory, None);
        }
        if color_transient {
            device.destroy_image_view(transient_view, None);
            device.destroy_image(transient_image, None);
            device.free_memory(transient_memory, None);
        }
        if let Some((image, memory, view)) = overlay {
            device.destroy_image_view(view, None);
            device.destroy_image(image, None);
            device.free_memory(memory, None);
        }
        if readback || winding.is_some() {
            device.destroy_buffer(readback_buffer, None);
            device.free_memory(readback_memory, None);
        }
        device.destroy_image_view(depth_view, None);
        device.destroy_image(depth_image, None);
        device.free_memory(depth_memory, None);
        for v in color_views {
            device.destroy_image_view(v, None);
        }
        swapchain_fn.destroy_swapchain(swapchain, None);
        device.destroy_device(None);
        surface_fn.destroy_surface(surface, None);
        instance.destroy_instance(None);
    }
}
