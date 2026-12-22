//! Cópias, blits e limpezas de imagens de cor, que também entram na observação: cada transferência
//! gravada vira um `TransferRecord` com os offsets da primeira região (é onde um flip mora), e
//! conta na submissão, não na gravação.

use super::*;
use crate::depth::observe::TransferRecord;

fn note_transfer(data: &DeviceData, cmd: vk::CommandBuffer, mut record: TransferRecord) {
    if !data.depth.is_on() {
        return;
    }
    record.src_is_depth = data.depth.images.lock_recover().contains_key(&record.src);
    record.dst_is_depth = data.depth.images.lock_recover().contains_key(&record.dst);
    record.dst_to_screen = data.depth.screen.is_image(record.dst, || crate::effect::is_swapchain_image(data, record.dst));
    if let Some(state) = data.depth.cmds.lock(cmd.as_raw()).get_mut(&cmd.as_raw())
        && state.transfers.len() < 128
    {
        state.transfers.push(record);
    }
    screen_event(data, cmd, vk::Image::from_raw(record.dst), match record.kind {
        "blit" => crate::depth::screen::Kind::Blit,
        "resolve" => crate::depth::screen::Kind::Resolve,
        "clear_color" => crate::depth::screen::Kind::Clear,
        _ => crate::depth::screen::Kind::Copy,
    });
}

pub(super) unsafe extern "system" fn cmd_blit_image(cmd: vk::CommandBuffer, src: vk::Image, src_layout: vk::ImageLayout, dst: vk::Image, dst_layout: vk::ImageLayout, count: u32, p_regions: *const vk::ImageBlit, filter: vk::Filter) {
    unsafe {
        let Some(data) = data_of(cmd.as_raw()) else {
            if let Some(next) = crate::proc_addr::forward::<vk::PFN_vkCmdBlitImage>("vkCmdBlitImage") {
                next(cmd, src, src_layout, dst, dst_layout, count, p_regions, filter);
            }
            return;
        };
        observe(&data, "vkCmdBlitImage", || {
            let first = (!p_regions.is_null() && count > 0).then(|| *p_regions);
            note_transfer(&data, cmd, TransferRecord {
                kind: "blit",
                src: src.as_raw(),
                dst: dst.as_raw(),
                src_offset: first.map_or((0, 0), |r| (r.src_offsets[0].x, r.src_offsets[0].y)),
                dst_offset: first.map_or((0, 0), |r| (r.dst_offsets[0].x, r.dst_offsets[0].y)),
                extent: first.map_or((0, 0), |r| (r.dst_offsets[1].x - r.dst_offsets[0].x, r.dst_offsets[1].y - r.dst_offsets[0].y)),
                regions: count,
                flip_y: first.is_some_and(|r| (r.src_offsets[1].y - r.src_offsets[0].y) * (r.dst_offsets[1].y - r.dst_offsets[0].y) < 0),
                ..Default::default()
            });
        });
        (data.device.fp_v1_0().cmd_blit_image)(cmd, src, src_layout, dst, dst_layout, count, p_regions, filter);
    }
}

pub(super) unsafe extern "system" fn cmd_blit_image2(cmd: vk::CommandBuffer, p_info: *const vk::BlitImageInfo2<'_>) {
    unsafe {
        let Some(data) = data_of(cmd.as_raw()) else {
            if let Some(next) = crate::proc_addr::forward::<vk::PFN_vkCmdBlitImage2>("vkCmdBlitImage2") {
                next(cmd, p_info);
            }
            return;
        };
        let Some(next) = data.depth.next.cmd_blit_image2 else { return };
        observe(&data, "vkCmdBlitImage2", || {
            if !p_info.is_null() {
                let info = &*p_info;
                let first = (!info.p_regions.is_null() && info.region_count > 0).then(|| *info.p_regions);
                note_transfer(&data, cmd, TransferRecord {
                    kind: "blit",
                    src: info.src_image.as_raw(),
                    dst: info.dst_image.as_raw(),
                    src_offset: first.map_or((0, 0), |r| (r.src_offsets[0].x, r.src_offsets[0].y)),
                    dst_offset: first.map_or((0, 0), |r| (r.dst_offsets[0].x, r.dst_offsets[0].y)),
                    extent: first.map_or((0, 0), |r| (r.dst_offsets[1].x - r.dst_offsets[0].x, r.dst_offsets[1].y - r.dst_offsets[0].y)),
                    regions: info.region_count,
                    flip_y: first.is_some_and(|r| (r.src_offsets[1].y - r.src_offsets[0].y) * (r.dst_offsets[1].y - r.dst_offsets[0].y) < 0),
                    ..Default::default()
                });
            }
        });
        next(cmd, p_info);
    }
}

pub(super) unsafe extern "system" fn cmd_copy_image(cmd: vk::CommandBuffer, src: vk::Image, src_layout: vk::ImageLayout, dst: vk::Image, dst_layout: vk::ImageLayout, count: u32, p_regions: *const vk::ImageCopy) {
    unsafe {
        let Some(data) = data_of(cmd.as_raw()) else {
            if let Some(next) = crate::proc_addr::forward::<vk::PFN_vkCmdCopyImage>("vkCmdCopyImage") {
                next(cmd, src, src_layout, dst, dst_layout, count, p_regions);
            }
            return;
        };
        observe(&data, "vkCmdCopyImage", || {
            let first = (!p_regions.is_null() && count > 0).then(|| *p_regions);
            note_transfer(&data, cmd, TransferRecord {
                kind: "copy",
                src: src.as_raw(),
                dst: dst.as_raw(),
                src_offset: first.map_or((0, 0), |r| (r.src_offset.x, r.src_offset.y)),
                dst_offset: first.map_or((0, 0), |r| (r.dst_offset.x, r.dst_offset.y)),
                extent: first.map_or((0, 0), |r| (r.extent.width as i32, r.extent.height as i32)),
                regions: count,
                ..Default::default()
            });
        });
        (data.device.fp_v1_0().cmd_copy_image)(cmd, src, src_layout, dst, dst_layout, count, p_regions);
    }
}

pub(super) unsafe extern "system" fn cmd_copy_image2(cmd: vk::CommandBuffer, p_info: *const vk::CopyImageInfo2<'_>) {
    unsafe {
        let Some(data) = data_of(cmd.as_raw()) else {
            if let Some(next) = crate::proc_addr::forward::<vk::PFN_vkCmdCopyImage2>("vkCmdCopyImage2") {
                next(cmd, p_info);
            }
            return;
        };
        let Some(next) = data.depth.next.cmd_copy_image2 else { return };
        observe(&data, "vkCmdCopyImage2", || {
            if !p_info.is_null() {
                let info = &*p_info;
                let first = (!info.p_regions.is_null() && info.region_count > 0).then(|| *info.p_regions);
                note_transfer(&data, cmd, TransferRecord {
                    kind: "copy",
                    src: info.src_image.as_raw(),
                    dst: info.dst_image.as_raw(),
                    src_offset: first.map_or((0, 0), |r| (r.src_offset.x, r.src_offset.y)),
                    dst_offset: first.map_or((0, 0), |r| (r.dst_offset.x, r.dst_offset.y)),
                    extent: first.map_or((0, 0), |r| (r.extent.width as i32, r.extent.height as i32)),
                    regions: info.region_count,
                    ..Default::default()
                });
            }
        });
        next(cmd, p_info);
    }
}

pub(super) unsafe extern "system" fn cmd_resolve_image(cmd: vk::CommandBuffer, src: vk::Image, src_layout: vk::ImageLayout, dst: vk::Image, dst_layout: vk::ImageLayout, count: u32, p_regions: *const vk::ImageResolve) {
    unsafe {
        let Some(data) = data_of(cmd.as_raw()) else {
            if let Some(next) = crate::proc_addr::forward::<vk::PFN_vkCmdResolveImage>("vkCmdResolveImage") {
                next(cmd, src, src_layout, dst, dst_layout, count, p_regions);
            }
            return;
        };
        observe(&data, "vkCmdResolveImage", || {
            let first = (!p_regions.is_null() && count > 0).then(|| *p_regions);
            note_transfer(&data, cmd, TransferRecord {
                kind: "resolve",
                src: src.as_raw(),
                dst: dst.as_raw(),
                src_offset: first.map_or((0, 0), |r| (r.src_offset.x, r.src_offset.y)),
                dst_offset: first.map_or((0, 0), |r| (r.dst_offset.x, r.dst_offset.y)),
                extent: first.map_or((0, 0), |r| (r.extent.width as i32, r.extent.height as i32)),
                regions: count,
                ..Default::default()
            });
        });
        (data.device.fp_v1_0().cmd_resolve_image)(cmd, src, src_layout, dst, dst_layout, count, p_regions);
    }
}

pub(super) unsafe extern "system" fn cmd_resolve_image2(cmd: vk::CommandBuffer, p_info: *const vk::ResolveImageInfo2<'_>) {
    unsafe {
        let Some(data) = data_of(cmd.as_raw()) else {
            if let Some(next) = crate::proc_addr::forward::<vk::PFN_vkCmdResolveImage2>("vkCmdResolveImage2") {
                next(cmd, p_info);
            }
            return;
        };
        let Some(next) = data.depth.next.cmd_resolve_image2 else { return };
        observe(&data, "vkCmdResolveImage2", || {
            if !p_info.is_null() {
                let info = &*p_info;
                let first = (!info.p_regions.is_null() && info.region_count > 0).then(|| *info.p_regions);
                note_transfer(&data, cmd, TransferRecord {
                    kind: "resolve",
                    src: info.src_image.as_raw(),
                    dst: info.dst_image.as_raw(),
                    src_offset: first.map_or((0, 0), |r| (r.src_offset.x, r.src_offset.y)),
                    dst_offset: first.map_or((0, 0), |r| (r.dst_offset.x, r.dst_offset.y)),
                    extent: first.map_or((0, 0), |r| (r.extent.width as i32, r.extent.height as i32)),
                    regions: info.region_count,
                    ..Default::default()
                });
            }
        });
        next(cmd, p_info);
    }
}

pub(super) unsafe extern "system" fn cmd_clear_color_image(cmd: vk::CommandBuffer, image: vk::Image, layout: vk::ImageLayout, p_color: *const vk::ClearColorValue, count: u32, p_ranges: *const vk::ImageSubresourceRange) {
    unsafe {
        let Some(data) = data_of(cmd.as_raw()) else {
            if let Some(next) = crate::proc_addr::forward::<vk::PFN_vkCmdClearColorImage>("vkCmdClearColorImage") {
                next(cmd, image, layout, p_color, count, p_ranges);
            }
            return;
        };
        observe(&data, "vkCmdClearColorImage", || {
            note_transfer(&data, cmd, TransferRecord { kind: "clear_color", dst: image.as_raw(), regions: count, ..Default::default() });
        });
        (data.device.fp_v1_0().cmd_clear_color_image)(cmd, image, layout, p_color, count, p_ranges);
    }
}
