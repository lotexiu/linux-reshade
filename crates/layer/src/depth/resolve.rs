//! O resolve da profundidade MSAA. Uma imagem de profundidade com várias amostras por pixel não pode ser lida como as demais
//! (os efeitos esperam uma amostra por pixel), e `vkCmdResolveImage` não resolve profundidade. Então a layer guarda a amostra 0 de
//! cada pixel numa imagem própria de uma amostra: a "foto" que os efeitos já sabem usar.
//!
//! São dois jeitos, e o dispositivo decide qual (`How`):
//! - **Passe vazio**: um passe que carrega a imagem MSAA, não desenha nada e, ao terminar, resolve a profundidade na foto
//!   (`VkSubpassDescriptionDepthStencilResolve`, do Vulkan 1.2 ou de `VK_KHR_depth_stencil_resolve`). Não liga nada no command buffer,
//!   por isso pode ir no meio do quadro do jogo.
//! - **Desenho**, onde o primeiro não existe: um pipeline da layer lê a amostra 0 e a escreve com `gl_FragDepth`. Só pode ir num
//!   command buffer da layer (ver `fits_game_commands`): no do jogo, trocaria o pipeline, o viewport e os descritores que ele ligou,
//!   e o jogo segue desenhando como se nada tivesse mudado. Com o DXVK 3 (`VK_EXT_descriptor_heap`) um único
//!   `vkCmdBindDescriptorSets` invalida todos os descritores, e o ATLYSS com anti-aliasing ficava com a tela preta.

use super::Snapshot;
use super::snapshot::Source;
use crate::state::DeviceData;
use ash::vk::{self, Handle};
use std::collections::HashMap;
use vk_layer::guard::MutexRecover as _;

const VERT: &[u8] = include_bytes!("shaders/resolve.vert.spv");
const FRAG: &[u8] = include_bytes!("shaders/resolve.frag.spv");
/// O formato da foto resolvida por desenho (profundidade pura, de uma amostra). A do passe vazio tem o formato da imagem do jogo.
const DRAWN_FORMAT: vk::Format = vk::Format::D32_SFLOAT;
/// Quantos conjuntos de descritores se revezam: um conjunto não pode ser reescrito enquanto um command buffer pendente o usa.
const SETS: usize = 24;

/// O resolve pode ser gravado num command buffer do jogo sem mexer no que ele ligou? Só o passe vazio pode.
pub(super) fn fits_game_commands(data: &DeviceData) -> bool {
    data.depth.depth_resolve && data.depth.next.create_render_pass2.is_some()
}

/// O formato da foto de uma imagem: o dela, para a cópia e para o passe vazio (`fits`, ver `fits_game_commands`); o do desenho, com MSAA
/// e sem ele. Quem cria a foto e quem a entrega aos efeitos usam o mesmo: uma view noutro formato seria inválida.
pub(super) fn photo_format(samples: u32, format: i32, fits: bool) -> i32 {
    if samples > 1 && !fits { DRAWN_FORMAT.as_raw() } else { format }
}

/// Os recursos do resolve, criados uma vez por dispositivo.
pub(crate) struct Resolver {
    how: How,
    /// A view de cada imagem MSAA já vista.
    views: HashMap<u64, vk::ImageView>,
}

enum How {
    /// Um passe por formato e contagem de amostras já vistos.
    EmptyPass(HashMap<(vk::Format, u32), vk::RenderPass>),
    Draw(Draw),
}

/// O lado da foto num resolve: a view dela e os framebuffers que a usam, um por imagem MSAA (no desenho a imagem do jogo não é anexo:
/// um só, com a chave 0).
pub(crate) struct ResolveTarget {
    view: vk::ImageView,
    framebuffers: HashMap<u64, vk::Framebuffer>,
}

impl ResolveTarget {
    unsafe fn framebuffer(&mut self, device: &ash::Device, key: u64, pass: vk::RenderPass, attachments: &[vk::ImageView], area: vk::Extent2D) -> Option<vk::Framebuffer> {
        if let Some(framebuffer) = self.framebuffers.get(&key) {
            return Some(*framebuffer);
        }
        let info = vk::FramebufferCreateInfo::default().render_pass(pass).attachments(attachments).width(area.width).height(area.height).layers(1);
        let framebuffer = unsafe { device.create_framebuffer(&info, None) }.ok()?;
        self.framebuffers.insert(key, framebuffer);
        Some(framebuffer)
    }
}

fn aspects(format: vk::Format) -> vk::ImageAspectFlags {
    if postfx::effect::depth_has_stencil(format) { vk::ImageAspectFlags::DEPTH | vk::ImageAspectFlags::STENCIL } else { vk::ImageAspectFlags::DEPTH }
}

unsafe fn create_view(device: &ash::Device, image: vk::Image, format: vk::Format, aspect: vk::ImageAspectFlags) -> Option<vk::ImageView> {
    let info = vk::ImageViewCreateInfo::default()
        .image(image)
        .view_type(vk::ImageViewType::TYPE_2D)
        .format(format)
        .subresource_range(vk::ImageSubresourceRange { aspect_mask: aspect, level_count: 1, layer_count: 1, ..Default::default() });
    unsafe { device.create_image_view(&info, None) }.ok()
}

/// Os estágios e acessos do passe vazio: carregar, guardar e resolver a profundidade (o resolve é do estágio de saída de cor).
const PASS_STAGES: vk::PipelineStageFlags = vk::PipelineStageFlags::from_raw(
    vk::PipelineStageFlags::EARLY_FRAGMENT_TESTS.as_raw() | vk::PipelineStageFlags::LATE_FRAGMENT_TESTS.as_raw() | vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT.as_raw(),
);
const PASS_WRITES: vk::AccessFlags = vk::AccessFlags::from_raw(vk::AccessFlags::DEPTH_STENCIL_ATTACHMENT_WRITE.as_raw() | vk::AccessFlags::COLOR_ATTACHMENT_WRITE.as_raw());
const PASS_ACCESS: vk::AccessFlags = vk::AccessFlags::from_raw(PASS_WRITES.as_raw() | vk::AccessFlags::DEPTH_STENCIL_ATTACHMENT_READ.as_raw() | vk::AccessFlags::COLOR_ATTACHMENT_READ.as_raw());

/// O passe vazio: a imagem MSAA entra e sai como estava (`LOAD`/`STORE`) e a amostra 0 vai para a foto. O estêncil, se há, é
/// resolvido junto: com o mesmo modo nos dois, vale em qualquer GPU (não depende de `independentResolve`).
unsafe fn create_empty_pass(data: &DeviceData, format: vk::Format, samples: u32) -> Option<vk::RenderPass> {
    let create = data.depth.next.create_render_pass2?;
    let attached = vk::ImageLayout::DEPTH_STENCIL_ATTACHMENT_OPTIMAL;
    let attachments = [
        vk::AttachmentDescription2::default()
            .format(format)
            .samples(vk::SampleCountFlags::from_raw(samples))
            .load_op(vk::AttachmentLoadOp::LOAD)
            .store_op(vk::AttachmentStoreOp::STORE)
            .stencil_load_op(vk::AttachmentLoadOp::LOAD)
            .stencil_store_op(vk::AttachmentStoreOp::STORE)
            .initial_layout(attached)
            .final_layout(attached),
        vk::AttachmentDescription2::default()
            .format(format)
            .samples(vk::SampleCountFlags::TYPE_1)
            .load_op(vk::AttachmentLoadOp::DONT_CARE)
            .store_op(vk::AttachmentStoreOp::STORE)
            .stencil_load_op(vk::AttachmentLoadOp::DONT_CARE)
            .stencil_store_op(vk::AttachmentStoreOp::DONT_CARE)
            .initial_layout(vk::ImageLayout::UNDEFINED)
            .final_layout(vk::ImageLayout::DEPTH_STENCIL_READ_ONLY_OPTIMAL),
    ];
    let source = vk::AttachmentReference2::default().attachment(0).layout(attached);
    let target = vk::AttachmentReference2::default().attachment(1).layout(attached);
    let mode = vk::ResolveModeFlags::SAMPLE_ZERO;
    let mut resolve = vk::SubpassDescriptionDepthStencilResolve::default().depth_resolve_mode(mode).stencil_resolve_mode(mode).depth_stencil_resolve_attachment(&target);
    let subpass = [vk::SubpassDescription2::default().pipeline_bind_point(vk::PipelineBindPoint::GRAPHICS).depth_stencil_attachment(&source).push_next(&mut resolve)];
    // A foto: antes, quem a usou por último foram os efeitos do quadro anterior; depois, são os deste.
    let (all, memory) = (vk::PipelineStageFlags::ALL_COMMANDS, vk::AccessFlags::MEMORY_READ | vk::AccessFlags::MEMORY_WRITE);
    let dependencies = [
        vk::SubpassDependency2::default().src_subpass(vk::SUBPASS_EXTERNAL).dst_subpass(0).src_stage_mask(all).src_access_mask(memory).dst_stage_mask(PASS_STAGES).dst_access_mask(PASS_ACCESS),
        vk::SubpassDependency2::default().src_subpass(0).dst_subpass(vk::SUBPASS_EXTERNAL).src_stage_mask(PASS_STAGES).src_access_mask(PASS_WRITES).dst_stage_mask(all).dst_access_mask(memory),
    ];
    let info = vk::RenderPassCreateInfo2::default().attachments(&attachments).subpasses(&subpass).dependencies(&dependencies);
    let mut pass = vk::RenderPass::null();
    (unsafe { create(data.device.handle(), &info, std::ptr::null(), &mut pass) } == vk::Result::SUCCESS).then_some(pass)
}

/// O pipeline que desenha a amostra 0 na foto.
struct Draw {
    render_pass: vk::RenderPass,
    set_layout: vk::DescriptorSetLayout,
    pipeline_layout: vk::PipelineLayout,
    pipeline: vk::Pipeline,
    pool: vk::DescriptorPool,
    sets: Vec<vk::DescriptorSet>,
    next: usize,
}

fn words(bytes: &[u8]) -> Vec<u32> {
    bytes.chunks_exact(4).map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]])).collect()
}

impl Draw {
    unsafe fn new(device: &ash::Device) -> Option<Self> {
        unsafe {
            let attachment = vk::AttachmentDescription::default()
                .format(DRAWN_FORMAT)
                .samples(vk::SampleCountFlags::TYPE_1)
                .load_op(vk::AttachmentLoadOp::DONT_CARE)
                .store_op(vk::AttachmentStoreOp::STORE)
                .stencil_load_op(vk::AttachmentLoadOp::DONT_CARE)
                .stencil_store_op(vk::AttachmentStoreOp::DONT_CARE)
                .initial_layout(vk::ImageLayout::UNDEFINED)
                .final_layout(vk::ImageLayout::DEPTH_STENCIL_READ_ONLY_OPTIMAL);
            let depth_ref = vk::AttachmentReference::default().attachment(0).layout(vk::ImageLayout::DEPTH_STENCIL_ATTACHMENT_OPTIMAL);
            let subpass = vk::SubpassDescription::default().pipeline_bind_point(vk::PipelineBindPoint::GRAPHICS).depth_stencil_attachment(&depth_ref);
            let dependency = vk::SubpassDependency::default()
                .src_subpass(0)
                .dst_subpass(vk::SUBPASS_EXTERNAL)
                .src_stage_mask(vk::PipelineStageFlags::LATE_FRAGMENT_TESTS)
                .dst_stage_mask(vk::PipelineStageFlags::ALL_COMMANDS)
                .src_access_mask(vk::AccessFlags::DEPTH_STENCIL_ATTACHMENT_WRITE)
                .dst_access_mask(vk::AccessFlags::MEMORY_READ);
            let render_pass = device
                .create_render_pass(&vk::RenderPassCreateInfo::default().attachments(std::slice::from_ref(&attachment)).subpasses(std::slice::from_ref(&subpass)).dependencies(std::slice::from_ref(&dependency)), None)
                .ok()?;
            let binding = vk::DescriptorSetLayoutBinding::default().binding(0).descriptor_type(vk::DescriptorType::SAMPLED_IMAGE).descriptor_count(1).stage_flags(vk::ShaderStageFlags::FRAGMENT);
            let set_layout = device.create_descriptor_set_layout(&vk::DescriptorSetLayoutCreateInfo::default().bindings(std::slice::from_ref(&binding)), None).ok()?;
            let pipeline_layout = device.create_pipeline_layout(&vk::PipelineLayoutCreateInfo::default().set_layouts(std::slice::from_ref(&set_layout)), None).ok()?;
            let vert = device.create_shader_module(&vk::ShaderModuleCreateInfo::default().code(&words(VERT)), None).ok()?;
            let frag = device.create_shader_module(&vk::ShaderModuleCreateInfo::default().code(&words(FRAG)), None).ok()?;
            let stages = [
                vk::PipelineShaderStageCreateInfo::default().stage(vk::ShaderStageFlags::VERTEX).module(vert).name(c"main"),
                vk::PipelineShaderStageCreateInfo::default().stage(vk::ShaderStageFlags::FRAGMENT).module(frag).name(c"main"),
            ];
            let dynamic = [vk::DynamicState::VIEWPORT, vk::DynamicState::SCISSOR];
            let pipeline = device.create_graphics_pipelines(
                vk::PipelineCache::null(),
                &[vk::GraphicsPipelineCreateInfo::default()
                    .stages(&stages)
                    .vertex_input_state(&vk::PipelineVertexInputStateCreateInfo::default())
                    .input_assembly_state(&vk::PipelineInputAssemblyStateCreateInfo::default().topology(vk::PrimitiveTopology::TRIANGLE_LIST))
                    .viewport_state(&vk::PipelineViewportStateCreateInfo::default().viewport_count(1).scissor_count(1))
                    .rasterization_state(&vk::PipelineRasterizationStateCreateInfo::default().polygon_mode(vk::PolygonMode::FILL).cull_mode(vk::CullModeFlags::NONE).line_width(1.0))
                    .multisample_state(&vk::PipelineMultisampleStateCreateInfo::default().rasterization_samples(vk::SampleCountFlags::TYPE_1))
                    .depth_stencil_state(&vk::PipelineDepthStencilStateCreateInfo::default().depth_test_enable(true).depth_write_enable(true).depth_compare_op(vk::CompareOp::ALWAYS))
                    .color_blend_state(&vk::PipelineColorBlendStateCreateInfo::default())
                    .dynamic_state(&vk::PipelineDynamicStateCreateInfo::default().dynamic_states(&dynamic))
                    .layout(pipeline_layout)
                    .render_pass(render_pass)
                    .subpass(0)],
                None,
            );
            device.destroy_shader_module(vert, None);
            device.destroy_shader_module(frag, None);
            let pipeline = pipeline.ok()?[0];
            let sizes = [vk::DescriptorPoolSize::default().ty(vk::DescriptorType::SAMPLED_IMAGE).descriptor_count(SETS as u32)];
            let pool = device.create_descriptor_pool(&vk::DescriptorPoolCreateInfo::default().max_sets(SETS as u32).pool_sizes(&sizes), None).ok()?;
            let layouts = vec![set_layout; SETS];
            let sets = device.allocate_descriptor_sets(&vk::DescriptorSetAllocateInfo::default().descriptor_pool(pool).set_layouts(&layouts)).ok()?;
            Some(Self { render_pass, set_layout, pipeline_layout, pipeline, pool, sets, next: 0 })
        }
    }

    unsafe fn destroy(&self, device: &ash::Device) {
        unsafe {
            device.destroy_descriptor_pool(self.pool, None);
            device.destroy_pipeline(self.pipeline, None);
            device.destroy_pipeline_layout(self.pipeline_layout, None);
            device.destroy_descriptor_set_layout(self.set_layout, None);
            device.destroy_render_pass(self.render_pass, None);
        }
    }
}

impl Resolver {
    unsafe fn new(data: &DeviceData) -> Option<Self> {
        let how = if fits_game_commands(data) { How::EmptyPass(HashMap::new()) } else { How::Draw(unsafe { Draw::new(&data.device) }?) };
        Some(Self { how, views: HashMap::new() })
    }

    /// A view da imagem MSAA. O passe vazio a usa inteira, como anexo; o desenho lê só a profundidade.
    unsafe fn source_view(&mut self, device: &ash::Device, source: &Source) -> Option<vk::ImageView> {
        if let Some(view) = self.views.get(&source.image.as_raw()) {
            return Some(*view);
        }
        let aspect = if matches!(self.how, How::Draw(_)) { vk::ImageAspectFlags::DEPTH } else { aspects(source.format) };
        let view = unsafe { create_view(device, source.image, source.format, aspect) }?;
        self.views.insert(source.image.as_raw(), view);
        Some(view)
    }

    unsafe fn destroy(&mut self, device: &ash::Device) {
        unsafe {
            for (_, view) in self.views.drain() {
                device.destroy_image_view(view, None);
            }
            match &mut self.how {
                How::EmptyPass(passes) => passes.drain().for_each(|(_, pass)| device.destroy_render_pass(pass, None)),
                How::Draw(draw) => draw.destroy(device),
            }
        }
    }
}

/// Esquece o que foi criado para uma imagem MSAA que o jogo vai destruir.
///
/// # Safety
/// `data.device` válido; a GPU já terminou com a imagem.
pub(super) unsafe fn forget_image(data: &DeviceData, image: u64) {
    let forget_framebuffer = |snapshot: &mut Snapshot| {
        let targets = [snapshot.resolve.as_mut(), snapshot.before_flip.as_mut().and_then(|scratch| scratch.resolve.as_mut())];
        for framebuffer in targets.into_iter().flatten().filter_map(|target| target.framebuffers.remove(&image)) {
            unsafe { data.device.destroy_framebuffer(framebuffer, None) };
        }
    };
    data.depth.snapshot.lock_recover().iter_mut().for_each(forget_framebuffer);
    data.depth.retired.lock_recover().iter_mut().for_each(|(old, _)| forget_framebuffer(old));
    if let Some(view) = data.depth.resolver.lock_recover().as_mut().and_then(|resolver| resolver.views.remove(&image)) {
        unsafe { data.device.destroy_image_view(view, None) };
    }
}

/// Prepara a foto para receber um resolve (se ainda não está).
///
/// # Safety
/// `data.device` válido; a foto é dona da imagem.
pub(super) unsafe fn ensure_target(data: &DeviceData, snapshot: &mut Snapshot) -> bool {
    if snapshot.resolve.is_some() {
        return true;
    }
    let mut resolver = data.depth.resolver.lock_recover();
    if resolver.is_none() {
        *resolver = unsafe { Resolver::new(data) };
    }
    if resolver.is_none() {
        return false;
    }
    let view = unsafe { create_view(&data.device, snapshot.image, snapshot.format, aspects(snapshot.format)) };
    snapshot.resolve = view.map(|view| ResolveTarget { view, framebuffers: HashMap::new() });
    snapshot.resolve.is_some()
}

pub(super) unsafe fn destroy_target(device: &ash::Device, target: ResolveTarget) {
    unsafe {
        for (_, framebuffer) in target.framebuffers {
            device.destroy_framebuffer(framebuffer, None);
        }
        device.destroy_image_view(target.view, None);
    }
}

pub(super) unsafe fn destroy_resolver(data: &DeviceData) {
    if let Some(mut r) = data.depth.resolver.lock_recover().take() {
        unsafe { r.destroy(&data.device) };
    }
}

/// Grava o resolve: a amostra 0 da profundidade MSAA vira a foto, e a imagem do jogo volta ao layout em que estava. Com `flip`, ela cai em
/// `Snapshot::before_flip`, se há uma: o resolve não espelha, e quem chama a copia espelhada. Devolve a imagem em que ela caiu.
///
/// # Safety
/// `cmd` em gravação, fora de um passe de renderização; sendo do jogo, só com `fits_game_commands`. O layout em `source` é o da
/// imagem neste ponto.
pub(super) unsafe fn record(data: &DeviceData, cmd: vk::CommandBuffer, source: &Source, flip: bool) -> Option<vk::Image> {
    let mut slot = data.depth.snapshot.lock_recover();
    let photo = slot.as_mut()?;
    let photo = if flip && photo.before_flip.is_some() { photo.before_flip.as_deref_mut()? } else { photo };
    let (resolved, target) = (photo.image, photo.resolve.as_mut()?);
    let mut guard = data.depth.resolver.lock_recover();
    let resolver = guard.as_mut()?;
    let device = &data.device;
    let extent = vk::Extent2D { width: source.width, height: source.height };
    let area = vk::Rect2D { offset: vk::Offset2D::default(), extent };
    let range = vk::ImageSubresourceRange { aspect_mask: aspects(source.format), level_count: 1, layer_count: 1, ..Default::default() };
    let barrier = |old: vk::ImageLayout, new: vk::ImageLayout, src_access: vk::AccessFlags, dst_access: vk::AccessFlags| {
        vk::ImageMemoryBarrier::default()
            .image(source.image)
            .old_layout(old)
            .new_layout(new)
            .src_access_mask(src_access)
            .dst_access_mask(dst_access)
            .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
            .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
            .subresource_range(range)
    };
    // Quem escreveu foi o jogo, e o próximo uso dele é desconhecido (ALL nas duas pontas); no meio, só os estágios do resolve.
    let (all, memory) = (vk::PipelineStageFlags::ALL_COMMANDS, vk::AccessFlags::MEMORY_READ | vk::AccessFlags::MEMORY_WRITE);
    unsafe {
        let view = resolver.source_view(device, source)?;
        match &mut resolver.how {
            How::EmptyPass(passes) => {
                let key = (source.format, source.samples);
                let pass = passes.get(&key).copied().or_else(|| create_empty_pass(data, source.format, source.samples))?;
                passes.insert(key, pass);
                let framebuffer = target.framebuffer(device, source.image.as_raw(), pass, &[view, target.view], extent)?;
                let attached = vk::ImageLayout::DEPTH_STENCIL_ATTACHMENT_OPTIMAL;
                device.cmd_pipeline_barrier(cmd, all, PASS_STAGES, vk::DependencyFlags::empty(), &[], &[], &[barrier(source.layout, attached, memory, PASS_ACCESS)]);
                device.cmd_begin_render_pass(cmd, &vk::RenderPassBeginInfo::default().render_pass(pass).framebuffer(framebuffer).render_area(area), vk::SubpassContents::INLINE);
                device.cmd_end_render_pass(cmd);
                device.cmd_pipeline_barrier(cmd, PASS_STAGES, all, vk::DependencyFlags::empty(), &[], &[], &[barrier(attached, source.layout, PASS_WRITES, memory)]);
            }
            How::Draw(draw) => {
                let framebuffer = target.framebuffer(device, 0, draw.render_pass, &[target.view], extent)?;
                let set = draw.sets[draw.next % SETS];
                draw.next += 1;
                let (fragment, read) = (vk::PipelineStageFlags::FRAGMENT_SHADER, vk::ImageLayout::DEPTH_STENCIL_READ_ONLY_OPTIMAL);
                let image_info = [vk::DescriptorImageInfo::default().image_view(view).image_layout(read)];
                device.update_descriptor_sets(&[vk::WriteDescriptorSet::default().dst_set(set).dst_binding(0).descriptor_type(vk::DescriptorType::SAMPLED_IMAGE).image_info(&image_info)], &[]);
                device.cmd_pipeline_barrier(cmd, all, fragment, vk::DependencyFlags::empty(), &[], &[], &[barrier(source.layout, read, memory, vk::AccessFlags::SHADER_READ)]);
                device.cmd_begin_render_pass(cmd, &vk::RenderPassBeginInfo::default().render_pass(draw.render_pass).framebuffer(framebuffer).render_area(area), vk::SubpassContents::INLINE);
                device.cmd_bind_pipeline(cmd, vk::PipelineBindPoint::GRAPHICS, draw.pipeline);
                device.cmd_set_viewport(cmd, 0, &[vk::Viewport { x: 0.0, y: 0.0, width: extent.width as f32, height: extent.height as f32, min_depth: 0.0, max_depth: 1.0 }]);
                device.cmd_set_scissor(cmd, 0, &[area]);
                device.cmd_bind_descriptor_sets(cmd, vk::PipelineBindPoint::GRAPHICS, draw.pipeline_layout, 0, &[set], &[]);
                device.cmd_draw(cmd, 3, 1, 0, 0);
                device.cmd_end_render_pass(cmd);
                device.cmd_pipeline_barrier(cmd, fragment, all, vk::DependencyFlags::empty(), &[], &[], &[barrier(read, source.layout, vk::AccessFlags::SHADER_READ, memory)]);
            }
        }
    }
    Some(resolved)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_drawn_resolve_changes_the_format_of_the_photo() {
        for format in [vk::Format::D24_UNORM_S8_UINT, vk::Format::D16_UNORM, vk::Format::D32_SFLOAT_S8_UINT] {
            let format = format.as_raw();
            assert_eq!(photo_format(4, format, true), format, "o passe vazio resolve no formato do jogo");
            assert_eq!(photo_format(4, format, false), DRAWN_FORMAT.as_raw());
            assert_eq!(photo_format(1, format, false), format, "sem MSAA é uma cópia");
        }
    }
}
