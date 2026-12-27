//! A criação e a destruição de objetos do jogo que a profundidade precisa conhecer: imagens, views, framebuffers, passes de renderização e pipelines.

use super::*;

pub(super) unsafe extern "system" fn create_image(
    device: vk::Device,
    p_create_info: *const vk::ImageCreateInfo<'_>,
    p_allocator: *const vk::AllocationCallbacks<'_>,
    p_image: *mut vk::Image,
) -> vk::Result {
    unsafe {
        let Some(data) = data_of(device.as_raw()) else {
            // Dispositivo não registrado: repassa ao próximo elo, sem anotar nada.
            if let Some(next) = crate::proc_addr::forward::<vk::PFN_vkCreateImage>("vkCreateImage") {
                return next(device, p_create_info, p_allocator, p_image);
            }
            return vk::Result::ERROR_DEVICE_LOST;
        };
        // Classe create de objeto: preparar/anotar é guardado; pânico vira pedido original
        // (sem uso extra) ou sucesso sem anotação, nunca erro por defeito nosso.
        let prepared = if data.is_dead() || data.depth.is_dead() {
            None
        } else {
            match guarded(|| {
                let c = &*p_create_info;
                let is_depth = c.image_type == vk::ImageType::TYPE_2D && is_depth_format(c.format) && c.usage.contains(vk::ImageUsageFlags::DEPTH_STENCIL_ATTACHMENT);
                // Armado: acrescenta `SAMPLED` (sem MSAA, e só se o formato aceita) para os efeitos amostrarem a imagem original.
                let mut patched = *c;
                // Transitória não pode ser amostrada nem copiada (o uso dela é só anexo), e
                // protegida não pode ser lida fora do contexto protegido: nem tenta patchear.
                let patchable = !c.usage.contains(vk::ImageUsageFlags::TRANSIENT_ATTACHMENT) && !c.flags.contains(vk::ImageCreateFlags::PROTECTED);
                if is_depth && data.depth.armed && patchable && (c.samples == vk::SampleCountFlags::TYPE_1 || msaa_sampleable(&data, c)) {
                    // `SAMPLED` para os efeitos lerem a original; `TRANSFER_SRC` para a foto de um passe (cópia). Só o que o formato aceita.
                    for (flag, feature) in [(vk::ImageUsageFlags::SAMPLED, vk::FormatFeatureFlags::SAMPLED_IMAGE), (vk::ImageUsageFlags::TRANSFER_SRC, vk::FormatFeatureFlags::TRANSFER_SRC)] {
                        if !c.usage.contains(flag) && format_supports(&data, c.format, c.tiling, feature) {
                            patched.usage |= flag;
                        }
                    }
                }
                (patched, is_depth)
            }) {
                Ok(prepared) => Some(prepared),
                Err(()) => {
                    data.depth.mark_dead("vkCreateImage");
                    None
                }
            }
        };
        let c = &*p_create_info;
        // Combinação que a checagem de formato não pega (esparsa, limites do driver): se a
        // criação patcheada falhar, volta ao pedido original e a imagem fica sem `SAMPLED`
        // (a candidata aparece recusada com motivo, o jogo não falha por causa da layer).
        let mut patched_result = vk::Result::SUCCESS;
        let (result, fell_back) = match &prepared {
            Some((patched, _)) => crate::swapchain::create_with_fallback(patched.usage != c.usage, |use_patched| {
                let attempt = if use_patched { patched } else { c };
                let result = (data.device.fp_v1_0().create_image)(device, attempt, p_allocator, p_image);
                if use_patched {
                    patched_result = result;
                }
                result
            }),
            None => ((data.device.fp_v1_0().create_image)(device, p_create_info, p_allocator, p_image), false),
        };
        if fell_back && result == vk::Result::SUCCESS {
            log!("imagem de profundidade {}x{} criada sem o uso extra: a criação patcheada falhou ({})", c.extent.width, c.extent.height, patched_result.as_raw());
        }
        if result == vk::Result::SUCCESS && let Some((patched, is_depth)) = &prepared {
            let sampled = if fell_back { c.usage } else { patched.usage }.contains(vk::ImageUsageFlags::SAMPLED);
            let is_depth = *is_depth;
            observe(&data, "vkCreateImage (anotando)", || {
                // Imagem nova (talvez num handle reusado): nenhuma resposta/registro da anterior vale.
                data.depth.screen.forget_image((*p_image).as_raw());
                data.depth.all_views.lock_recover().retain(|_, (owner, _)| *owner != (*p_image).as_raw());
                if !is_depth {
                    data.depth.images.lock_recover().remove(&(*p_image).as_raw());
                    data.depth.image_layouts.lock_recover().remove(&(*p_image).as_raw());
                }
                // Anexo transitório não pode ser partido numa limpeza (o conteúdo morre no fim do passe): anota a imagem
                // para reconhecer as views dela depois. Handle reusado troca de lado conforme o uso novo.
                let mut transient = data.depth.transient_images.lock_recover();
                if c.usage.contains(vk::ImageUsageFlags::TRANSIENT_ATTACHMENT) {
                    transient.insert((*p_image).as_raw());
                } else {
                    transient.remove(&(*p_image).as_raw());
                }
                drop(transient);
                if is_depth {
                    let info = ImageInfo {
                        width: c.extent.width,
                        height: c.extent.height,
                        format: c.format.as_raw(),
                        samples: c.samples.as_raw(),
                        sampled,
                        usage: c.usage.as_raw(),
                        mip_levels: c.mip_levels,
                        array_layers: c.array_layers,
                    };
                    data.depth.images.lock_recover().insert((*p_image).as_raw(), info);
                }
            });
        }
        result
    }
}

/// Uma imagem de profundidade MSAA que a GPU deixa amostrar (uso `SAMPLED` com essa contagem de amostras): então o resolve da
/// layer consegue ler as amostras.
pub(super) unsafe fn msaa_sampleable(data: &DeviceData, c: &vk::ImageCreateInfo<'_>) -> bool {
    unsafe {
        c.tiling == vk::ImageTiling::OPTIMAL
            && data
                .instance
                .instance
                .get_physical_device_image_format_properties(data.physical_device, c.format, vk::ImageType::TYPE_2D, vk::ImageTiling::OPTIMAL, c.usage | vk::ImageUsageFlags::SAMPLED, c.flags)
                .is_ok_and(|p| p.sample_counts.contains(c.samples))
    }
}

/// O formato tem esta característica com tiling ótimo? (consulta única por formato)
pub(super) unsafe fn format_supports(data: &DeviceData, format: vk::Format, tiling: vk::ImageTiling, feature: vk::FormatFeatureFlags) -> bool {
    if tiling != vk::ImageTiling::OPTIMAL {
        return false;
    }
    let mut cache = data.depth.formats.lock_recover();
    *cache.entry(format.as_raw()).or_insert_with(|| {
        unsafe { data.instance.instance.get_physical_device_format_properties(data.physical_device, format) }.optimal_tiling_features.as_raw() as u64
    }) & u64::from(feature.as_raw())
        != 0
}

pub(super) unsafe extern "system" fn destroy_image(device: vk::Device, image: vk::Image, p_allocator: *const vk::AllocationCallbacks<'_>) {
    unsafe {
        if image == vk::Image::null() {
            return;
        }
        let Some(data) = data_of(device.as_raw()) else {
            if let Some(next) = crate::proc_addr::forward::<vk::PFN_vkDestroyImage>("vkDestroyImage") {
                next(device, image, p_allocator);
            }
            return;
        };
        // Classe destroy: limpeza guardada. Roda mesmo com a profundidade morta: uma cadeia já
        // construída pode ter view desta imagem. O repasse só não acontece onde a limpeza
        // decide vazar de propósito (cadeia aposentada ainda referencia a imagem) ou panica
        // (estado desconhecido) — destruir debaixo da view seria uso após destruição.
        let forward = guarded(|| {
            let tracked = data.depth.forget_image(image.as_raw());
            if tracked {
                // Os efeitos construídos com esta imagem têm uma view dela, e a cópia da hora dos efeitos pode ainda estar na fila da GPU:
                // os dois precisam terminar antes de ela ser destruída.
                if crate::effect::on_depth_image_destroyed(&data, image.as_raw()) == crate::effect::DestroyOutcome::Retired {
                    crate::effect::note_leak(&format!("imagem de profundidade {:#x} ainda referenciada por cadeia aposentada", image.as_raw()));
                    return false;
                }
                // Só agora: o resolve MSAA da hora dos efeitos usa esta view.
                crate::depth::resolve::forget_image(&data, image.as_raw());
            }
            true
        });
        match forward {
            Ok(true) => (data.device.fp_v1_0().destroy_image)(device, image, p_allocator),
            Ok(false) => {}
            Err(()) => {
                data.mark_dead("vkDestroyImage");
                crate::effect::note_leak(&format!("imagem {:#x}: pânico capturado na limpeza do vkDestroyImage", image.as_raw()));
            }
        }
    }
}

pub(super) unsafe extern "system" fn create_image_view(
    device: vk::Device,
    p_create_info: *const vk::ImageViewCreateInfo<'_>,
    p_allocator: *const vk::AllocationCallbacks<'_>,
    p_view: *mut vk::ImageView,
) -> vk::Result {
    unsafe {
        let Some(data) = data_of(device.as_raw()) else {
            // Dispositivo não registrado: repassa ao próximo elo, sem anotar nada.
            if let Some(next) = crate::proc_addr::forward::<vk::PFN_vkCreateImageView>("vkCreateImageView") {
                return next(device, p_create_info, p_allocator, p_view);
            }
            return vk::Result::ERROR_DEVICE_LOST;
        };
        let result = (data.device.fp_v1_0().create_image_view)(device, p_create_info, p_allocator, p_view);
        if result == vk::Result::SUCCESS {
            observe(&data, "vkCreateImageView", || {
                let image = (*p_create_info).image.as_raw();
                let view = (*p_view).as_raw();
                {
                    // Só interessa se a view é de uma imagem transitória (handle reusado troca de lado).
                    let transient_image = data.depth.transient_images.lock_recover().contains(&image);
                    let mut transient_views = data.depth.transient_views.lock_recover();
                    if transient_image {
                        transient_views.insert(view);
                    } else {
                        transient_views.remove(&view);
                    }
                }
                data.depth.all_views.lock_recover().insert(view, (image, (*p_create_info).format.as_raw()));
                if data.depth.images.lock_recover().contains_key(&image) {
                    data.depth.views.lock_recover().insert(view, image);
                } else {
                    data.depth.views.lock_recover().remove(&view);
                }
                if data.depth.is_on() && crate::effect::is_swapchain_image(&data, image) {
                    data.depth.screen.add_view(view);
                } else {
                    data.depth.screen.forget_view(view);
                }
            });
        }
        result
    }
}

pub(super) unsafe extern "system" fn create_framebuffer(
    device: vk::Device,
    p_create_info: *const vk::FramebufferCreateInfo<'_>,
    p_allocator: *const vk::AllocationCallbacks<'_>,
    p_framebuffer: *mut vk::Framebuffer,
) -> vk::Result {
    unsafe {
        let Some(data) = data_of(device.as_raw()) else {
            // Dispositivo não registrado: repassa ao próximo elo, sem anotar nada.
            if let Some(next) = crate::proc_addr::forward::<vk::PFN_vkCreateFramebuffer>("vkCreateFramebuffer") {
                return next(device, p_create_info, p_allocator, p_framebuffer);
            }
            return vk::Result::ERROR_DEVICE_LOST;
        };
        let result = (data.device.fp_v1_0().create_framebuffer)(device, p_create_info, p_allocator, p_framebuffer);
        if result == vk::Result::SUCCESS {
            observe(&data, "vkCreateFramebuffer", || {
                let c = &*p_create_info;
                // Framebuffer sem imagens (imageless) não tem views aqui: as views vêm em cada início de passe.
                if !c.p_attachments.is_null() && c.attachment_count > 0 {
                    let views: Vec<u64> = std::slice::from_raw_parts(c.p_attachments, c.attachment_count as usize).iter().map(|v| v.as_raw()).collect();
                    data.depth.screen.forget_framebuffer((*p_framebuffer).as_raw());
                    data.depth.screen.add_framebuffer((*p_framebuffer).as_raw(), &views);
                    let depth_views = data.depth.views.lock_recover();
                    if views.iter().any(|v| depth_views.contains_key(v)) {
                        drop(depth_views);
                        data.depth.framebuffers.lock_recover().insert((*p_framebuffer).as_raw(), views);
                    } else {
                        drop(depth_views);
                        data.depth.framebuffers.lock_recover().remove(&(*p_framebuffer).as_raw());
                    }
                }
            });
        }
        result
    }
}


/// Os anexos de um render pass (formato/load/store por índice), para o registro do passe.
fn attachments_of<A>(attachments: &[A], get: impl Fn(&A) -> (i32, LoadOp, StoreOp)) -> ([super::ColorAttachment; 8], u8) {
    let mut out = [super::ColorAttachment::default(); 8];
    for (slot, a) in out.iter_mut().zip(attachments.iter()) {
        let (format, load, store) = get(a);
        *slot = super::ColorAttachment { format, load, store, to_screen: false, resolve: false, image: 0 };
    }
    (out, attachments.len().min(8) as u8)
}

pub(super) unsafe extern "system" fn create_render_pass(
    device: vk::Device,
    p_create_info: *const vk::RenderPassCreateInfo<'_>,
    p_allocator: *const vk::AllocationCallbacks<'_>,
    p_render_pass: *mut vk::RenderPass,
) -> vk::Result {
    unsafe {
        let Some(data) = data_of(device.as_raw()) else {
            // Dispositivo não registrado: repassa ao próximo elo, sem anotar nada.
            if let Some(next) = crate::proc_addr::forward::<vk::PFN_vkCreateRenderPass>("vkCreateRenderPass") {
                return next(device, p_create_info, p_allocator, p_render_pass);
            }
            return vk::Result::ERROR_DEVICE_LOST;
        };
        // Teste: guardar a profundidade que o render pass descartaria (cópia dos anexos com o `storeOp` trocado).
        let mut prepared = if data.is_dead() || data.depth.is_dead() {
            None
        } else {
            match guarded(|| {
                let mut attachments_copy: Vec<vk::AttachmentDescription> = Vec::new();
                let patched = *p_create_info;
                if data.depth.force_store && !(*p_create_info).p_attachments.is_null() {
                    attachments_copy = std::slice::from_raw_parts((*p_create_info).p_attachments, (*p_create_info).attachment_count as usize).to_vec();
                    for a in attachments_copy.iter_mut().filter(|a| is_depth_format(a.format) && a.store_op == vk::AttachmentStoreOp::DONT_CARE) {
                        a.store_op = vk::AttachmentStoreOp::STORE;
                    }
                }
                (attachments_copy, patched)
            }) {
                Ok(prepared) => Some(prepared),
                Err(()) => {
                    data.depth.mark_dead("vkCreateRenderPass");
                    None
                }
            }
        };
        if let Some((attachments_copy, patched)) = &mut prepared && !attachments_copy.is_empty() {
            patched.p_attachments = attachments_copy.as_ptr();
        }
        let forward: *const vk::RenderPassCreateInfo<'_> = match &prepared {
            Some((attachments_copy, patched)) if !attachments_copy.is_empty() => patched,
            _ => p_create_info,
        };
        // Store forçado que falha volta ao pedido original (a profundidade pode ficar sem
        // guardar, mas o jogo abre).
        let patched = forward != p_create_info;
        let (result, fell_back) = crate::swapchain::create_with_fallback(patched, |use_patched| {
            (data.device.fp_v1_0().create_render_pass)(device, if use_patched { forward } else { p_create_info }, p_allocator, p_render_pass)
        });
        let forward = if fell_back { p_create_info } else { forward };
        if result == vk::Result::SUCCESS {
            observe(&data, "vkCreateRenderPass (anotando)", || {
            let c = &*forward;
            if !c.p_attachments.is_null() {
                let loads = std::slice::from_raw_parts(c.p_attachments, c.attachment_count as usize).iter().map(|a| load_op(a.load_op)).collect();
                data.depth.screen.add_render_pass((*p_render_pass).as_raw(), loads);
            }
            if !c.p_subpasses.is_null() && !c.p_attachments.is_null() {
                let subpasses = std::slice::from_raw_parts(c.p_subpasses, c.subpass_count as usize);
                let attachments = std::slice::from_raw_parts(c.p_attachments, c.attachment_count as usize);
                let depths: Vec<Option<u32>> = subpasses.iter().map(|s| (!s.p_depth_stencil_attachment.is_null()).then(|| (*s.p_depth_stencil_attachment).attachment).filter(|a| *a != vk::ATTACHMENT_UNUSED)).collect();
                let found = depths.iter().flatten().next().copied();
                let recorded = found.filter(|i| (*i as usize) < attachments.len()).and_then(|index| {
                    let a = &attachments[index as usize];
                    is_depth_format(a.format).then(|| {
                        let (attachments, attachment_count) = attachments_of(attachments, |x| (x.format.as_raw(), load_op(x.load_op), store_op(x.store_op)));
                        RenderPassInfo { depth_attachment: index, depth_subpasses: crate::depth::subpass_mask(depths.iter().map(Option::is_some)), load: load_op(a.load_op), store: store_op(a.store_op), final_layout: a.final_layout.as_raw(), attachments, attachment_count }
                    })
                });
                match recorded {
                    Some(info) => {
                        data.depth.render_passes.lock_recover().insert((*p_render_pass).as_raw(), info);
                    }
                    None => {
                        data.depth.render_passes.lock_recover().remove(&(*p_render_pass).as_raw());
                    }
                }
            }
            });
        }
        result
    }
}

pub(super) unsafe extern "system" fn create_render_pass2(
    device: vk::Device,
    p_create_info: *const vk::RenderPassCreateInfo2<'_>,
    p_allocator: *const vk::AllocationCallbacks<'_>,
    p_render_pass: *mut vk::RenderPass,
) -> vk::Result {
    unsafe {
        let Some(data) = data_of(device.as_raw()) else {
            // Dispositivo não registrado: repassa ao próximo elo, sem anotar nada.
            if let Some(next) = crate::proc_addr::forward::<vk::PFN_vkCreateRenderPass2>("vkCreateRenderPass2") {
                return next(device, p_create_info, p_allocator, p_render_pass);
            }
            return vk::Result::ERROR_DEVICE_LOST;
        };
        let Some(next) = data.depth.next.create_render_pass2 else { return vk::Result::ERROR_EXTENSION_NOT_PRESENT };
        // Teste: guardar a profundidade que o render pass descartaria (cópia dos anexos com o `storeOp` trocado).
        let mut prepared = if data.is_dead() || data.depth.is_dead() {
            None
        } else {
            match guarded(|| {
                let mut attachments_copy: Vec<vk::AttachmentDescription2> = Vec::new();
                let patched = *p_create_info;
                if data.depth.force_store && !(*p_create_info).p_attachments.is_null() {
                    attachments_copy = std::slice::from_raw_parts((*p_create_info).p_attachments, (*p_create_info).attachment_count as usize).to_vec();
                    for a in attachments_copy.iter_mut().filter(|a| is_depth_format(a.format) && a.store_op == vk::AttachmentStoreOp::DONT_CARE) {
                        a.store_op = vk::AttachmentStoreOp::STORE;
                    }
                }
                (attachments_copy, patched)
            }) {
                Ok(prepared) => Some(prepared),
                Err(()) => {
                    data.depth.mark_dead("vkCreateRenderPass2");
                    None
                }
            }
        };
        if let Some((attachments_copy, patched)) = &mut prepared && !attachments_copy.is_empty() {
            patched.p_attachments = attachments_copy.as_ptr();
        }
        let forward: *const vk::RenderPassCreateInfo2<'_> = match &prepared {
            Some((attachments_copy, patched)) if !attachments_copy.is_empty() => patched,
            _ => p_create_info,
        };
        // Store forçado que falha volta ao pedido original (a profundidade pode ficar sem
        // guardar, mas o jogo abre).
        let patched = forward != p_create_info;
        let (result, fell_back) = crate::swapchain::create_with_fallback(patched, |use_patched| {
            next(device, if use_patched { forward } else { p_create_info }, p_allocator, p_render_pass)
        });
        let forward = if fell_back { p_create_info } else { forward };
        if result == vk::Result::SUCCESS {
            observe(&data, "vkCreateRenderPass (anotando)", || {
            let c = &*forward;
            if !c.p_attachments.is_null() {
                let loads = std::slice::from_raw_parts(c.p_attachments, c.attachment_count as usize).iter().map(|a| load_op(a.load_op)).collect();
                data.depth.screen.add_render_pass((*p_render_pass).as_raw(), loads);
            }
            if !c.p_subpasses.is_null() && !c.p_attachments.is_null() {
                let subpasses = std::slice::from_raw_parts(c.p_subpasses, c.subpass_count as usize);
                let attachments = std::slice::from_raw_parts(c.p_attachments, c.attachment_count as usize);
                let depths: Vec<Option<u32>> = subpasses.iter().map(|s| (!s.p_depth_stencil_attachment.is_null()).then(|| (*s.p_depth_stencil_attachment).attachment).filter(|a| *a != vk::ATTACHMENT_UNUSED)).collect();
                let found = depths.iter().flatten().next().copied();
                let recorded = found.filter(|i| (*i as usize) < attachments.len()).and_then(|index| {
                    let a = &attachments[index as usize];
                    is_depth_format(a.format).then(|| {
                        let (attachments, attachment_count) = attachments_of(attachments, |x| (x.format.as_raw(), load_op(x.load_op), store_op(x.store_op)));
                        RenderPassInfo { depth_attachment: index, depth_subpasses: crate::depth::subpass_mask(depths.iter().map(Option::is_some)), load: load_op(a.load_op), store: store_op(a.store_op), final_layout: a.final_layout.as_raw(), attachments, attachment_count }
                    })
                });
                match recorded {
                    Some(info) => {
                        data.depth.render_passes.lock_recover().insert((*p_render_pass).as_raw(), info);
                    }
                    None => {
                        data.depth.render_passes.lock_recover().remove(&(*p_render_pass).as_raw());
                    }
                }
            }
            });
        }
        result
    }
}

pub(super) unsafe extern "system" fn create_graphics_pipelines(
    device: vk::Device,
    cache: vk::PipelineCache,
    count: u32,
    p_create_infos: *const vk::GraphicsPipelineCreateInfo<'_>,
    p_allocator: *const vk::AllocationCallbacks<'_>,
    p_pipelines: *mut vk::Pipeline,
) -> vk::Result {
    unsafe {
        let Some(data) = data_of(device.as_raw()) else {
            // Dispositivo não registrado: repassa ao próximo elo, sem anotar nada.
            if let Some(next) = crate::proc_addr::forward::<vk::PFN_vkCreateGraphicsPipelines>("vkCreateGraphicsPipelines") {
                return next(device, cache, count, p_create_infos, p_allocator, p_pipelines);
            }
            return vk::Result::ERROR_DEVICE_LOST;
        };
        let result = (data.device.fp_v1_0().create_graphics_pipelines)(device, cache, count, p_create_infos, p_allocator, p_pipelines);
        // Com sucesso parcial os handles inválidos são nulos; só anota os que existem.
        if result == vk::Result::SUCCESS && !p_create_infos.is_null() {
            observe(&data, "vkCreateGraphicsPipelines", || {
            let infos = std::slice::from_raw_parts(p_create_infos, count as usize);
            let pipelines = std::slice::from_raw_parts(p_pipelines, count as usize);
            // Sem render pass (dynamic rendering) não se sabe daqui: vale a regra geral. As travas não se aninham.
            let may_use_depth: Vec<bool> = {
                let passes = data.depth.render_passes.lock_recover();
                infos.iter().map(|info| info.render_pass == vk::RenderPass::null() || passes.get(&info.render_pass.as_raw()).is_some_and(|pass| pass.has_depth_in(info.subpass))).collect()
            };
            let mut map = data.depth.pipelines.write_recover();
            for ((info, pipeline), may_use_depth) in infos.iter().zip(pipelines).zip(may_use_depth) {
                let known = pipeline_info(info, may_use_depth);
                if known.compare != Compare::Unknown || known.viewport.is_some() || known.dynamic_viewport || known.front.is_some() || known.cull.is_some() {
                    map.insert(pipeline.as_raw(), known);
                } else {
                    map.remove(&pipeline.as_raw());
                }
            }
            });
        }
        result
    }
}

/// O pedido descreve o pipeline inteiro? Um que é biblioteca, ou que junta bibliotecas, deixa de fora partes que não são dele.
///
/// # Safety
/// `info.p_next` é nulo ou o começo de uma cadeia de estruturas Vulkan válida.
unsafe fn describes_everything(info: &vk::GraphicsPipelineCreateInfo<'_>) -> bool {
    let mut is_library = info.flags.contains(vk::PipelineCreateFlags::LIBRARY_KHR);
    let mut next = info.p_next as *const vk::BaseInStructure<'_>;
    while !next.is_null() {
        unsafe {
            match (*next).s_type {
                vk::StructureType::PIPELINE_LIBRARY_CREATE_INFO_KHR if (*(next as *const vk::PipelineLibraryCreateInfoKHR<'_>)).library_count > 0 => return false,
                // Presentes, estas flags valem no lugar das do pedido.
                vk::StructureType::PIPELINE_CREATE_FLAGS_2_CREATE_INFO_KHR => {
                    is_library = (*(next as *const vk::PipelineCreateFlags2CreateInfoKHR<'_>)).flags.contains(vk::PipelineCreateFlags2KHR::LIBRARY);
                }
                _ => {}
            }
            next = (*next).p_next;
        }
    }
    !is_library
}

/// O que a observação tira do pedido de criação de um pipeline.
///
/// O Vulkan manda IGNORAR `pViewportState` e `pDepthStencilState` com a rasterização desligada, e `pDepthStencilState` também quando o render
/// pass não tem profundidade (`may_use_depth` falso). Ignorado quer dizer que o ponteiro pode ser lixo: lê-lo derrubaria um jogo que está certo.
///
/// # Safety
/// `info` é um pedido válido pela especificação.
unsafe fn pipeline_info(info: &vk::GraphicsPipelineCreateInfo<'_>, may_use_depth: bool) -> super::PipelineInfo {
    unsafe {
        let dynamic_states: &[vk::DynamicState] = if info.p_dynamic_state.is_null() {
            &[]
        } else {
            let d = &*info.p_dynamic_state;
            if d.p_dynamic_states.is_null() { &[] } else { std::slice::from_raw_parts(d.p_dynamic_states, d.dynamic_state_count as usize) }
        };
        let dynamic = |state| dynamic_states.contains(&state);
        let whole = describes_everything(info);
        let raster = (whole && !info.p_rasterization_state.is_null()).then(|| &*info.p_rasterization_state);
        // Nulo só com tudo da rasterização dinâmico: aí ela pode estar ligada, e os outros estados têm de ser válidos.
        let readable = whole && raster.is_none_or(|r| r.rasterizer_discard_enable == vk::FALSE || dynamic(vk::DynamicState::RASTERIZER_DISCARD_ENABLE));
        let compare = if !readable || !may_use_depth || info.p_depth_stencil_state.is_null() {
            Compare::Unknown
        } else {
            let ds = &*info.p_depth_stencil_state;
            if ds.depth_test_enable == vk::FALSE || dynamic(vk::DynamicState::DEPTH_COMPARE_OP) { Compare::Unknown } else { compare_of(ds.depth_compare_op) }
        };
        // Viewport fixo do pipeline (`pViewportState`), salvo se é estado dinâmico: aí quem
        // manda é o `vkCmdSetViewport` do command buffer.
        let dynamic_viewport = dynamic(vk::DynamicState::VIEWPORT) || dynamic(vk::DynamicState::VIEWPORT_WITH_COUNT);
        let viewport = if !readable || dynamic_viewport || info.p_viewport_state.is_null() {
            None
        } else {
            let v = &*info.p_viewport_state;
            (!v.p_viewports.is_null() && v.viewport_count > 0).then(|| {
                let vp = *v.p_viewports;
                super::ViewportInfo { x: vp.x, y: vp.y, width: vp.width, height: vp.height, source: crate::depth::observe::ViewportSource::Pipeline, changes: 0 }
            })
        };
        // A face da frente e o descarte, quando são fixos: os dinâmicos vêm do command buffer.
        let front = raster.filter(|_| !dynamic(vk::DynamicState::FRONT_FACE)).map(|r| r.front_face.as_raw());
        let cull = raster.filter(|_| !dynamic(vk::DynamicState::CULL_MODE)).map(|r| r.cull_mode.as_raw());
        super::PipelineInfo { compare, viewport, dynamic_viewport, front, cull }
    }
}

// --- Destruições e ciclo de vida dos command buffers: sem estes ganchos os mapas acima só
// cresciam, e um handle reusado pelo driver herdava o registro do objeto morto. A limpeza é
// feita antes de repassar (o objeto ainda é o que o registro descreve), dentro do guard de
// observação: pânico nela mata só a observação, e o repasse ao próximo elo sempre acontece.

pub(super) unsafe extern "system" fn destroy_image_view(device: vk::Device, view: vk::ImageView, p_allocator: *const vk::AllocationCallbacks<'_>) {
    unsafe {
        let Some(data) = data_of(device.as_raw()) else {
            if let Some(next) = crate::proc_addr::forward::<vk::PFN_vkDestroyImageView>("vkDestroyImageView") {
                next(device, view, p_allocator);
            }
            return;
        };
        observe(&data, "vkDestroyImageView", || data.depth.forget_view(view.as_raw()));
        (data.device.fp_v1_0().destroy_image_view)(device, view, p_allocator);
    }
}

pub(super) unsafe extern "system" fn destroy_framebuffer(device: vk::Device, framebuffer: vk::Framebuffer, p_allocator: *const vk::AllocationCallbacks<'_>) {
    unsafe {
        let Some(data) = data_of(device.as_raw()) else {
            if let Some(next) = crate::proc_addr::forward::<vk::PFN_vkDestroyFramebuffer>("vkDestroyFramebuffer") {
                next(device, framebuffer, p_allocator);
            }
            return;
        };
        observe(&data, "vkDestroyFramebuffer", || data.depth.forget_framebuffer(framebuffer.as_raw()));
        (data.device.fp_v1_0().destroy_framebuffer)(device, framebuffer, p_allocator);
    }
}

pub(super) unsafe extern "system" fn destroy_render_pass(device: vk::Device, render_pass: vk::RenderPass, p_allocator: *const vk::AllocationCallbacks<'_>) {
    unsafe {
        let Some(data) = data_of(device.as_raw()) else {
            if let Some(next) = crate::proc_addr::forward::<vk::PFN_vkDestroyRenderPass>("vkDestroyRenderPass") {
                next(device, render_pass, p_allocator);
            }
            return;
        };
        observe(&data, "vkDestroyRenderPass", || data.depth.forget_render_pass(render_pass.as_raw()));
        (data.device.fp_v1_0().destroy_render_pass)(device, render_pass, p_allocator);
    }
}

pub(super) unsafe extern "system" fn destroy_pipeline(device: vk::Device, pipeline: vk::Pipeline, p_allocator: *const vk::AllocationCallbacks<'_>) {
    unsafe {
        let Some(data) = data_of(device.as_raw()) else {
            if let Some(next) = crate::proc_addr::forward::<vk::PFN_vkDestroyPipeline>("vkDestroyPipeline") {
                next(device, pipeline, p_allocator);
            }
            return;
        };
        observe(&data, "vkDestroyPipeline", || data.depth.forget_pipeline(pipeline.as_raw()));
        (data.device.fp_v1_0().destroy_pipeline)(device, pipeline, p_allocator);
    }
}

pub(super) unsafe extern "system" fn create_command_pool(
    device: vk::Device,
    p_create_info: *const vk::CommandPoolCreateInfo<'_>,
    p_allocator: *const vk::AllocationCallbacks<'_>,
    p_pool: *mut vk::CommandPool,
) -> vk::Result {
    unsafe {
        let Some(data) = data_of(device.as_raw()) else {
            // Dispositivo não registrado: repassa ao próximo elo, sem anotar nada.
            if let Some(next) = crate::proc_addr::forward::<vk::PFN_vkCreateCommandPool>("vkCreateCommandPool") {
                return next(device, p_create_info, p_allocator, p_pool);
            }
            return vk::Result::ERROR_DEVICE_LOST;
        };
        let result = (data.device.fp_v1_0().create_command_pool)(device, p_create_info, p_allocator, p_pool);
        if result == vk::Result::SUCCESS {
            observe(&data, "vkCreateCommandPool", || {
                // Pool novo num handle reusado não herda os command buffers do pool morto.
                data.depth.forget_command_pool((*p_pool).as_raw());
                data.depth.command_pools.track_pool((*p_pool).as_raw());
            });
        }
        result
    }
}

pub(super) unsafe extern "system" fn destroy_command_pool(device: vk::Device, pool: vk::CommandPool, p_allocator: *const vk::AllocationCallbacks<'_>) {
    unsafe {
        let Some(data) = data_of(device.as_raw()) else {
            if let Some(next) = crate::proc_addr::forward::<vk::PFN_vkDestroyCommandPool>("vkDestroyCommandPool") {
                next(device, pool, p_allocator);
            }
            return;
        };
        observe(&data, "vkDestroyCommandPool", || data.depth.forget_command_pool(pool.as_raw()));
        (data.device.fp_v1_0().destroy_command_pool)(device, pool, p_allocator);
    }
}

pub(super) unsafe extern "system" fn reset_command_pool(device: vk::Device, pool: vk::CommandPool, flags: vk::CommandPoolResetFlags) -> vk::Result {
    unsafe {
        let Some(data) = data_of(device.as_raw()) else {
            // Dispositivo não registrado: repassa ao próximo elo, sem anotar nada.
            if let Some(next) = crate::proc_addr::forward::<vk::PFN_vkResetCommandPool>("vkResetCommandPool") {
                return next(device, pool, flags);
            }
            return vk::Result::ERROR_DEVICE_LOST;
        };
        let result = (data.device.fp_v1_0().reset_command_pool)(device, pool, flags);
        // Mesmo se o reset falhar, a gravação anterior não é mais confiável.
        observe(&data, "vkResetCommandPool", || data.depth.reset_command_pool(pool.as_raw()));
        result
    }
}

pub(super) unsafe extern "system" fn allocate_command_buffers(
    device: vk::Device,
    p_allocate_info: *const vk::CommandBufferAllocateInfo<'_>,
    p_command_buffers: *mut vk::CommandBuffer,
) -> vk::Result {
    unsafe {
        let Some(data) = data_of(device.as_raw()) else {
            // Dispositivo não registrado: repassa ao próximo elo, sem anotar nada.
            if let Some(next) = crate::proc_addr::forward::<vk::PFN_vkAllocateCommandBuffers>("vkAllocateCommandBuffers") {
                return next(device, p_allocate_info, p_command_buffers);
            }
            return vk::Result::ERROR_DEVICE_LOST;
        };
        let result = (data.device.fp_v1_0().allocate_command_buffers)(device, p_allocate_info, p_command_buffers);
        if result == vk::Result::SUCCESS && !p_allocate_info.is_null() && !p_command_buffers.is_null() {
            observe(&data, "vkAllocateCommandBuffers", || {
                let info = &*p_allocate_info;
                let buffers: Vec<u64> = std::slice::from_raw_parts(p_command_buffers, info.command_buffer_count as usize).iter().map(|b| b.as_raw()).collect();
                for &cmd in &buffers {
                    data.depth.forget_command_buffer(cmd);
                }
                data.depth.command_pools.track_buffers(info.command_pool.as_raw(), &buffers);
            });
        }
        result
    }
}

pub(super) unsafe extern "system" fn free_command_buffers(device: vk::Device, pool: vk::CommandPool, count: u32, p_command_buffers: *const vk::CommandBuffer) {
    unsafe {
        let Some(data) = data_of(device.as_raw()) else {
            if let Some(next) = crate::proc_addr::forward::<vk::PFN_vkFreeCommandBuffers>("vkFreeCommandBuffers") {
                next(device, pool, count, p_command_buffers);
            }
            return;
        };
        if !p_command_buffers.is_null() {
            observe(&data, "vkFreeCommandBuffers", || {
                let buffers: Vec<u64> = std::slice::from_raw_parts(p_command_buffers, count as usize).iter().map(|b| b.as_raw()).collect();
                data.depth.forget_command_buffers(pool.as_raw(), &buffers);
            });
        }
        (data.device.fp_v1_0().free_command_buffers)(device, pool, count, p_command_buffers);
    }
}

pub(super) unsafe extern "system" fn reset_command_buffer(cmd: vk::CommandBuffer, flags: vk::CommandBufferResetFlags) -> vk::Result {
    unsafe {
        let Some(data) = data_of(cmd.as_raw()) else {
            // Dispositivo não registrado: repassa ao próximo elo, sem anotar nada.
            if let Some(next) = crate::proc_addr::forward::<vk::PFN_vkResetCommandBuffer>("vkResetCommandBuffer") {
                return next(cmd, flags);
            }
            return vk::Result::ERROR_DEVICE_LOST;
        };
        let result = (data.device.fp_v1_0().reset_command_buffer)(cmd, flags);
        observe(&data, "vkResetCommandBuffer", || data.depth.forget_command_buffer(cmd.as_raw()));
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn depth_state() -> vk::PipelineDepthStencilStateCreateInfo<'static> {
        vk::PipelineDepthStencilStateCreateInfo::default().depth_test_enable(true).depth_compare_op(vk::CompareOp::GREATER)
    }

    #[test]
    fn a_whole_pipeline_gives_its_comparison_and_viewport() {
        let viewports = [vk::Viewport { width: 640.0, height: 360.0, ..Default::default() }];
        let (raster, depth, viewport) = (vk::PipelineRasterizationStateCreateInfo::default(), depth_state(), vk::PipelineViewportStateCreateInfo::default().viewports(&viewports));
        let info = vk::GraphicsPipelineCreateInfo::default().rasterization_state(&raster).depth_stencil_state(&depth).viewport_state(&viewport);
        let known = unsafe { pipeline_info(&info, true) };
        assert_eq!((known.compare, known.viewport.map(|v| (v.width, v.height)), known.dynamic_viewport), (Compare::Greater, Some((640.0, 360.0)), false));
        let known_faces = |info: &vk::GraphicsPipelineCreateInfo<'_>| {
            let known = unsafe { pipeline_info(info, true) };
            (known.front, known.cull)
        };
        let faces = vk::PipelineRasterizationStateCreateInfo::default().front_face(vk::FrontFace::CLOCKWISE).cull_mode(vk::CullModeFlags::BACK);
        let faced = info.rasterization_state(&faces);
        assert_eq!(known_faces(&faced), (Some(vk::FrontFace::CLOCKWISE.as_raw()), Some(vk::CullModeFlags::BACK.as_raw())));
        let face_states = [vk::DynamicState::FRONT_FACE, vk::DynamicState::CULL_MODE];
        let dynamic_faces = vk::PipelineDynamicStateCreateInfo::default().dynamic_states(&face_states);
        assert_eq!(known_faces(&faced.dynamic_state(&dynamic_faces)), (None, None));
        // Num render pass sem profundidade a comparação não diz nada.
        assert_eq!(unsafe { pipeline_info(&info, false) }.compare, Compare::Unknown);
        let states = [vk::DynamicState::VIEWPORT, vk::DynamicState::DEPTH_COMPARE_OP];
        let dynamic = vk::PipelineDynamicStateCreateInfo::default().dynamic_states(&states);
        let known = unsafe { pipeline_info(&info.dynamic_state(&dynamic), true) };
        assert_eq!((known.compare, known.viewport.is_none(), known.dynamic_viewport), (Compare::Unknown, true, true));
    }

    /// Os ponteiros que a especificação manda ignorar podem ser lixo. Aqui são, e lê-los derruba o teste.
    #[test]
    fn states_that_vulkan_ignores_are_never_read() {
        let raster = vk::PipelineRasterizationStateCreateInfo::default().rasterizer_discard_enable(true);
        let depth = depth_state();
        let mut wild = vk::GraphicsPipelineCreateInfo::default().rasterization_state(&raster);
        wild.p_viewport_state = std::ptr::without_provenance(0x10);
        wild.p_depth_stencil_state = std::ptr::without_provenance(0x10);
        let nothing = |info: &vk::GraphicsPipelineCreateInfo<'_>, may_use_depth| {
            let known = unsafe { pipeline_info(info, may_use_depth) };
            assert_eq!((known.compare, known.viewport.is_none(), known.dynamic_viewport), (Compare::Unknown, true, false));
        };
        nothing(&wild, true);

        // Rasteriza, mas o render pass não tem profundidade.
        let raster = vk::PipelineRasterizationStateCreateInfo::default();
        let mut no_depth = vk::GraphicsPipelineCreateInfo::default().rasterization_state(&raster);
        no_depth.p_depth_stencil_state = std::ptr::without_provenance(0x10);
        nothing(&no_depth, false);

        // Uma biblioteca de pipeline, e um pipeline que junta bibliotecas: nem o estado de rasterização é deles.
        let nothing = |info: &vk::GraphicsPipelineCreateInfo<'_>, may_use_depth| {
            nothing(info, may_use_depth);
            let known = unsafe { pipeline_info(info, may_use_depth) };
            assert_eq!((known.front, known.cull), (None, None));
        };
        let mut library = wild.flags(vk::PipelineCreateFlags::LIBRARY_KHR);
        library.p_rasterization_state = std::ptr::without_provenance(0x10);
        nothing(&library, true);
        let mut flags2 = vk::PipelineCreateFlags2CreateInfoKHR::default().flags(vk::PipelineCreateFlags2KHR::LIBRARY);
        nothing(&library.flags(vk::PipelineCreateFlags::empty()).push_next(&mut flags2), true);
        let parts = [vk::Pipeline::from_raw(7)];
        let mut linked_info = vk::PipelineLibraryCreateInfoKHR::default().libraries(&parts);
        let mut linked = library.flags(vk::PipelineCreateFlags::empty()).push_next(&mut linked_info);
        linked.p_depth_stencil_state = std::ptr::from_ref(&depth);
        nothing(&linked, true);
    }
}
