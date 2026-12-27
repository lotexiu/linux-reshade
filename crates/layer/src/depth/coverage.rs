//! Quanto da tela a profundidade do fim do quadro cobre.
//!
//! Há jogos que desenham uma cena, apagam a profundidade e desenham outra coisa por cima, na mesma imagem de cor. No A Hat in Time, no jogo,
//! essa outra coisa é a interface em 3D, e a cena que interessa é a primeira. Na seleção de save é uma cena inteira (a personagem e a sala),
//! e a primeira, a do título, fica escondida. Contar desenhos não separa os dois casos (15 e 49, no mesmo formato); o que separa é a tela que
//! a segunda ocupa. Então, só quando há uma segunda cena candidata (`observe::second_scene`), a layer lê alguns pontos da profundidade do fim
//! do quadro, junto dos efeitos, e a regra automática fica com ela se eles mostram uma cena que enche a tela.

use super::snapshot::Source;
use crate::state::DeviceData;
use ash::vk;
use std::sync::atomic::Ordering;
use vk_layer::guard::MutexRecover as _;

/// Os pontos lidos: uma grade de 16 por 9, no meio de cada célula.
const GRID: (u32, u32) = (16, 9);
pub(crate) const POINTS: usize = (GRID.0 * GRID.1) as usize;
/// Medições que podem estar na GPU ao mesmo tempo, uma por imagem do swapchain. Um swapchain com mais imagens só mede nas primeiras.
const SLOTS: usize = 8;
/// Bytes de uma medição no buffer: 4 por ponto, também para D16 (o deslocamento de uma cópia de profundidade é múltiplo de 4).
const SLOT_BYTES: u64 = POINTS as u64 * 4;
/// Com um resultado na mão, mede de novo a cada tantos quadros.
const EVERY: u64 = 4;
/// Um resultado mais velho que isto não vale (os efeitos ficaram desligados, por exemplo).
const STALE_FRAMES: u64 = 60;

/// O que os pontos mostram.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Coverage {
    /// Pontos com algo desenhado: nem 0 nem 1, os dois valores com que se limpa a profundidade.
    pub solid: u32,
    /// Quantos valores diferentes há entre eles.
    pub values: u32,
}

impl Coverage {
    /// Lê os pontos copiados da GPU.
    pub(crate) fn read(format: vk::Format, points: &[u32]) -> Self {
        let solid = |raw: &u32| match format {
            vk::Format::D16_UNORM | vk::Format::D16_UNORM_S8_UINT => Some(raw & 0xFFFF).filter(|v| (1..0xFFFF).contains(v)),
            // Os 8 bits de cima não têm valor definido.
            vk::Format::D24_UNORM_S8_UINT | vk::Format::X8_D24_UNORM_PACK32 => Some(raw & 0xFF_FFFF).filter(|v| (1..0xFF_FFFF).contains(v)),
            _ => Some(*raw).filter(|v| (f32::from_bits(*v) > 0.0) && (f32::from_bits(*v) < 1.0)),
        };
        let mut found: Vec<u32> = points.iter().filter_map(solid).collect();
        let solid = found.len() as u32;
        found.sort_unstable();
        found.dedup();
        Self { solid, values: found.len() as u32 }
    }

    /// É uma cena que enche a tela? Pede quase todos os pontos (e aceita bem menos para continuar valendo) e relevo: um painel da interface que
    /// escreve profundidade enche a tela com um valor só.
    pub(crate) fn fills(self, already: bool) -> bool {
        let percent = if already { 70 } else { 90 };
        self.solid * 100 >= POINTS as u32 * percent && self.values >= 12
    }
}

/// A medição em curso, por dispositivo.
#[derive(Default)]
pub(crate) struct Watch {
    /// A imagem que tem uma segunda cena candidata neste momento.
    wanted: Option<ipc::DepthSignature>,
    /// O último resultado dela.
    last: Option<Coverage>,
    fills: bool,
}

impl Watch {
    /// Um quadro: `wanted` é a imagem com uma segunda cena candidata, se há. Devolve se a segunda cena é a que se vê.
    pub(crate) fn step(&mut self, wanted: Option<ipc::DepthSignature>) -> bool {
        if self.wanted != wanted {
            *self = Self { wanted, ..Self::default() };
        }
        self.fills
    }

    fn learn(&mut self, signature: ipc::DepthSignature, coverage: Coverage) {
        if self.wanted == Some(signature) {
            self.fills = coverage.fills(self.fills);
            self.last = Some(coverage);
        }
    }

    /// Para o diagnóstico.
    pub(crate) fn text(&self) -> String {
        match (self.wanted, self.last) {
            (None, _) => "não medida (sem segunda cena)".into(),
            (Some(_), None) => "medindo".into(),
            (Some(_), Some(c)) => format!("{} de {POINTS} pontos, {} valores{}", c.solid, c.values, if self.fills { " (é a cena que se vê)" } else { "" }),
        }
    }
}

/// O buffer que recebe os pontos.
pub(crate) struct Probe {
    buffer: vk::Buffer,
    memory: vk::DeviceMemory,
    mapped: *const u32,
    /// O que está na GPU em cada parte do buffer: a imagem, o formato e o quadro.
    pending: [Option<(ipc::DepthSignature, vk::Format, u64)>; SLOTS],
}

// SAFETY: `mapped` aponta para memória do Vulkan mapeada enquanto o `Probe` vive; quem o usa tem o `Mutex` que o guarda.
unsafe impl Send for Probe {}

impl Probe {
    unsafe fn new(data: &DeviceData) -> Option<Self> {
        let device = &data.device;
        let wanted = vk::MemoryPropertyFlags::HOST_VISIBLE | vk::MemoryPropertyFlags::HOST_COHERENT;
        unsafe {
            let buffer = device.create_buffer(&vk::BufferCreateInfo::default().size(SLOT_BYTES * SLOTS as u64).usage(vk::BufferUsageFlags::TRANSFER_DST), None).ok()?;
            let needs = device.get_buffer_memory_requirements(buffer);
            let kind = (0..data.memory.memory_type_count).find(|&i| needs.memory_type_bits & (1 << i) != 0 && data.memory.memory_types[i as usize].property_flags.contains(wanted));
            let memory = kind.and_then(|kind| device.allocate_memory(&vk::MemoryAllocateInfo::default().allocation_size(needs.size).memory_type_index(kind), None).ok());
            let Some(memory) = memory else {
                device.destroy_buffer(buffer, None);
                return None;
            };
            let mapped = device.bind_buffer_memory(buffer, memory, 0).and_then(|()| device.map_memory(memory, 0, vk::WHOLE_SIZE, vk::MemoryMapFlags::empty()));
            let Ok(mapped) = mapped else {
                device.destroy_buffer(buffer, None);
                device.free_memory(memory, None);
                return None;
            };
            Some(Self { buffer, memory, mapped: mapped as *const u32, pending: [None; SLOTS] })
        }
    }
}

/// Recolhe a medição que a imagem `index` do swapchain levou da última vez.
///
/// # Safety
/// `data.device` válido; a fence de `index` já foi esperada.
pub(super) unsafe fn collect(data: &DeviceData, index: usize) {
    let mut probe = data.depth.probe.lock_recover();
    let Some((probe, (signature, format, frame))) = probe.as_mut().and_then(|p| p.pending.get_mut(index)?.take().map(|taken| (p, taken))) else { return };
    if data.depth.frame_seq.load(Ordering::Relaxed).saturating_sub(frame) > STALE_FRAMES {
        return;
    }
    let points: [u32; POINTS] = std::array::from_fn(|i| unsafe { probe.mapped.add(index * POINTS + i).read_volatile() });
    data.depth.coverage.lock_recover().learn(signature, Coverage::read(format, &points));
}

/// A imagem a medir neste quadro, se é hora.
pub(super) fn due(data: &DeviceData, index: usize) -> Option<ipc::DepthSignature> {
    let watch = data.depth.coverage.lock_recover();
    let signature = watch.wanted?;
    (index < SLOTS && (watch.last.is_none() || data.depth.frame_seq.load(Ordering::Relaxed).is_multiple_of(EVERY))).then_some(signature)
}

/// Grava a leitura dos pontos, deixando a imagem do jogo no layout em que estava.
///
/// # Safety
/// `cmd` em gravação, fora de um passe; `source` é uma imagem de uma amostra com `TRANSFER_SRC`, no layout dito.
pub(super) unsafe fn record(data: &DeviceData, cmd: vk::CommandBuffer, source: &Source, signature: ipc::DepthSignature, index: usize) {
    let mut slot = data.depth.probe.lock_recover();
    if slot.is_none() {
        *slot = unsafe { Probe::new(data) };
    }
    let Some(probe) = slot.as_mut() else { return };
    let regions: [vk::BufferImageCopy; POINTS] = std::array::from_fn(|i| {
        let (x, y) = (i as u32 % GRID.0, i as u32 / GRID.0);
        let middle = |cell: u32, cells: u32, size: u32| ((2 * cell + 1) * size / (2 * cells)) as i32;
        vk::BufferImageCopy {
            buffer_offset: index as u64 * SLOT_BYTES + i as u64 * 4,
            image_subresource: vk::ImageSubresourceLayers { aspect_mask: vk::ImageAspectFlags::DEPTH, mip_level: 0, base_array_layer: 0, layer_count: 1 },
            image_offset: vk::Offset3D { x: middle(x, GRID.0, source.width), y: middle(y, GRID.1, source.height), z: 0 },
            image_extent: vk::Extent3D { width: 1, height: 1, depth: 1 },
            ..Default::default()
        }
    });
    let (all, transfer, host) = (vk::PipelineStageFlags::ALL_COMMANDS, vk::PipelineStageFlags::TRANSFER, vk::PipelineStageFlags::HOST);
    let memory = vk::AccessFlags::MEMORY_READ | vk::AccessFlags::MEMORY_WRITE;
    let reading = vk::ImageLayout::TRANSFER_SRC_OPTIMAL;
    let barrier = |old: vk::ImageLayout, new: vk::ImageLayout, from: vk::AccessFlags, to: vk::AccessFlags| {
        vk::ImageMemoryBarrier::default()
            .image(source.image)
            .old_layout(old)
            .new_layout(new)
            .src_access_mask(from)
            .dst_access_mask(to)
            .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
            .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
            .subresource_range(vk::ImageSubresourceRange { aspect_mask: super::snapshot::aspect(source.format), level_count: 1, layer_count: 1, ..Default::default() })
    };
    let to_host = vk::BufferMemoryBarrier::default()
        .buffer(probe.buffer)
        .offset(index as u64 * SLOT_BYTES)
        .size(SLOT_BYTES)
        .src_access_mask(vk::AccessFlags::TRANSFER_WRITE)
        .dst_access_mask(vk::AccessFlags::HOST_READ)
        .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
        .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED);
    unsafe {
        data.device.cmd_pipeline_barrier(cmd, all, transfer, vk::DependencyFlags::empty(), &[], &[], &[barrier(source.layout, reading, memory, vk::AccessFlags::TRANSFER_READ)]);
        data.device.cmd_copy_image_to_buffer(cmd, source.image, reading, probe.buffer, &regions);
        data.device.cmd_pipeline_barrier(cmd, transfer, all | host, vk::DependencyFlags::empty(), &[], &[to_host], &[barrier(reading, source.layout, vk::AccessFlags::TRANSFER_READ, memory)]);
    }
    probe.pending[index] = Some((signature, source.format, data.depth.frame_seq.load(Ordering::Relaxed)));
}

/// # Safety
/// A GPU não pode estar usando o buffer.
pub(super) unsafe fn destroy(data: &DeviceData) {
    if let Some(probe) = data.depth.probe.lock_recover().take() {
        unsafe {
            data.device.destroy_buffer(probe.buffer, None);
            data.device.free_memory(probe.memory, None);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_cleared_point_is_not_solid_in_any_format() {
        let read = |format, points: &[u32]| Coverage::read(format, points);
        // O estêncil, ou lixo, nos bits de cima do D24 não conta.
        assert_eq!(read(vk::Format::D24_UNORM_S8_UINT, &[0xFFFF_FFFF, 0xAB00_0000, 0xAB12_3456, 0xCD12_3456, 0x0012_3457]), Coverage { solid: 3, values: 2 });
        assert_eq!(read(vk::Format::D16_UNORM, &[0xFFFF, 0, 0x0001_1234, 0x0002_1235]), Coverage { solid: 2, values: 2 });
        assert_eq!(read(vk::Format::D32_SFLOAT_S8_UINT, &[1f32.to_bits(), 0f32.to_bits(), 0.5f32.to_bits(), f32::NAN.to_bits()]), Coverage { solid: 1, values: 1 });
    }

    #[test]
    fn a_scene_fills_the_screen_and_a_flat_panel_or_a_small_interface_does_not() {
        let points = POINTS as u32;
        assert!(Coverage { solid: points, values: 40 }.fills(false));
        assert!(!Coverage { solid: points, values: 1 }.fills(false), "um painel liso");
        assert!(!Coverage { solid: points / 4, values: 30 }.fills(false), "interface em 3D num canto");
        // Entre os dois limites vale o que já valia.
        let middle = Coverage { solid: points * 8 / 10, values: 40 };
        assert!(!middle.fills(false) && middle.fills(true));
    }

    #[test]
    fn a_measure_only_counts_for_the_image_that_still_has_a_second_scene() {
        let info = super::super::ImageInfo { width: 1920, height: 1080, format: 129, samples: 1, sampled: true, usage: 0, mip_levels: 1, array_layers: 1 };
        let (one, other) = (info.signature(), super::super::ImageInfo { width: 1280, ..info }.signature());
        let full = Coverage { solid: POINTS as u32, values: 40 };
        let mut watch = Watch::default();
        assert!(!watch.step(Some(one)));
        watch.learn(other, full);
        assert!(!watch.step(Some(one)), "era de outra imagem");
        watch.learn(one, full);
        assert!(watch.step(Some(one)));
        assert!(!watch.step(None), "a segunda cena sumiu");
        assert!(!watch.step(Some(one)), "e precisa ser medida de novo");
    }
}
