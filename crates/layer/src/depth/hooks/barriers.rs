//! Barreiras, layouts, a comparação de profundidade dinâmica e os command buffers secundários.

use super::*;

/// Anota as barreiras que mudam o layout de uma imagem de profundidade.
/// Anota (no command buffer) um evento sobre uma imagem do swapchain.
pub(super) fn screen_event(data: &DeviceData, cmd: vk::CommandBuffer, image: vk::Image, kind: crate::depth::screen::Kind) {
    if !data.depth.is_on() || !data.depth.screen.is_image(image.as_raw(), || crate::effect::is_swapchain_image(data, image.as_raw())) {
        return;
    }
    if let Some(state) = data.depth.cmds.lock(cmd.as_raw()).get_mut(&cmd.as_raw()) {
        state.screen_passes.push(crate::depth::screen::ScreenPass::event(kind));
    }
}

pub(super) fn note_layout(data: &DeviceData, cmd: vk::CommandBuffer, image: vk::Image, new_layout: vk::ImageLayout) {
    screen_event(data, cmd, image, crate::depth::screen::Kind::Barrier(new_layout.as_raw()));
    if new_layout == vk::ImageLayout::UNDEFINED || !data.depth.images.lock_recover().contains_key(&image.as_raw()) {
        return;
    }
    if let Some(state) = data.depth.cmds.lock(cmd.as_raw()).get_mut(&cmd.as_raw()) {
        state.layouts.push((image.as_raw(), new_layout.as_raw()));
    }
}

pub(super) unsafe extern "system" fn cmd_pipeline_barrier(
    cmd: vk::CommandBuffer,
    src_stage: vk::PipelineStageFlags,
    dst_stage: vk::PipelineStageFlags,
    dependency: vk::DependencyFlags,
    memory_count: u32,
    p_memory: *const vk::MemoryBarrier<'_>,
    buffer_count: u32,
    p_buffer: *const vk::BufferMemoryBarrier<'_>,
    image_count: u32,
    p_image: *const vk::ImageMemoryBarrier<'_>,
) {
    unsafe {

        let Some(data) = data_of(cmd.as_raw()) else {
            // Command buffer de dispositivo não registrado: grava pelo próximo elo, sem anotar.
            if let Some(next) = crate::proc_addr::forward::<vk::PFN_vkCmdPipelineBarrier>("vkCmdPipelineBarrier") {
                next(cmd, src_stage, dst_stage, dependency, memory_count, p_memory, buffer_count, p_buffer, image_count, p_image);
            }
            return;
        };
        observe(&data, "vkCmdPipelineBarrier", || {
            if data.depth.is_on() && !p_image.is_null() {
                for b in std::slice::from_raw_parts(p_image, image_count as usize) {
                    note_layout(&data, cmd, b.image, b.new_layout);
                }
            }
        });
        (data.device.fp_v1_0().cmd_pipeline_barrier)(cmd, src_stage, dst_stage, dependency, memory_count, p_memory, buffer_count, p_buffer, image_count, p_image);
    }
}

pub(super) unsafe extern "system" fn cmd_pipeline_barrier2(cmd: vk::CommandBuffer, p_info: *const vk::DependencyInfo<'_>) {
    unsafe {
        let Some(data) = data_of(cmd.as_raw()) else {
            // Command buffer de dispositivo não registrado: grava pelo próximo elo, sem anotar.
            if let Some(next) = crate::proc_addr::forward::<vk::PFN_vkCmdPipelineBarrier2>("vkCmdPipelineBarrier2") {
                next(cmd, p_info);
            }
            return;
        };
        let Some(next) = data.depth.next.cmd_pipeline_barrier2 else { return };
        observe(&data, "vkCmdPipelineBarrier2", || {
            if data.depth.is_on() && !p_info.is_null() {
                let info = &*p_info;
                if !info.p_image_memory_barriers.is_null() {
                    for b in std::slice::from_raw_parts(info.p_image_memory_barriers, info.image_memory_barrier_count as usize) {
                        note_layout(&data, cmd, b.image, b.new_layout);
                    }
                }
            }
        });
        next(cmd, p_info);
    }
}

pub(super) unsafe extern "system" fn cmd_set_depth_compare_op(cmd: vk::CommandBuffer, op: vk::CompareOp) {
    unsafe {
        let Some(data) = data_of(cmd.as_raw()) else {
            // Command buffer de dispositivo não registrado: grava pelo próximo elo, sem anotar.
            if let Some(next) = crate::proc_addr::forward::<vk::PFN_vkCmdSetDepthCompareOp>("vkCmdSetDepthCompareOp") {
                next(cmd, op);
            }
            return;
        };
        let Some(next) = data.depth.next.cmd_set_depth_compare_op else { return };
        observe(&data, "vkCmdSetDepthCompareOp", || {
            if data.depth.is_on()
                && let Some(state) = data.depth.cmds.lock(cmd.as_raw()).get_mut(&cmd.as_raw())
            {
                state.compare = compare_of(op);
            }
        });
        next(cmd, op);
    }
}

pub(super) unsafe extern "system" fn cmd_execute_commands(cmd: vk::CommandBuffer, count: u32, p_buffers: *const vk::CommandBuffer) {
    unsafe {
        let Some(data) = data_of(cmd.as_raw()) else {
            if let Some(next) = crate::proc_addr::forward::<vk::PFN_vkCmdExecuteCommands>("vkCmdExecuteCommands") {
                next(cmd, count, p_buffers);
            }
            return;
        };
        // Os command buffers secundários executam dentro do primário: os passes/limpezas/
        // transferências/cópias deles entram no estado do primário (atribuição por submissão do
        // primário, reusado ou não). Secundário sem passe próprio (herda o passe do primário,
        // `RENDER_PASS_CONTINUE`) conta como desenhos indiretos do passe aberto, como antes.
        observe(&data, "vkCmdExecuteCommands", || {
            if !data.depth.is_on() || p_buffers.is_null() {
                return;
            }
            for secondary in std::slice::from_raw_parts(p_buffers, count as usize) {
                let inherited = {
                    let cmds = data.depth.cmds.lock(secondary.as_raw());
                    match cmds.get(&secondary.as_raw()) {
                        Some(sec) if !sec.passes.is_empty() || !sec.clears.is_empty() || sec.draws > 0 => {
                            let (passes, clears, transfers, layouts, copies, screen, draws) = (sec.passes.clone(), sec.clears.clone(), sec.transfers.clone(), sec.layouts.clone(), sec.snapshot_copies, sec.screen_passes.clone(), sec.draws);
                            drop(cmds);
                            if let Some(state) = data.depth.cmds.lock(cmd.as_raw()).get_mut(&cmd.as_raw()) {
                                for mut pass in passes {
                                    state.seq += 1;
                                    pass.seq = state.seq;
                                    state.passes.push(pass);
                                }
                                for clear in clears {
                                    state.push_clear(clear);
                                }
                                state.transfers.extend(transfers);
                                state.layouts.extend(layouts);
                                state.snapshot_copies += copies;
                                state.draws += draws;
                                state.screen_passes.extend(screen);
                            }
                            false
                        }
                        _ => true,
                    }
                };
                if inherited
                    && let Some(state) = data.depth.cmds.lock(cmd.as_raw()).get_mut(&cmd.as_raw())
                {
                    if let Some(s) = state.screen_current.as_mut() {
                        s.draws += 1;
                    }
                    if let Some(p) = state.current.as_mut() {
                        p.draws += 1;
                        p.indirect += 1;
                    }
                }
            }
        });
        (data.device.fp_v1_0().cmd_execute_commands)(cmd, count, p_buffers);
    }
}

/// Anota o viewport dinâmico em vigor (sem alocação: só copia quatro `f32`).
fn note_viewport(data: &DeviceData, cmd: vk::CommandBuffer, vp: vk::Viewport) {
    if !data.depth.is_on() {
        return;
    }
    if let Some(state) = data.depth.cmds.lock(cmd.as_raw()).get_mut(&cmd.as_raw()) {
        let info = crate::depth::observe::ViewportInfo { x: vp.x, y: vp.y, width: vp.width, height: vp.height, source: crate::depth::observe::ViewportSource::Dynamic, changes: 0 };
        state.viewport = Some(info);
        if let Some(p) = state.current.as_mut() {
            let changes = p.viewport.changes + u32::from(p.viewport.known());
            p.viewport = crate::depth::observe::ViewportInfo { changes, ..info };
        }
    }
}

pub(super) unsafe extern "system" fn cmd_set_viewport(cmd: vk::CommandBuffer, first: u32, count: u32, p_viewports: *const vk::Viewport) {
    unsafe {
        let Some(data) = data_of(cmd.as_raw()) else {
            if let Some(next) = crate::proc_addr::forward::<vk::PFN_vkCmdSetViewport>("vkCmdSetViewport") {
                next(cmd, first, count, p_viewports);
            }
            return;
        };
        observe(&data, "vkCmdSetViewport", || {
            if first == 0 && count > 0 && !p_viewports.is_null() {
                note_viewport(&data, cmd, *p_viewports);
            }
        });
        (data.device.fp_v1_0().cmd_set_viewport)(cmd, first, count, p_viewports);
    }
}

pub(super) unsafe extern "system" fn cmd_set_viewport_with_count(cmd: vk::CommandBuffer, count: u32, p_viewports: *const vk::Viewport) {
    unsafe {
        let Some(data) = data_of(cmd.as_raw()) else {
            if let Some(next) = crate::proc_addr::forward::<vk::PFN_vkCmdSetViewportWithCount>("vkCmdSetViewportWithCount") {
                next(cmd, count, p_viewports);
            }
            return;
        };
        let Some(next) = data.depth.next.cmd_set_viewport_with_count else { return };
        observe(&data, "vkCmdSetViewportWithCount", || {
            if count > 0 && !p_viewports.is_null() {
                note_viewport(&data, cmd, *p_viewports);
            }
        });
        next(cmd, count, p_viewports);
    }
}
