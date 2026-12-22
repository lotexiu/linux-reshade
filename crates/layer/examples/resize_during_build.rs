//! Aplicativo de teste da layer: recria o swapchain (resize, com `oldSwapchain`) enquanto a
//! cadeia de efeitos do swapchain antigo ainda está sendo criada na thread `lr-build`.
//!
//! É o cenário do segfault visto na RTX 3060 (a thread de criação gravando `cmd_copy_image`
//! sobre imagens de um swapchain já aposentado pela recriação). Com
//! `LINUX_RESHADE_TEST_BUILD_DELAY_MS` a criação demora de propósito e a recriação cai no meio
//! dela em toda volta, sem depender do tempo de compilação do driver; quem confere a ordem no
//! log da layer (nenhuma recriação com a criação do antigo em andamento) é o
//! `scripts/dev.sh smoke-resize`.
//!
//! Variáveis: `RESIZE_ITERS` (voltas, padrão 20) e `RESIZE_SIZE` (`500x500`, padrão).
//! O swapchain aposentado só é destruído duas voltas depois, como motores que adiam a
//! destruição do antigo: destruir na hora esperaria a criação no `vkDestroySwapchainKHR` e
//! esconderia a janela entre aposentar e destruir.

use ash::{ext, khr, vk};

fn size() -> vk::Extent2D {
    let text = std::env::var("RESIZE_SIZE").unwrap_or_else(|_| "500x500".into());
    let (width, height) = text.split_once('x').expect("RESIZE_SIZE no formato LxA");
    vk::Extent2D { width: width.parse().expect("largura"), height: height.parse().expect("altura") }
}

struct Swap {
    handle: vk::SwapchainKHR,
    images: Vec<vk::Image>,
    done: Vec<vk::Semaphore>,
}

fn main() {
    unsafe { run() }
}

unsafe fn run() {
    unsafe {
        let entry = ash::Entry::load().expect("loader Vulkan");
        let app = vk::ApplicationInfo::default().application_name(c"resizebuild").api_version(vk::make_api_version(0, 1, 3, 0));
        let extensions = [khr::surface::NAME.as_ptr(), ext::headless_surface::NAME.as_ptr()];
        let instance = entry.create_instance(&vk::InstanceCreateInfo::default().application_info(&app).enabled_extension_names(&extensions), None).expect("instância");
        let physical = instance
            .enumerate_physical_devices()
            .unwrap()
            .into_iter()
            .find(|&p| instance.get_physical_device_properties(p).device_type == vk::PhysicalDeviceType::CPU)
            .or_else(|| instance.enumerate_physical_devices().unwrap().into_iter().next())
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
        let device_extensions = [khr::swapchain::NAME.as_ptr()];
        let device = instance.create_device(physical, &vk::DeviceCreateInfo::default().queue_create_infos(&queues).enabled_extension_names(&device_extensions), None).expect("dispositivo lógico");
        let queue = device.get_device_queue(family, 0);
        let swapchain_fn = khr::swapchain::Device::new(&instance, &device);
        let caps = surface_fn.get_physical_device_surface_capabilities(physical, surface).unwrap();
        let extent = size();

        let create = |old: vk::SwapchainKHR| -> Swap {
            let handle = swapchain_fn
                .create_swapchain(
                    &vk::SwapchainCreateInfoKHR::default()
                        .surface(surface)
                        .min_image_count(caps.min_image_count.max(2))
                        .image_format(vk::Format::B8G8R8A8_UNORM)
                        .image_color_space(vk::ColorSpaceKHR::SRGB_NONLINEAR)
                        .image_extent(extent)
                        .image_array_layers(1)
                        .image_usage(vk::ImageUsageFlags::COLOR_ATTACHMENT | vk::ImageUsageFlags::TRANSFER_SRC | vk::ImageUsageFlags::TRANSFER_DST)
                        .pre_transform(vk::SurfaceTransformFlagsKHR::IDENTITY)
                        .composite_alpha(vk::CompositeAlphaFlagsKHR::OPAQUE)
                        .present_mode(vk::PresentModeKHR::FIFO)
                        .clipped(true)
                        .old_swapchain(old),
                    None,
                )
                .expect("swapchain");
            let images = swapchain_fn.get_swapchain_images(handle).unwrap();
            let done = images.iter().map(|_| device.create_semaphore(&vk::SemaphoreCreateInfo::default(), None).unwrap()).collect();
            Swap { handle, images, done }
        };

        let pool = device.create_command_pool(&vk::CommandPoolCreateInfo::default().queue_family_index(family).flags(vk::CommandPoolCreateFlags::RESET_COMMAND_BUFFER), None).unwrap();
        let cb = device.allocate_command_buffers(&vk::CommandBufferAllocateInfo::default().command_pool(pool).command_buffer_count(1)).unwrap()[0];
        let acquire = device.create_semaphore(&vk::SemaphoreCreateInfo::default(), None).unwrap();
        let fence = device.create_fence(&vk::FenceCreateInfo::default(), None).unwrap();

        // Um present: limpa a imagem e apresenta. É o present que faz a layer começar a
        // criar a cadeia (com o atraso de teste, ela fica em andamento depois daqui).
        let present = |swap: &Swap| {
            let (index, _) = swapchain_fn.acquire_next_image(swap.handle, u64::MAX, acquire, vk::Fence::null()).expect("acquire");
            let image = swap.images[index as usize];
            device.reset_command_buffer(cb, vk::CommandBufferResetFlags::empty()).unwrap();
            device.begin_command_buffer(cb, &vk::CommandBufferBeginInfo::default()).unwrap();
            let range = [vk::ImageSubresourceRange { aspect_mask: vk::ImageAspectFlags::COLOR, level_count: 1, layer_count: 1, ..Default::default() }];
            let barrier = |old: vk::ImageLayout, new: vk::ImageLayout| {
                vk::ImageMemoryBarrier::default()
                    .image(image)
                    .old_layout(old)
                    .new_layout(new)
                    .src_access_mask(vk::AccessFlags::MEMORY_WRITE)
                    .dst_access_mask(vk::AccessFlags::MEMORY_READ | vk::AccessFlags::MEMORY_WRITE)
                    .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                    .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                    .subresource_range(range[0])
            };
            let all = vk::PipelineStageFlags::ALL_COMMANDS;
            device.cmd_pipeline_barrier(cb, all, all, vk::DependencyFlags::empty(), &[], &[], &[barrier(vk::ImageLayout::UNDEFINED, vk::ImageLayout::TRANSFER_DST_OPTIMAL)]);
            device.cmd_clear_color_image(cb, image, vk::ImageLayout::TRANSFER_DST_OPTIMAL, &vk::ClearColorValue { float32: [0.1, 0.2, 0.3, 1.0] }, &range);
            device.cmd_pipeline_barrier(cb, all, all, vk::DependencyFlags::empty(), &[], &[], &[barrier(vk::ImageLayout::TRANSFER_DST_OPTIMAL, vk::ImageLayout::PRESENT_SRC_KHR)]);
            device.end_command_buffer(cb).unwrap();
            let waits = [acquire];
            let stages = [vk::PipelineStageFlags::ALL_COMMANDS];
            let cbs = [cb];
            let signals = [swap.done[index as usize]];
            device.queue_submit(queue, &[vk::SubmitInfo::default().wait_semaphores(&waits).wait_dst_stage_mask(&stages).command_buffers(&cbs).signal_semaphores(&signals)], fence).unwrap();
            let swapchains = [swap.handle];
            let indices = [index];
            let _ = swapchain_fn.queue_present(queue, &vk::PresentInfoKHR::default().wait_semaphores(&signals).swapchains(&swapchains).image_indices(&indices));
            device.wait_for_fences(&[fence], true, u64::MAX).unwrap();
            device.reset_fences(&[fence]).unwrap();
        };

        let iters: usize = std::env::var("RESIZE_ITERS").ok().and_then(|v| v.parse().ok()).unwrap_or(20);
        let mut current = create(vk::SwapchainKHR::null());
        let mut retired: Vec<Swap> = Vec::new();
        for _ in 0..iters {
            present(&current); // começa a criação da cadeia deste swapchain
            // Resize no meio da criação: o antigo é aposentado pela recriação e só
            // destruído duas voltas depois.
            let next = create(current.handle);
            retired.push(std::mem::replace(&mut current, next));
            if retired.len() > 2 {
                let old = retired.remove(0);
                device.device_wait_idle().unwrap();
                for semaphore in old.done {
                    device.destroy_semaphore(semaphore, None);
                }
                swapchain_fn.destroy_swapchain(old.handle, None);
            }
            // Presents no novo enquanto a criação do antigo (e a dele) ainda corre.
            present(&current);
            present(&current);
        }
        // Deixa a última cadeia terminar e ser instalada antes de sair.
        for _ in 0..40 {
            present(&current);
            std::thread::sleep(std::time::Duration::from_millis(25));
        }
        device.device_wait_idle().unwrap();
        println!("resize_during_build: {iters} recriações durante a criação");
        for swap in retired.into_iter().chain([current]) {
            for semaphore in swap.done {
                device.destroy_semaphore(semaphore, None);
            }
            swapchain_fn.destroy_swapchain(swap.handle, None);
        }
        device.destroy_fence(fence, None);
        device.destroy_semaphore(acquire, None);
        device.destroy_command_pool(pool, None);
        device.destroy_device(None);
        surface_fn.destroy_surface(surface, None);
        instance.destroy_instance(None);
    }
}
