//! A cópia da profundidade de um passe (a "foto" depois do N-ésimo passe).
//!
//! Serve para os jogos cuja profundidade é alterada depois do passe da cena (por exemplo um objeto só de profundidade
//! desenhado no fim) e para a pessoa comparar o estado da profundidade em cada passe. A cópia é gravada no command
//! buffer do jogo, logo depois do fim do passe, onde o layout da imagem é conhecido; a imagem de destino é da layer.

use super::Snapshot;
use crate::state::DeviceData;
use ash::vk::{self, Handle};
use vk_layer::guard::MutexRecover as _;

pub(super) fn aspect(format: vk::Format) -> vk::ImageAspectFlags {
    if postfx::effect::depth_has_stencil(format) { vk::ImageAspectFlags::DEPTH | vk::ImageAspectFlags::STENCIL } else { vk::ImageAspectFlags::DEPTH }
}

fn memory_type(data: &DeviceData, bits: u32) -> Option<u32> {
    (0..data.memory.memory_type_count).find(|&i| bits & (1 << i) != 0 && data.memory.memory_types[i as usize].property_flags.contains(vk::MemoryPropertyFlags::DEVICE_LOCAL))
}

/// Quantos quadros uma foto substituída continua viva antes de ser destruída.
const RETIRED_FRAMES: u32 = 300;

/// Libera a foto (imagem, memória e o que o resolve criou).
///
/// # Safety
/// A GPU não pode estar usando a foto.
pub(super) unsafe fn free(device: &ash::Device, old: Snapshot) {
    unsafe {
        if let Some(target) = old.resolve {
            super::resolve::destroy_target(device, target);
        }
        if let Some(scratch) = old.before_flip {
            free(device, *scratch);
        }
        device.destroy_image(old.image, None);
        device.free_memory(old.memory, None);
    }
}

/// Conta um quadro para as fotos substituídas e destrói as que já passaram do prazo.
///
/// # Safety
/// `data.device` válido.
pub(super) unsafe fn reap_retired(data: &DeviceData) {
    let mut retired = data.depth.retired.lock_recover();
    if retired.is_empty() {
        return;
    }
    for (_, frames) in retired.iter_mut() {
        *frames = frames.saturating_sub(1);
    }
    let (expired, alive): (Vec<_>, Vec<_>) = std::mem::take(&mut *retired).into_iter().partition(|(_, frames)| *frames == 0);
    *retired = alive;
    drop(retired);
    for (old, _) in expired {
        unsafe { free(&data.device, old) };
    }
}

/// Garante a imagem de destino (mesmo formato e tamanho da fonte) e devolve o handle. Recria se mudou.
///
/// # Safety
/// `data.device` válido; nenhuma GPU executando a imagem antiga (quem chama espera o dispositivo ficar ocioso se for trocar).
pub(super) unsafe fn ensure(data: &DeviceData, format: vk::Format, width: u32, height: u32, msaa: bool) -> Option<vk::Image> {
    // O lock `snapshot` nunca é segurado ao avisar os efeitos: `on_depth_image_destroyed` pega o
    // mutex de cada swapchain, e o present pega o do swapchain antes do `snapshot` — segurar os
    // dois nesta ordem invertia a ordem de locks e dois presents podiam travar um no outro.
    // Aqui a foto antiga sai do slot, o lock cai, e só então os efeitos são avisados. Se outro
    // `ensure` instalar uma foto no meio, a nossa (nunca usada) é liberada e o laço confere a dele.
    loop {
        let old = {
            let mut slot = data.depth.snapshot.lock_recover();
            if let Some(s) = slot.as_mut().filter(|s| s.format == format && s.width == width && s.height == height) {
                if msaa && !unsafe { ensure_resolve(data, s) } {
                    return None;
                }
                return Some(s.image);
            }
            data.depth.snapshot_written.store(false, std::sync::atomic::Ordering::Relaxed);
            slot.take()
        };
        if let Some(old) = old {
            // Os efeitos construídos com a foto antiga têm uma view dela: saem antes. Command buffers
            // do jogo já gravados com a foto antiga ainda podem ir à fila: ela só é destruída bem depois (`retire`).
            if crate::effect::on_depth_image_destroyed(data, old.image.as_raw()) == crate::effect::DestroyOutcome::Retired {
                // Uma cadeia aposentada ainda tem view da foto: ela vaza em vez de ser destruída
                // daqui a alguns quadros debaixo da view.
                crate::effect::note_leak(&format!("foto de profundidade {:#x} ainda referenciada por cadeia aposentada", old.image.as_raw()));
                // `Snapshot` não tem `Drop` (são handles): esquecer é só não destruir os objetos
                // Vulkan dela, que é exatamente o vazamento deliberado acima.
                #[allow(clippy::forget_non_drop)]
                std::mem::forget(old);
            } else {
                data.depth.retired.lock_recover().push((old, RETIRED_FRAMES));
            }
        }
        let mut snapshot = unsafe { create(data, format, width, height) }?;
        if msaa && !unsafe { ensure_resolve(data, &mut snapshot) } {
            unsafe { free(&data.device, snapshot) };
            return None;
        }
        let image = snapshot.image;
        let mut slot = data.depth.snapshot.lock_recover();
        if slot.is_none() {
            *slot = Some(snapshot);
            return Some(image);
        }
        drop(slot);
        // Outro `ensure` chegou primeiro: a nossa foto nunca foi usada, pode sair já.
        unsafe { free(&data.device, snapshot) };
    }
}

/// Deixa a foto pronta para receber o resolve de uma imagem MSAA, direto ou, onde a orientação é automática, por uma imagem intermediária
/// que a cópia espelha (sem ela, por falta de memória, a foto sai como o jogo guarda).
unsafe fn ensure_resolve(data: &DeviceData, photo: &mut Snapshot) -> bool {
    unsafe {
        if photo.before_flip.is_none()
            && data.depth.auto_upside_on()
            && can_flip(data, photo.format)
            && let Some(mut scratch) = create(data, photo.format, photo.width, photo.height)
        {
            if super::resolve::ensure_target(data, &mut scratch) {
                photo.before_flip = Some(Box::new(scratch));
            } else {
                free(&data.device, scratch);
            }
        }
        super::resolve::ensure_target(data, photo)
    }
}

/// Cria a imagem de uma foto.
unsafe fn create(data: &DeviceData, format: vk::Format, width: u32, height: u32) -> Option<Snapshot> {
    unsafe {
        let info = vk::ImageCreateInfo::default()
            .image_type(vk::ImageType::TYPE_2D)
            .format(format)
            .extent(vk::Extent3D { width, height, depth: 1 })
            .mip_levels(1)
            .array_layers(1)
            .samples(vk::SampleCountFlags::TYPE_1)
            .tiling(vk::ImageTiling::OPTIMAL)
            .usage(vk::ImageUsageFlags::TRANSFER_DST | vk::ImageUsageFlags::TRANSFER_SRC | vk::ImageUsageFlags::SAMPLED | vk::ImageUsageFlags::DEPTH_STENCIL_ATTACHMENT)
            .initial_layout(vk::ImageLayout::UNDEFINED);
        let image = data.device.create_image(&info, None).ok()?;
        let req = data.device.get_image_memory_requirements(image);
        let Some(type_index) = memory_type(data, req.memory_type_bits) else {
            data.device.destroy_image(image, None);
            return None;
        };
        let Ok(memory) = data.device.allocate_memory(&vk::MemoryAllocateInfo::default().allocation_size(req.size).memory_type_index(type_index), None) else {
            data.device.destroy_image(image, None);
            return None;
        };
        if data.device.bind_image_memory(image, memory, 0).is_err() {
            data.device.destroy_image(image, None);
            data.device.free_memory(memory, None);
            return None;
        }
        Some(Snapshot { image, memory, format, width, height, resolve: None, before_flip: None })
    }
}

/// Uma imagem de profundidade, como ela está no ponto em que a foto vai ser gravada.
#[derive(Clone, Copy)]
pub(super) struct Source {
    pub image: vk::Image,
    pub layout: vk::ImageLayout,
    pub format: vk::Format,
    pub samples: u32,
    pub width: u32,
    pub height: u32,
}

/// Grava a foto `dst`: a cópia da imagem do jogo ou, com MSAA, o resolve dela (a foto tem uma amostra por pixel), espelhada na vertical
/// se ele a guarda ao contrário do que os efeitos esperam. Devolve se gravou.
///
/// # Safety
/// `cmd` em gravação, fora de um passe de renderização; com MSAA, sendo do jogo, só com `resolve::fits_game_commands`. O layout em
/// `source` é o da imagem neste ponto.
pub(super) unsafe fn record(data: &DeviceData, cmd: vk::CommandBuffer, source: &Source, dst: vk::Image) -> bool {
    let format = vk::Format::from_raw(super::resolve::photo_format(source.samples, source.format.as_raw(), super::resolve::fits_game_commands(data)));
    let flip = data.depth.flip_for(source.image.as_raw()) && unsafe { can_flip(data, format) };
    data.depth.photos[usize::from(flip)].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    if source.samples <= 1 {
        unsafe { record_copy(data, cmd, source, dst, flip) };
        return true;
    }
    let Some(resolved) = (unsafe { super::resolve::record(data, cmd, source, flip) }) else { return false };
    data.depth.msaa_resolves.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    if resolved != dst {
        let resolved = Source { image: resolved, layout: vk::ImageLayout::DEPTH_STENCIL_READ_ONLY_OPTIMAL, format, samples: 1, ..*source };
        unsafe { record_copy(data, cmd, &resolved, dst, true) };
    }
    true
}

/// A GPU copia este formato espelhando (`vkCmdBlitImage` na origem e no destino)?
unsafe fn can_flip(data: &DeviceData, format: vk::Format) -> bool {
    unsafe { data.instance.instance.get_physical_device_format_properties(data.physical_device, format) }
        .optimal_tiling_features
        .contains(vk::FormatFeatureFlags::BLIT_SRC | vk::FormatFeatureFlags::BLIT_DST)
}

/// Grava no command buffer a cópia da profundidade (aspecto de profundidade) para a imagem da foto, deixando a fonte no
/// layout em que estava e a foto em `DEPTH_STENCIL_READ_ONLY_OPTIMAL`. `flip`: espelhada na vertical.
unsafe fn record_copy(data: &DeviceData, cmd: vk::CommandBuffer, source: &Source, dst: vk::Image, flip: bool) {
    let Source { image: src, layout: src_layout, format, width, height, .. } = *source;
    let all = aspect(format);
    let depth_only = vk::ImageSubresourceLayers { aspect_mask: vk::ImageAspectFlags::DEPTH, mip_level: 0, base_array_layer: 0, layer_count: 1 };
    let range = vk::ImageSubresourceRange { aspect_mask: all, base_mip_level: 0, level_count: 1, base_array_layer: 0, layer_count: 1 };
    let barrier = |image: vk::Image, old: vk::ImageLayout, new: vk::ImageLayout, src_access: vk::AccessFlags, dst_access: vk::AccessFlags| {
        vk::ImageMemoryBarrier::default()
            .image(image)
            .old_layout(old)
            .new_layout(new)
            .src_access_mask(src_access)
            .dst_access_mask(dst_access)
            .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
            .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
            .subresource_range(range)
    };
    let f = data.device.fp_v1_0();
    unsafe {
        // Quem escreveu a fonte foi o jogo (ALL) e quem lê/escreve aqui é a transferência; na volta,
        // a transferência entrega para o próximo uso desconhecido do jogo e para a leitura dos efeitos.
        let (all, transfer) = (vk::PipelineStageFlags::ALL_COMMANDS, vk::PipelineStageFlags::TRANSFER);
        let memory = vk::AccessFlags::MEMORY_READ | vk::AccessFlags::MEMORY_WRITE;
        (f.cmd_pipeline_barrier)(
            cmd,
            all,
            transfer,
            vk::DependencyFlags::empty(),
            0,
            std::ptr::null(),
            0,
            std::ptr::null(),
            2,
            [
                barrier(src, src_layout, vk::ImageLayout::TRANSFER_SRC_OPTIMAL, memory, vk::AccessFlags::TRANSFER_READ),
                barrier(dst, vk::ImageLayout::UNDEFINED, vk::ImageLayout::TRANSFER_DST_OPTIMAL, vk::AccessFlags::empty(), vk::AccessFlags::TRANSFER_WRITE),
            ]
            .as_ptr(),
        );
        if flip {
            let (w, h) = (width as i32, height as i32);
            let region = vk::ImageBlit {
                src_subresource: depth_only,
                src_offsets: [vk::Offset3D { x: 0, y: 0, z: 0 }, vk::Offset3D { x: w, y: h, z: 1 }],
                dst_subresource: depth_only,
                dst_offsets: [vk::Offset3D { x: 0, y: h, z: 0 }, vk::Offset3D { x: w, y: 0, z: 1 }],
            };
            (f.cmd_blit_image)(cmd, src, vk::ImageLayout::TRANSFER_SRC_OPTIMAL, dst, vk::ImageLayout::TRANSFER_DST_OPTIMAL, 1, &region, vk::Filter::NEAREST);
        } else {
            let region = vk::ImageCopy { src_subresource: depth_only, src_offset: vk::Offset3D::default(), dst_subresource: depth_only, dst_offset: vk::Offset3D::default(), extent: vk::Extent3D { width, height, depth: 1 } };
            (f.cmd_copy_image)(cmd, src, vk::ImageLayout::TRANSFER_SRC_OPTIMAL, dst, vk::ImageLayout::TRANSFER_DST_OPTIMAL, 1, &region);
        }
        (f.cmd_pipeline_barrier)(
            cmd,
            transfer,
            all,
            vk::DependencyFlags::empty(),
            0,
            std::ptr::null(),
            0,
            std::ptr::null(),
            2,
            [
                barrier(src, vk::ImageLayout::TRANSFER_SRC_OPTIMAL, src_layout, vk::AccessFlags::TRANSFER_READ, memory),
                barrier(dst, vk::ImageLayout::TRANSFER_DST_OPTIMAL, vk::ImageLayout::DEPTH_STENCIL_READ_ONLY_OPTIMAL, vk::AccessFlags::TRANSFER_WRITE, memory),
            ]
            .as_ptr(),
        );
    }
}

/// Command buffers próprios (um por imagem do swapchain) para a cópia da profundidade feita na hora dos efeitos.
pub(crate) struct FrameCopier {
    pool: vk::CommandPool,
    family: u32,
    buffers: Vec<vk::CommandBuffer>,
}

/// O que a cópia da hora dos efeitos fez neste quadro.
pub enum PresentCopy {
    /// Não precisa (já houve cópia no ponto de uma limpeza ou passe, ou o modo é o da imagem original).
    NotNeeded,
    /// Gravada neste command buffer, a partir desta imagem do jogo: vai à frente dos efeitos no mesmo envio. O jogo não sabe desta
    /// leitura: a imagem só pode ser destruída depois que o envio terminar (ver `Built::depth_sources`).
    Recorded(vk::CommandBuffer, u64),
    /// Não deu (a imagem do jogo está sem layout conhecido, ou sumiu).
    Unavailable,
}

/// A cópia da profundidade do jogo para a foto, gravada agora com o layout de agora (o que o jogo deixou depois do último envio):
/// é a "cópia na hora dos efeitos" do ReShade. Os efeitos leem a foto, que está sempre no layout de leitura que gravamos, e não
/// dependem do layout da imagem do jogo (que variava entre quadros e estava fixo na cadeia gravada).
///
/// # Safety
/// `data.device` válido; chamado na thread do present, depois de esperar a fence do índice `index` (que protege o command buffer).
pub(crate) unsafe fn copy_for_present(data: &DeviceData, family: u32, index: usize) -> PresentCopy {
    unsafe { super::coverage::collect(data, index) };
    let live = *data.depth.live.lock_recover();
    let needed = copy_needed(data, live);
    let probe = super::coverage::due(data, index).filter(|_| live.is_some_and(|l| l.samples <= 1));
    // Sem a cópia os efeitos ficam sem profundidade; sem a medição, só se espera a próxima.
    let without = if needed { PresentCopy::Unavailable } else { PresentCopy::NotNeeded };
    if !needed && probe.is_none() {
        return without;
    }
    let Some(live) = live else { return without };
    let layout = data.depth.image_layouts.lock_recover().get(&live.image).copied().unwrap_or(0);
    let photo = data.depth.snapshot.lock_recover().as_ref().map(|s| (s.image, s.format));
    let fits = photo.is_some_and(|(_, format)| format.as_raw() == super::resolve::photo_format(live.samples, live.format, super::resolve::fits_game_commands(data)));
    if layout == 0 || layout == vk::ImageLayout::UNDEFINED.as_raw() || !fits {
        return without;
    }
    let Some((dst, _)) = photo else { return without };
    let source = Source { image: vk::Image::from_raw(live.image), layout: vk::ImageLayout::from_raw(layout), format: vk::Format::from_raw(live.format), samples: live.samples, width: live.width, height: live.height };
    let device = &data.device;
    unsafe {
        let Some(cb) = frame_commands(data, family, index) else { return without };
        if device.reset_command_buffer(cb, vk::CommandBufferResetFlags::empty()).is_err() || device.begin_command_buffer(cb, &vk::CommandBufferBeginInfo::default().flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT)).is_err() {
            return without;
        }
        let copied = needed && record(data, cb, &source, dst);
        if let Some(signature) = probe {
            super::coverage::record(data, cb, &source, signature, index);
        }
        if device.end_command_buffer(cb).is_err() || (needed && !copied) {
            return without;
        }
        if copied {
            data.depth.snapshot_written.store(true, std::sync::atomic::Ordering::Relaxed);
            data.depth.copied_frame.store(true, std::sync::atomic::Ordering::Relaxed);
            data.depth.snapshot_stamp.store(data.depth.frame_seq.load(std::sync::atomic::Ordering::Relaxed), std::sync::atomic::Ordering::Relaxed);
        }
        PresentCopy::Recorded(cb, live.image)
    }
}

/// Conta, para o diagnóstico, os quadros em que os efeitos vão ler a foto de um quadro anterior.
pub(crate) fn note_photo_age(data: &DeviceData) {
    use std::sync::atomic::Ordering::Relaxed;
    if data.depth.snapshot_stamp.load(Relaxed) != data.depth.frame_seq.load(Relaxed) {
        data.depth.stale_photos.fetch_add(1, Relaxed);
    }
}

/// A foto precisa ser copiada agora, na hora dos efeitos?
fn copy_needed(data: &DeviceData, live: Option<super::Live>) -> bool {
    if data.depth.copied_frame.load(std::sync::atomic::Ordering::Relaxed) {
        return false;
    }
    // A imagem é MSAA? Então esta é a reserva: o ponto de captura (último passe conhecido)
    // não chegou neste quadro e o resolve sai aqui, uma vez, em vez de a foto ficar velha.
    let msaa = live.is_some_and(|l| l.samples > 1);
    if !msaa && !data.depth.copy_on() {
        return false;
    }
    // O ponto escolhido não deu para copiar neste quadro (uma consulta aberta no passe, no Rocket League), mas as limpezas provam que a cena
    // chegou inteira até aqui: a imagem do jogo é a mesma profundidade, e do quadro certo. Sem isto os efeitos ficavam com a foto parada
    // pelos quadros que a escolha automática leva para mudar.
    if live.is_some_and(|l| scene_is_whole(data, l.image)) {
        return true;
    }
    // Uma regra de ponto (limpeza ou passe) está ativa e a foto já existe: se a regra não copiou neste quadro (o jogo teve menos passes ou
    // limpezas), a foto do quadro anterior vale mais que a profundidade viva de agora, que já passou pelo que a regra quer evitar (a UI, outra
    // câmera, o "quadrado" do Haste). A cópia viva só preenche a primeira vez ou quando nenhuma regra vale. O passe de uma imagem MSAA não é
    // regra: é só o último conhecido.
    let rule_active = data.depth.snapshot_clear.load(std::sync::atomic::Ordering::Relaxed) != 0 || (!msaa && data.depth.snapshot_pass.load(std::sync::atomic::Ordering::Relaxed) != 0);
    !(rule_active && data.depth.snapshot_written.load(std::sync::atomic::Ordering::Relaxed))
}

/// As limpezas deste quadro dizem que a profundidade da cena está inteira na imagem? Só para a escolha automática: um passe ou uma limpeza que
/// a pessoa pediu é outro ponto do quadro.
fn scene_is_whole(data: &DeviceData, image: u64) -> bool {
    let pick = *data.depth.pick.lock_recover();
    if pick.pass.is_some() || pick.clear.is_some() {
        return false;
    }
    let frame = data.depth.frame.lock_recover();
    let (events, passes) = (frame.clear_events(image), frame.passes_of(image));
    // Um passe que recomeça a imagem pode não estar entre as limpezas: com ele, as contas de desenhos não provam nada.
    let after_the_clears = || super::observe::scene_pass(passes).is_none() && super::observe::drawn_after_the_clears(&events, passes.iter().map(|p| p.draws).sum());
    super::observe::scene_depth(&events) == super::observe::SceneDepth::Kept || after_the_clears()
}

/// O command buffer da imagem `index` do swapchain para o que a layer grava antes dos efeitos.
unsafe fn frame_commands(data: &DeviceData, family: u32, index: usize) -> Option<vk::CommandBuffer> {
    let device = &data.device;
    let mut slot = data.depth.frame_copier.lock_recover();
    unsafe {
        if let Some(old) = slot.take_if(|c| c.family != family) {
            device.destroy_command_pool(old.pool, None);
        }
        if slot.is_none() {
            let pool = device.create_command_pool(&vk::CommandPoolCreateInfo::default().queue_family_index(family).flags(vk::CommandPoolCreateFlags::RESET_COMMAND_BUFFER), None).ok()?;
            *slot = Some(FrameCopier { pool, family, buffers: Vec::new() });
        }
        let copier = slot.as_mut()?;
        while copier.buffers.len() <= index {
            let cbs = device.allocate_command_buffers(&vk::CommandBufferAllocateInfo::default().command_pool(copier.pool).command_buffer_count(1)).ok()?;
            if (data.set_loader_data)(device.handle(), cbs[0].as_raw() as *mut std::ffi::c_void) != vk::Result::SUCCESS {
                device.free_command_buffers(copier.pool, &cbs);
                return None;
            }
            copier.buffers.push(cbs[0]);
        }
        Some(copier.buffers[index])
    }
}

/// Libera a imagem da foto (ao destruir o dispositivo).
///
/// # Safety
/// A GPU não pode estar usando a imagem.
pub(super) unsafe fn destroy(data: &DeviceData) {
    for (old, _) in data.depth.retired.lock_recover().drain(..) {
        unsafe { free(&data.device, old) };
    }
    if let Some(s) = data.depth.snapshot.lock_recover().take() {
        unsafe { free(&data.device, s) };
    }
    if let Some(copier) = data.depth.frame_copier.lock_recover().take() {
        unsafe { data.device.destroy_command_pool(copier.pool, None) };
    }
    unsafe {
        super::coverage::destroy(data);
        super::resolve::destroy_resolver(data);
    }
}
