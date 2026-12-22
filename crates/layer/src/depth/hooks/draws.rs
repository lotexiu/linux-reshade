//! Os desenhos: contagem de desenhos e vértices por imagem de profundidade, e o pipeline em uso.

use super::*;

/// Soma um desenho ao passe em gravação (`vertices` zero para os indiretos).
pub(super) fn on_draw(data: &DeviceData, cmd: vk::CommandBuffer, vertices: u64, indirect: bool) {
    if !data.depth.is_on() {
        return;
    }
    if let Some(state) = data.depth.cmds.lock(cmd.as_raw()).get_mut(&cmd.as_raw()) {
        state.draws += 1;
        if let Some(p) = state.current {
            if p.image == data.depth.watched_image.load(Ordering::Relaxed) {
                data.depth.draws_since_event.fetch_add(1, Ordering::Relaxed);
            }
        }
        let compare = state.compare;
        if let Some(s) = state.screen_current.as_mut() {
            s.draws += 1;
        }
        if let Some(p) = state.current.as_mut() {
            p.draws += 1;
            if indirect {
                p.indirect += 1;
            } else {
                p.vertices += vertices;
            }
            match compare {
                Compare::Greater => p.greater += 1,
                Compare::Less => p.less += 1,
                _ => {}
            }
        }
    }
}

pub(super) unsafe extern "system" fn cmd_draw(cmd: vk::CommandBuffer, vertex_count: u32, instance_count: u32, first_vertex: u32, first_instance: u32) {
    unsafe {

        let Some(data) = data_of(cmd.as_raw()) else {
            // Command buffer de dispositivo não registrado: grava pelo próximo elo, sem anotar.
            if let Some(next) = crate::proc_addr::forward::<vk::PFN_vkCmdDraw>("vkCmdDraw") {
                next(cmd, vertex_count, instance_count, first_vertex, first_instance);
            }
            return;
        };
        observe(&data, "vkCmdDraw", || {
            let sample = crate::stats::hook_should_sample().then(std::time::Instant::now);
            on_draw(&data, cmd, u64::from(vertex_count) * u64::from(instance_count.max(1)), false);
            if let Some(t) = sample {
                crate::stats::hook_sampled(t.elapsed());
            }
        });
        (data.device.fp_v1_0().cmd_draw)(cmd, vertex_count, instance_count, first_vertex, first_instance);
    }
}

pub(super) unsafe extern "system" fn cmd_draw_indexed(cmd: vk::CommandBuffer, index_count: u32, instance_count: u32, first_index: u32, vertex_offset: i32, first_instance: u32) {
    unsafe {

        let Some(data) = data_of(cmd.as_raw()) else {
            // Command buffer de dispositivo não registrado: grava pelo próximo elo, sem anotar.
            if let Some(next) = crate::proc_addr::forward::<vk::PFN_vkCmdDrawIndexed>("vkCmdDrawIndexed") {
                next(cmd, index_count, instance_count, first_index, vertex_offset, first_instance);
            }
            return;
        };
        observe(&data, "vkCmdDrawIndexed", || {
            let sample = crate::stats::hook_should_sample().then(std::time::Instant::now);
            on_draw(&data, cmd, u64::from(index_count) * u64::from(instance_count.max(1)), false);
            if let Some(t) = sample {
                crate::stats::hook_sampled(t.elapsed());
            }
        });
        (data.device.fp_v1_0().cmd_draw_indexed)(cmd, index_count, instance_count, first_index, vertex_offset, first_instance);
    }
}

pub(super) unsafe extern "system" fn cmd_draw_indirect(cmd: vk::CommandBuffer, buffer: vk::Buffer, offset: vk::DeviceSize, draw_count: u32, stride: u32) {
    unsafe {

        let Some(data) = data_of(cmd.as_raw()) else {
            // Command buffer de dispositivo não registrado: grava pelo próximo elo, sem anotar.
            if let Some(next) = crate::proc_addr::forward::<vk::PFN_vkCmdDrawIndirect>("vkCmdDrawIndirect") {
                next(cmd, buffer, offset, draw_count, stride);
            }
            return;
        };
        observe(&data, "vkCmdDrawIndirect", || on_draw(&data, cmd, 0, true));
        (data.device.fp_v1_0().cmd_draw_indirect)(cmd, buffer, offset, draw_count, stride);
    }
}

pub(super) unsafe extern "system" fn cmd_draw_indexed_indirect(cmd: vk::CommandBuffer, buffer: vk::Buffer, offset: vk::DeviceSize, draw_count: u32, stride: u32) {
    unsafe {

        let Some(data) = data_of(cmd.as_raw()) else {
            // Command buffer de dispositivo não registrado: grava pelo próximo elo, sem anotar.
            if let Some(next) = crate::proc_addr::forward::<vk::PFN_vkCmdDrawIndexedIndirect>("vkCmdDrawIndexedIndirect") {
                next(cmd, buffer, offset, draw_count, stride);
            }
            return;
        };
        observe(&data, "vkCmdDrawIndexedIndirect", || on_draw(&data, cmd, 0, true));
        (data.device.fp_v1_0().cmd_draw_indexed_indirect)(cmd, buffer, offset, draw_count, stride);
    }
}

pub(super) unsafe extern "system" fn cmd_draw_indirect_count(
    cmd: vk::CommandBuffer,
    buffer: vk::Buffer,
    offset: vk::DeviceSize,
    count_buffer: vk::Buffer,
    count_offset: vk::DeviceSize,
    max_draw_count: u32,
    stride: u32,
) {
    unsafe {
        let Some(data) = data_of(cmd.as_raw()) else {
            // Command buffer de dispositivo não registrado: grava pelo próximo elo, sem anotar.
            if let Some(next) = crate::proc_addr::forward::<vk::PFN_vkCmdDrawIndirectCount>("vkCmdDrawIndirectCount") {
                next(cmd, buffer, offset, count_buffer, count_offset, max_draw_count, stride);
            }
            return;
        };
        let Some(next) = data.depth.next.cmd_draw_indirect_count else { return };
        observe(&data, "vkCmdDrawIndirectCount", || on_draw(&data, cmd, 0, true));
        next(cmd, buffer, offset, count_buffer, count_offset, max_draw_count, stride);
    }
}

pub(super) unsafe extern "system" fn cmd_draw_indexed_indirect_count(
    cmd: vk::CommandBuffer,
    buffer: vk::Buffer,
    offset: vk::DeviceSize,
    count_buffer: vk::Buffer,
    count_offset: vk::DeviceSize,
    max_draw_count: u32,
    stride: u32,
) {
    unsafe {
        let Some(data) = data_of(cmd.as_raw()) else {
            // Command buffer de dispositivo não registrado: grava pelo próximo elo, sem anotar.
            if let Some(next) = crate::proc_addr::forward::<vk::PFN_vkCmdDrawIndexedIndirectCount>("vkCmdDrawIndexedIndirectCount") {
                next(cmd, buffer, offset, count_buffer, count_offset, max_draw_count, stride);
            }
            return;
        };
        let Some(next) = data.depth.next.cmd_draw_indexed_indirect_count else { return };
        observe(&data, "vkCmdDrawIndexedIndirectCount", || on_draw(&data, cmd, 0, true));
        next(cmd, buffer, offset, count_buffer, count_offset, max_draw_count, stride);
    }
}

pub(super) unsafe extern "system" fn cmd_bind_pipeline(cmd: vk::CommandBuffer, bind_point: vk::PipelineBindPoint, pipeline: vk::Pipeline) {
    unsafe {

        let Some(data) = data_of(cmd.as_raw()) else {
            // Command buffer de dispositivo não registrado: grava pelo próximo elo, sem anotar.
            if let Some(next) = crate::proc_addr::forward::<vk::PFN_vkCmdBindPipeline>("vkCmdBindPipeline") {
                next(cmd, bind_point, pipeline);
            }
            return;
        };
        observe(&data, "vkCmdBindPipeline", || {
            if data.depth.is_on() && bind_point == vk::PipelineBindPoint::GRAPHICS {
                let info = data.depth.pipelines.read_recover().get(&pipeline.as_raw()).copied().unwrap_or_default();
                if let Some(state) = data.depth.cmds.lock(cmd.as_raw()).get_mut(&cmd.as_raw()) {
                    state.compare = info.compare;
                    // Viewport fixo do pipeline entra em vigor; dinâmico mantém o último
                    // `vkCmdSetViewport` — mas um viewport fixo de outro pipeline não vale mais.
                    if info.dynamic_viewport && state.viewport.is_some_and(|v| v.source == crate::depth::observe::ViewportSource::Pipeline) {
                        state.viewport = None;
                    }
                    if let Some(vp) = info.viewport {
                        state.viewport = Some(vp);
                        if let Some(p) = state.current.as_mut() {
                            p.viewport = vp;
                        }
                    }
                }
            }
        });
        (data.device.fp_v1_0().cmd_bind_pipeline)(cmd, bind_point, pipeline);
    }
}
