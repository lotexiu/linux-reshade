//! Os passes de renderização: o começo e o fim de cada um (clássicos e dinâmicos), de onde saem os registros que a observação usa.

use super::*;

pub(super) unsafe extern "system" fn begin_command_buffer(cmd: vk::CommandBuffer, p_begin_info: *const vk::CommandBufferBeginInfo<'_>) -> vk::Result {
    unsafe {

        let Some(data) = data_of(cmd.as_raw()) else {
            if let Some(next) = crate::proc_addr::forward::<vk::PFN_vkBeginCommandBuffer>("vkBeginCommandBuffer") {
                return next(cmd, p_begin_info);
            }
            return vk::Result::ERROR_DEVICE_LOST;
        };
        observe(&data, "vkBeginCommandBuffer", || {
            if data.depth.is_on() {
                data.depth.cmds.lock(cmd.as_raw()).insert(cmd.as_raw(), CmdState::default());
            }
        });
        (data.device.fp_v1_0().begin_command_buffer)(cmd, p_begin_info)
    }
}

/// Começa o registro de um passe com profundidade, se o render pass tem uma.
pub(super) fn start_pass(data: &DeviceData, cmd: vk::CommandBuffer, render_pass: vk::RenderPass, views: Option<Vec<u64>>, framebuffer: vk::Framebuffer, area: vk::Rect2D, clear_depth: impl Fn(u32) -> Option<f32>) {
    let rp = data.depth.render_passes.lock_recover().get(&render_pass.as_raw()).copied();
    let Some(rp) = rp else { return };
    let views = views.or_else(|| data.depth.framebuffers.lock_recover().get(&framebuffer.as_raw()).cloned());
    let Some(view) = views.as_ref().and_then(|v| v.get(rp.depth_attachment as usize).copied()) else { return };
    let Some(image) = data.depth.views.lock_recover().get(&view).copied() else { return };
    // Anexos de cor do render pass (todos menos o de profundidade), com a tela marcada pela view.
    let mut colors = [super::ColorAttachment::default(); 4];
    let mut color_count = 0u8;
    let mut truncated = false;
    for (i, a) in rp.attachments.iter().take(rp.attachment_count as usize).enumerate() {
        if i as u32 == rp.depth_attachment {
            continue;
        }
        if color_count as usize >= colors.len() {
            truncated = true;
            break;
        }
        let mut color = *a;
        if let Some(view) = views.as_ref().and_then(|v| v.get(i)) {
            color.to_screen = data.depth.screen.is_view(*view);
            color.image = data.depth.all_views.lock_recover().get(view).map_or(0, |(image, _)| *image);
        }
        colors[color_count as usize] = color;
        color_count += 1;
    }
    let record = PassRecord {
        image,
        load: rp.load,
        store: rp.store,
        clear_depth: if rp.load == LoadOp::Clear { clear_depth(rp.depth_attachment) } else { None },
        area: (area.extent.width, area.extent.height),
        area_offset: (area.offset.x, area.offset.y),
        end_layout: rp.final_layout,
        colors,
        color_count,
        colors_truncated: truncated,
        ..PassRecord::default()
    };
    if let Some(state) = data.depth.cmds.lock(cmd.as_raw()).get_mut(&cmd.as_raw()) {
        let mut record = record;
        if let Some(vp) = state.viewport {
            record.viewport = vp;
        }
        // Limpeza clássica por `loadOp` é evento certo (D9), não só inferência do passe.
        if matches!(record.load, LoadOp::Clear | LoadOp::DontCare | LoadOp::None) && state.clears.len() < 256 {
            state.push_clear(crate::depth::observe::ClearRecord {
                image,
                kind: if record.load == LoadOp::Clear { crate::depth::observe::ClearKind::LoadClear } else { crate::depth::observe::ClearKind::Restart },
                depth: true,
                stencil: true,
                rect: (area.offset.x, area.offset.y, area.extent.width, area.extent.height),
                partial: area.offset.x != 0 || area.offset.y != 0,
                splittable: true,
                ..Default::default()
            });
        }
        state.current = Some(record);
    }
}

/// As views dos anexos dadas no início do passe (framebuffer sem imagens), se houver.
pub(super) unsafe fn imageless_views(mut next: *const std::ffi::c_void) -> Option<Vec<u64>> {
    unsafe {
        while !next.is_null() {
            let base = &*(next as *const vk::BaseInStructure<'_>);
            if base.s_type == vk::StructureType::RENDER_PASS_ATTACHMENT_BEGIN_INFO {
                let info = &*(next as *const vk::RenderPassAttachmentBeginInfo<'_>);
                if info.p_attachments.is_null() {
                    return None;
                }
                return Some(std::slice::from_raw_parts(info.p_attachments, info.attachment_count as usize).iter().map(|v| v.as_raw()).collect());
            }
            next = base.p_next as *const std::ffi::c_void;
        }
        None
    }
}

pub(super) unsafe fn on_begin_render_pass(data: &DeviceData, cmd: vk::CommandBuffer, begin: *const vk::RenderPassBeginInfo<'_>) {
    unsafe {
        if !data.depth.is_on() || begin.is_null() {
            return;
        }
        let b = &*begin;
        let clears: &[vk::ClearValue] = if b.p_clear_values.is_null() { &[] } else { std::slice::from_raw_parts(b.p_clear_values, b.clear_value_count as usize) };
        let views = imageless_views(b.p_next);
        if let Some(pass) = data.depth.screen.begin_pass(b.render_pass.as_raw(), b.framebuffer.as_raw(), views.clone())
            && let Some(state) = data.depth.cmds.lock(cmd.as_raw()).get_mut(&cmd.as_raw())
        {
            state.screen_current = Some(pass);
        }
        start_pass(data, cmd, b.render_pass, views, b.framebuffer, b.render_area, |i| clears.get(i as usize).map(|c| c.depth_stencil.depth));
    }
}

pub(super) unsafe extern "system" fn cmd_begin_render_pass(cmd: vk::CommandBuffer, p_begin: *const vk::RenderPassBeginInfo<'_>, contents: vk::SubpassContents) {
    unsafe {

        let Some(data) = data_of(cmd.as_raw()) else {
            // Command buffer de dispositivo não registrado: grava pelo próximo elo, sem anotar.
            if let Some(next) = crate::proc_addr::forward::<vk::PFN_vkCmdBeginRenderPass>("vkCmdBeginRenderPass") {
                next(cmd, p_begin, contents);
            }
            return;
        };
        observe(&data, "vkCmdBeginRenderPass", || on_begin_render_pass(&data, cmd, p_begin));
        (data.device.fp_v1_0().cmd_begin_render_pass)(cmd, p_begin, contents);
    }
}

pub(super) unsafe extern "system" fn cmd_begin_render_pass2(cmd: vk::CommandBuffer, p_begin: *const vk::RenderPassBeginInfo<'_>, p_subpass: *const vk::SubpassBeginInfo<'_>) {
    unsafe {
        let Some(data) = data_of(cmd.as_raw()) else {
            // Command buffer de dispositivo não registrado: grava pelo próximo elo, sem anotar.
            if let Some(next) = crate::proc_addr::forward::<vk::PFN_vkCmdBeginRenderPass2>("vkCmdBeginRenderPass2") {
                next(cmd, p_begin, p_subpass);
            }
            return;
        };
        let Some(next) = data.depth.next.cmd_begin_render_pass2 else { return };
        observe(&data, "vkCmdBeginRenderPass2", || on_begin_render_pass(&data, cmd, p_begin));
        next(cmd, p_begin, p_subpass);
    }
}

/// Fecha o passe que estava sendo gravado e o guarda no command buffer.
pub(super) fn finish_pass(data: &DeviceData, cmd: vk::CommandBuffer) -> Option<PassRecord> {
    if !data.depth.is_on() {
        return None;
    }
    let mut cmds = data.depth.cmds.lock(cmd.as_raw());
    let state = cmds.get_mut(&cmd.as_raw())?;
    if let Some(screen) = state.screen_current.take() {
        state.screen_passes.push(screen);
    }
    state.rendering = None;
    let mut pass = state.current.take()?;
    state.seq += 1;
    pass.seq = state.seq;
    if pass.end_layout != 0 {
        state.layouts.push((pass.image, pass.end_layout));
    }
    state.passes.push(pass);
    Some(pass)
}

/// Depois do fim de um passe da profundidade em observação: se é o passe pedido, grava a foto da profundidade aqui.
pub(super) unsafe fn after_pass(data: &DeviceData, cmd: vk::CommandBuffer, pass: Option<PassRecord>) {
    let Some(pass) = pass else { return };
    let wanted = data.depth.snapshot_pass.load(Ordering::Relaxed);
    if wanted == 0 || pass.image != data.depth.watched_image.load(Ordering::Relaxed) || pass.end_layout == 0 {
        return;
    }
    // O passe de número `wanted` (de 1) da imagem neste quadro, na ordem de gravação; `ALL_PASSES`: depois de todos (o resultado é o
    // do último), para uma imagem MSAA, cujo resolve não pode esperar saber qual é o último passe.
    let counted = data.depth.pass_counter.fetch_add(1, Ordering::Relaxed) + 1;
    if wanted != ALL_PASSES && counted != wanted {
        return;
    }
    unsafe { snapshot_now(data, cmd, pass.image, vk::ImageLayout::from_raw(pass.end_layout)) };
}

pub(super) unsafe extern "system" fn cmd_end_render_pass(cmd: vk::CommandBuffer) {
    unsafe {

        let Some(data) = data_of(cmd.as_raw()) else {
            // Command buffer de dispositivo não registrado: grava pelo próximo elo, sem anotar.
            if let Some(next) = crate::proc_addr::forward::<vk::PFN_vkCmdEndRenderPass>("vkCmdEndRenderPass") {
                next(cmd);
            }
            return;
        };
        let finished = match guarded(|| finish_pass(&data, cmd)) {
            Ok(finished) => finished,
            Err(()) => {
                data.depth.mark_dead("vkCmdEndRenderPass");
                None
            }
        };
        (data.device.fp_v1_0().cmd_end_render_pass)(cmd);
        observe(&data, "vkCmdEndRenderPass (foto)", || after_pass(&data, cmd, finished));
    }
}

pub(super) unsafe extern "system" fn cmd_end_render_pass2(cmd: vk::CommandBuffer, p_end: *const vk::SubpassEndInfo<'_>) {
    unsafe {
        let Some(data) = data_of(cmd.as_raw()) else {
            // Command buffer de dispositivo não registrado: grava pelo próximo elo, sem anotar.
            if let Some(next) = crate::proc_addr::forward::<vk::PFN_vkCmdEndRenderPass2>("vkCmdEndRenderPass2") {
                next(cmd, p_end);
            }
            return;
        };
        let Some(next) = data.depth.next.cmd_end_render_pass2 else { return };
        let finished = match guarded(|| finish_pass(&data, cmd)) {
            Ok(finished) => finished,
            Err(()) => {
                data.depth.mark_dead("vkCmdEndRenderPass2");
                None
            }
        };
        next(cmd, p_end);
        observe(&data, "vkCmdEndRenderPass2 (foto)", || after_pass(&data, cmd, finished));
    }
}

pub(super) unsafe extern "system" fn cmd_begin_rendering(cmd: vk::CommandBuffer, p_info: *const vk::RenderingInfo<'_>) {
    unsafe {
        let Some(data) = data_of(cmd.as_raw()) else {
            // Command buffer de dispositivo não registrado: grava pelo próximo elo, sem anotar.
            if let Some(next) = crate::proc_addr::forward::<vk::PFN_vkCmdBeginRendering>("vkCmdBeginRendering") {
                next(cmd, p_info);
            }
            return;
        };
        let Some(next) = data.depth.next.cmd_begin_rendering else { return };
        // O que o passe novo vai passar adiante (corrigido, se for o caso: ver `fixed` abaixo).
        let mut fixed_colors: Vec<vk::RenderingAttachmentInfo<'_>> = Vec::new();
        let mut fixed: Option<(vk::RenderingAttachmentInfo<'_>, Option<vk::RenderingAttachmentInfo<'_>>)> = None;
        let mut fixed_info = vk::RenderingInfo::default();
        let mut p_info = p_info;
        // Se a observação panicar no meio, o repasse usa o `p_info` que houver (original ou já
        // corrigido para guardar a profundidade — os dois são válidos para o jogo).
        observe(&data, "vkCmdBeginRendering", || {
        if data.depth.is_on() && !p_info.is_null() {
            let info = &*p_info;
            if let Some(state) = data.depth.cmds.lock(cmd.as_raw()).get_mut(&cmd.as_raw()) {
                state.open_scopes = 0;
            }
            if !info.p_color_attachments.is_null() {
                let colors = std::slice::from_raw_parts(info.p_color_attachments, info.color_attachment_count as usize);
                if let Some(a) = colors.iter().find(|a| data.depth.screen.is_view(a.image_view.as_raw()))
                    && let Some(state) = data.depth.cmds.lock(cmd.as_raw()).get_mut(&cmd.as_raw())
                {
                    state.screen_current = Some(crate::depth::screen::ScreenPass { kind: crate::depth::screen::Kind::Pass, load: load_op(a.load_op), draws: 0 });
                }
            }
            if !info.p_depth_attachment.is_null() {
                let a = &*info.p_depth_attachment;
                let image = data.depth.views.lock_recover().get(&a.image_view.as_raw()).copied();
                if let Some(image) = image {
                    // Partir este passe numa limpeza (ver `split_rendering`) fecha a primeira metade com o `storeOp` do
                    // jogo e reabre a segunda com `LOAD` em todos os anexos: com `DONT_CARE`/`NONE` o conteúdo (cor,
                    // profundidade e estêncil) ficaria indefinido e a segunda metade leria lixo. No passe da imagem
                    // observada, quando a partição pode acontecer, todos os anexos passam a guardar. O custo, em GPU de
                    // tile, é escrever e reler os anexos de cor no meio do passe (e guardá-los no fim); em GPU de
                    // desktop o conteúdo já mora na memória e o custo é pequeno. Só vale a pena onde a partição é
                    // alcançável: a cor MSAA, a mais cara de guardar, não é forçada onde o resolve não pode ir no meio
                    // do passe (`resolve::fits_game_commands`). Se o passe não pode ser partido por outro motivo
                    // (`pNext`, anexo transitório, suspender/retomar: ver `split_blocked`), forçar não adianta e nada
                    // muda. `lrctl depth policy split=off` desliga a partição e o custo.
                    let may_split = image == data.depth.watched_image.load(Ordering::Relaxed)
                        && data.depth.snapshot_on()
                        && (data.depth.split_on() || data.depth.pick.lock_recover().clear.is_some());
                    if may_split && rendering_blocked(&data, info).is_none_or(|reason| reason == STORE_BLOCKED) {
                        let copy_fits = crate::depth::resolve::fits_game_commands(&data) || data.depth.images.lock_recover().get(&image).is_some_and(|i| i.samples <= 1);
                        let keeps = |a: &vk::RenderingAttachmentInfo<'_>| a.image_view.as_raw() == 0 || a.store_op == vk::AttachmentStoreOp::STORE;
                        let stencil_a = (!info.p_stencil_attachment.is_null()).then(|| *info.p_stencil_attachment);
                        if copy_fits && !info.p_color_attachments.is_null() {
                            let colors = std::slice::from_raw_parts(info.p_color_attachments, info.color_attachment_count as usize);
                            if colors.iter().any(|c| !keeps(c)) {
                                fixed_colors = colors
                                    .iter()
                                    .map(|c| {
                                        let mut c = *c;
                                        if c.image_view.as_raw() != 0 {
                                            c.store_op = vk::AttachmentStoreOp::STORE;
                                        }
                                        c
                                    })
                                    .collect();
                            }
                        }
                        if !keeps(a) || stencil_a.is_some_and(|s| !keeps(&s)) {
                            let mut d = *a;
                            d.store_op = vk::AttachmentStoreOp::STORE;
                            let s = stencil_a.map(|mut s| {
                                if s.image_view.as_raw() != 0 {
                                    s.store_op = vk::AttachmentStoreOp::STORE;
                                }
                                s
                            });
                            fixed = Some((d, s));
                        }
                    }
                    if fixed.is_some() || !fixed_colors.is_empty() {
                        fixed_info = *info;
                        if !fixed_colors.is_empty() {
                            fixed_info.p_color_attachments = fixed_colors.as_ptr();
                        }
                        if let Some((d, s)) = &fixed {
                            fixed_info.p_depth_attachment = d;
                            if let Some(s) = s {
                                fixed_info.p_stencil_attachment = s;
                            }
                        }
                        p_info = &fixed_info;
                    }
                    let info = &*p_info;
                    let a = &*info.p_depth_attachment;
                    let load = load_op(a.load_op);
                    // Anexos de cor do passe dinâmico: formato pela view, tela pela view do swapchain,
                    // resolve quando o anexo declara imagem de resolve.
                    let mut colors = [super::ColorAttachment::default(); 4];
                    let mut color_count = 0u8;
                    let mut truncated = false;
                    if !info.p_color_attachments.is_null() {
                        for c in std::slice::from_raw_parts(info.p_color_attachments, info.color_attachment_count as usize) {
                            if c.image_view.as_raw() == 0 {
                                continue;
                            }
                            if color_count as usize >= colors.len() {
                                truncated = true;
                                break;
                            }
                            let (color_image, format) = data.depth.all_views.lock_recover().get(&c.image_view.as_raw()).copied().unwrap_or_default();
                            colors[color_count as usize] = super::ColorAttachment {
                                format,
                                image: color_image,
                                load: load_op(c.load_op),
                                store: store_op(c.store_op),
                                to_screen: data.depth.screen.is_view(c.image_view.as_raw()),
                                resolve: c.resolve_image_view.as_raw() != 0,
                            };
                            color_count += 1;
                        }
                    }
                    let record = PassRecord {
                        image,
                        load,
                        store: store_op(a.store_op),
                        clear_depth: (load == LoadOp::Clear).then(|| a.clear_value.depth_stencil.depth),
                        area: (info.render_area.extent.width, info.render_area.extent.height),
                        area_offset: (info.render_area.offset.x, info.render_area.offset.y),
                        end_layout: a.image_layout.as_raw(),
                        colors,
                        color_count,
                        colors_truncated: truncated,
                        ..PassRecord::default()
                    };
                    if let Some(state) = data.depth.cmds.lock(cmd.as_raw()).get_mut(&cmd.as_raw()) {
                        let mut record = record;
                        if let Some(vp) = state.viewport {
                            record.viewport = vp;
                        }
                        if matches!(load, LoadOp::Clear | LoadOp::DontCare | LoadOp::None) && state.clears.len() < 256 {
                            state.push_clear(crate::depth::observe::ClearRecord {
                                image,
                                kind: if load == LoadOp::Clear { crate::depth::observe::ClearKind::LoadClear } else { crate::depth::observe::ClearKind::Restart },
                                depth: true,
                                stencil: !info.p_stencil_attachment.is_null(),
                                rect: (info.render_area.offset.x, info.render_area.offset.y, info.render_area.extent.width, info.render_area.extent.height),
                                partial: info.render_area.offset.x != 0 || info.render_area.offset.y != 0,
                                splittable: true,
                                counted: true,
                                ..Default::default()
                            });
                        }
                        state.current = Some(record);
                    }
                    // Um passe que recomeça a profundidade (`Clear` ou `DontCare`) é uma limpeza dela; copia antes, fora do passe.
                    if matches!(load, LoadOp::Clear | LoadOp::DontCare) && register_clear_event(&data, image, true, true) {
                        snapshot_now(&data, cmd, image, a.image_layout);
                    }
                    remember_rendering(&data, cmd, info, image);
                }
            }
        }
        });
        next(cmd, p_info);
    }
}

pub(super) unsafe extern "system" fn cmd_end_rendering(cmd: vk::CommandBuffer) {
    unsafe {
        let Some(data) = data_of(cmd.as_raw()) else {
            // Command buffer de dispositivo não registrado: grava pelo próximo elo, sem anotar.
            if let Some(next) = crate::proc_addr::forward::<vk::PFN_vkCmdEndRendering>("vkCmdEndRendering") {
                next(cmd);
            }
            return;
        };
        let Some(next) = data.depth.next.cmd_end_rendering else { return };
        let finished = match guarded(|| finish_pass(&data, cmd)) {
            Ok(finished) => finished,
            Err(()) => {
                data.depth.mark_dead("vkCmdEndRendering");
                None
            }
        };
        next(cmd);
        observe(&data, "vkCmdEndRendering (foto)", || after_pass(&data, cmd, finished));
    }
}
