//! Gravação do command buffer de uma imagem do alvo: a coreografia de layouts do frame, a cópia
//! amostrável e a execução dos passes em ordem.

use super::{MipChain, PassRes, Place, pipeline::Output};
use crate::image::{ALL_LEVELS, COLOR_RANGE};
use ash::vk;

/// A imagem de profundidade do jogo que os passes amostram: vai ao layout de leitura antes e volta depois.
#[derive(Clone, Copy)]
pub struct DepthBarrier {
    pub image: vk::Image,
    /// O formato tem estêncil (a barreira nomeia os dois aspectos).
    pub stencil: bool,
    /// O layout em que a imagem está (e para o qual deve voltar).
    pub layout: vk::ImageLayout,
}

/// Contagem do trabalho gravado para um quadro (um command buffer de um efeito): quantas cópias de
/// imagem inteira, barreiras e desenhos a GPU recebe por quadro. É contagem do caminho gravado, não
/// tempo: serve para provar que um estreitamento tirou trabalho (e que ligar a medição não muda o
/// trabalho), sem prometer milissegundos — tempo só na GPU real, com a medição da layer.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FrameCounts {
    /// `vkCmdCopyImage` de tela cheia (frame -> cópia, entrada/saída da imagem de trabalho, espelho sRGB).
    pub copies: u32,
    /// Bytes copiados por quadro nessas cópias (4 bytes/pixel: os formatos de trabalho são de 8 bits/canal).
    pub copy_bytes: u64,
    /// Chamadas de `vkCmdPipelineBarrier` gravadas.
    pub barrier_calls: u32,
    /// Barreiras de imagem dentro dessas chamadas (uma chamada pode levar várias).
    pub image_barriers: u32,
    /// Chamadas com estágio `ALL_COMMANDS` dos dois lados (a barreira global e as transições largas).
    pub global_barriers: u32,
    /// `vkCmdBlitImage` (geração de mipmaps).
    pub blits: u32,
    /// Desenhos e despachos de compute.
    pub draws: u32,
    /// Carimbos de tempo gravados (só com o perfil por passe ligado; não são cópia nem barreira).
    pub timestamps: u32,
}

impl FrameCounts {
    pub fn add(&mut self, other: FrameCounts) {
        self.copies += other.copies;
        self.copy_bytes += other.copy_bytes;
        self.barrier_calls += other.barrier_calls;
        self.image_barriers += other.image_barriers;
        self.global_barriers += other.global_barriers;
        self.blits += other.blits;
        self.draws += other.draws;
        self.timestamps += other.timestamps;
    }
}

/// O que a gravação precisa saber, sem emprestar o `Effect` inteiro.
pub struct Recording<'a> {
    pub device: &'a ash::Device,
    pub passes: &'a [PassRes],
    /// Cópia UNORM do frame, se algum passe amostra `COLOR` sem sRGB.
    pub copy: Option<vk::Image>,
    /// Cópia sRGB do frame, se algum sampler lê o frame com `SRGBTexture`.
    pub copy_srgb: Option<vk::Image>,
    /// Espelho sRGB do frame, se algum passe escreve com `SRGBWriteEnable`.
    pub shadow: Option<vk::Image>,
    /// Imagem de trabalho quando o alvo é sRGB: os passes a usam no lugar do frame, que só recebe a cópia dos bytes.
    pub work: Option<vk::Image>,
    /// Quem traz os bytes do frame para `work` e quem os devolve.
    pub place: Place,
    pub depth: Option<DepthBarrier>,
    pub frame: vk::Image,
    pub frame_extent: vk::Extent2D,
    pub rest_layout: vk::ImageLayout,
    /// `sets0[index]` quando o efeito tem uniforms; vazio quando não tem.
    pub set0: Option<vk::DescriptorSet>,
    /// Carimbos de tempo por passe (só para diagnóstico: ver `Effect::pass_times`).
    pub profile: Option<vk::QueryPool>,
}

/// Os carimbos de um efeito de `passes` passes: um antes da cópia de entrada; três por passe (abre, fim das cópias que o preparam, fim do
/// desenho); um depois do último passe; e um depois da cópia de volta.
pub(super) fn profile_stamps(passes: usize) -> u32 {
    3 * passes as u32 + 3
}

/// O Vulkan garante no mínimo 4 anexos de cor e as GPUs de mesa dão 8, que é também o limite do ReShade (`RenderTarget0..7`).
const MAX_COLOR_ATTACHMENTS: usize = 8;

/// Quantas barreiras de imagem cabem na pilha numa chamada (a gravação roda a cada quadro e não deve alocar no caso comum).
const STACK_BARRIERS: usize = 8;

/// Chama `f` com as barreiras de `count` imagens, na pilha quando cabem.
fn with_barriers(count: usize, make: impl Fn(usize) -> vk::ImageMemoryBarrier<'static>, f: impl FnOnce(&[vk::ImageMemoryBarrier<'static>])) {
    if count <= STACK_BARRIERS {
        let mut stack = [vk::ImageMemoryBarrier::default(); STACK_BARRIERS];
        for (i, slot) in stack.iter_mut().take(count).enumerate() {
            *slot = make(i);
        }
        f(&stack[..count]);
    } else {
        f(&(0..count).map(make).collect::<Vec<_>>());
    }
}

/// Estágios e acessos que cada layout implica, para as barreiras de transição.
fn scope(layout: vk::ImageLayout, destination: bool) -> (vk::PipelineStageFlags, vk::AccessFlags) {
    use vk::{AccessFlags as A, ImageLayout as L, PipelineStageFlags as S};
    match layout {
        L::UNDEFINED => (S::TOP_OF_PIPE, A::empty()),
        L::TRANSFER_SRC_OPTIMAL => (S::TRANSFER, A::TRANSFER_READ),
        L::TRANSFER_DST_OPTIMAL => (S::TRANSFER, A::TRANSFER_WRITE),
        L::COLOR_ATTACHMENT_OPTIMAL => (S::COLOR_ATTACHMENT_OUTPUT, A::COLOR_ATTACHMENT_READ | A::COLOR_ATTACHMENT_WRITE),
        L::SHADER_READ_ONLY_OPTIMAL => (S::VERTEX_SHADER | S::FRAGMENT_SHADER | S::COMPUTE_SHADER, A::SHADER_READ),
        // Imagem apresentável: chega já visível (o semáforo de espera cobre) e sai para a apresentação.
        L::PRESENT_SRC_KHR if destination => (S::BOTTOM_OF_PIPE, A::empty()),
        L::PRESENT_SRC_KHR => (S::TOP_OF_PIPE, A::empty()),
        _ => (S::ALL_COMMANDS, A::MEMORY_READ | A::MEMORY_WRITE),
    }
}

unsafe fn transition(device: &ash::Device, cb: vk::CommandBuffer, image: vk::Image, old: vk::ImageLayout, new: vk::ImageLayout, counts: &mut FrameCounts) {
    // Já está no layout: a visibilidade vem da barreira global do começo do efeito (frame em repouso
    // em TRANSFER_SRC) ou da transição que acabou de pôr a imagem de trabalho em TRANSFER_SRC.
    // Outros layouts iguais (TRANSFER_DST, por exemplo) NÃO são pulados: entre duas escritas de
    // transferência na mesma imagem a dependência de memória é esta barreira.
    if old == new && new == vk::ImageLayout::TRANSFER_SRC_OPTIMAL {
        return;
    }
    let (src_stage, src_access) = scope(old, false);
    let (dst_stage, dst_access) = scope(new, true);
    let barrier = vk::ImageMemoryBarrier::default()
        .image(image)
        .old_layout(old)
        .new_layout(new)
        .src_access_mask(src_access)
        .dst_access_mask(dst_access)
        .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
        .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
        .subresource_range(COLOR_RANGE);
    counts.barrier_calls += 1;
    counts.image_barriers += 1;
    if src_stage == vk::PipelineStageFlags::ALL_COMMANDS && dst_stage == vk::PipelineStageFlags::ALL_COMMANDS {
        counts.global_barriers += 1;
    }
    unsafe {
        device.cmd_pipeline_barrier(cb, src_stage, dst_stage, vk::DependencyFlags::empty(), &[], &[], &[barrier]);
    }
}

/// Várias transições de uma vez numa chamada só, quando os estágios coincidem (as cópias UNORM e
/// sRGB entram e saem juntas; a entrada da imagem de trabalho idem). Estágios diferentes: uma a uma.
unsafe fn transitions(device: &ash::Device, cb: vk::CommandBuffer, list: &[(vk::Image, vk::ImageLayout, vk::ImageLayout)], counts: &mut FrameCounts) {
    let scope_of = |&(_, old, new): &(vk::Image, vk::ImageLayout, vk::ImageLayout)| (scope(old, false), scope(new, true));
    let needed = |&&(_, old, new): &&(vk::Image, vk::ImageLayout, vk::ImageLayout)| !(old == new && new == vk::ImageLayout::TRANSFER_SRC_OPTIMAL);
    let Some(first) = list.iter().find(needed).map(scope_of) else { return };
    // Uma transição dispensável no meio da lista também cai aqui: `transition` a pula.
    if list.iter().any(|t| !needed(&t) || scope_of(t) != first) {
        for &(image, old, new) in list {
            unsafe { transition(device, cb, image, old, new, counts) };
        }
        return;
    }
    let ((src_stage, src_access), (dst_stage, dst_access)) = first;
    counts.barrier_calls += 1;
    counts.image_barriers += list.len() as u32;
    if src_stage == vk::PipelineStageFlags::ALL_COMMANDS && dst_stage == vk::PipelineStageFlags::ALL_COMMANDS {
        counts.global_barriers += 1;
    }
    let barrier = |i: usize| {
        let (image, old, new) = list[i];
        vk::ImageMemoryBarrier::default()
            .image(image)
            .old_layout(old)
            .new_layout(new)
            .src_access_mask(src_access)
            .dst_access_mask(dst_access)
            .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
            .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
            .subresource_range(COLOR_RANGE)
    };
    with_barriers(list.len(), barrier, |barriers| unsafe {
        device.cmd_pipeline_barrier(cb, src_stage, dst_stage, vk::DependencyFlags::empty(), &[], &[], barriers);
    });
}

unsafe fn depth_transition(device: &ash::Device, cb: vk::CommandBuffer, d: &DepthBarrier, old: vk::ImageLayout, new: vk::ImageLayout, counts: &mut FrameCounts) {
    // A foto da layer já está no layout de leitura e volta para ele: transição do layout para ele
    // mesmo, duas por etapa e por quadro. A visibilidade da cópia/resolve que a escreveu vem das
    // barreiras dela (destino ALL_COMMANDS) e da barreira global do efeito; entre etapas é
    // leitura->leitura. Com a imagem do jogo (layout de anexo) as transições continuam.
    if old == new {
        return;
    }
    let aspect = if d.stencil { vk::ImageAspectFlags::DEPTH | vk::ImageAspectFlags::STENCIL } else { vk::ImageAspectFlags::DEPTH };
    // Entrando em leitura: quem escreveu foi o jogo (estágio desconhecido, ALL) e quem lê é shader
    // (vértice/fragmento/compute — os bindings declaram os três). Saindo: o inverso, porque o próximo
    // uso do jogo é desconhecido. Estreitar o lado do jogo seria sync intermitente.
    let shader = vk::PipelineStageFlags::VERTEX_SHADER | vk::PipelineStageFlags::FRAGMENT_SHADER | vk::PipelineStageFlags::COMPUTE_SHADER;
    let (src_stage, src_access, dst_stage, dst_access) = if new == vk::ImageLayout::DEPTH_STENCIL_READ_ONLY_OPTIMAL {
        (vk::PipelineStageFlags::ALL_COMMANDS, vk::AccessFlags::MEMORY_READ | vk::AccessFlags::MEMORY_WRITE, shader, vk::AccessFlags::SHADER_READ)
    } else {
        (shader, vk::AccessFlags::SHADER_READ, vk::PipelineStageFlags::ALL_COMMANDS, vk::AccessFlags::MEMORY_READ | vk::AccessFlags::MEMORY_WRITE)
    };
    let barrier = vk::ImageMemoryBarrier::default()
        .image(d.image)
        .old_layout(old)
        .new_layout(new)
        .src_access_mask(src_access)
        .dst_access_mask(dst_access)
        .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
        .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
        .subresource_range(vk::ImageSubresourceRange { aspect_mask: aspect, base_mip_level: 0, level_count: 1, base_array_layer: 0, layer_count: 1 });
    counts.barrier_calls += 1;
    counts.image_barriers += 1;
    unsafe {
        device.cmd_pipeline_barrier(cb, src_stage, dst_stage, vk::DependencyFlags::empty(), &[], &[], &[barrier]);
    }
}

/// Gera os níveis de mipmap de uma textura que um passe acabou de escrever (o nível 0 chega em
/// `SHADER_READ_ONLY_OPTIMAL`, como o render pass o deixa) e a devolve a esse layout, em todos os níveis.
pub(super) unsafe fn generate_mips(device: &ash::Device, cb: vk::CommandBuffer, chain: &MipChain, counts: &mut FrameCounts) {
    use vk::{AccessFlags as A, ImageLayout as L, PipelineStageFlags as S};
    let range = |base: u32, count: u32| vk::ImageSubresourceRange { base_mip_level: base, level_count: count, ..COLOR_RANGE };
    let barrier = |range: vk::ImageSubresourceRange, old: L, new: L, src_access: A, dst_access: A| {
        vk::ImageMemoryBarrier::default()
            .image(chain.image)
            .old_layout(old)
            .new_layout(new)
            .src_access_mask(src_access)
            .dst_access_mask(dst_access)
            .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
            .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
            .subresource_range(range)
    };
    let mut emit = |src_stage: S, dst_stage: S, barriers: &[vk::ImageMemoryBarrier<'_>]| {
        counts.barrier_calls += 1;
        counts.image_barriers += barriers.len() as u32;
        unsafe {
            device.cmd_pipeline_barrier(cb, src_stage, dst_stage, vk::DependencyFlags::empty(), &[], &[], barriers);
        }
    };
    let last = chain.levels - 1;
    // Quem escreveu o nível 0 pode ser desenho, compute ou a inicialização (ALL); os blits são
    // transferência, e quem lê depois é shader (vértice/fragmento/compute).
    emit(
        S::ALL_COMMANDS,
        S::TRANSFER,
        &[
            barrier(range(0, 1), L::SHADER_READ_ONLY_OPTIMAL, L::TRANSFER_SRC_OPTIMAL, A::MEMORY_READ | A::MEMORY_WRITE, A::TRANSFER_READ),
            barrier(range(1, last), L::UNDEFINED, L::TRANSFER_DST_OPTIMAL, A::empty(), A::TRANSFER_WRITE),
        ],
    );
    let size = |level: u32| vk::Offset3D { x: (chain.extent.width >> level).max(1) as i32, y: (chain.extent.height >> level).max(1) as i32, z: 1 };
    let layers = |level: u32| vk::ImageSubresourceLayers { aspect_mask: vk::ImageAspectFlags::COLOR, mip_level: level, base_array_layer: 0, layer_count: 1 };
    for level in 1..=last {
        if level > 1 {
            emit(S::TRANSFER, S::TRANSFER, &[barrier(range(level - 1, 1), L::TRANSFER_DST_OPTIMAL, L::TRANSFER_SRC_OPTIMAL, A::TRANSFER_WRITE, A::TRANSFER_READ)]);
        }
        let blit = vk::ImageBlit::default()
            .src_subresource(layers(level - 1))
            .src_offsets([vk::Offset3D::default(), size(level - 1)])
            .dst_subresource(layers(level))
            .dst_offsets([vk::Offset3D::default(), size(level)]);
        counts.blits += 1;
        unsafe {
            device.cmd_blit_image(
                cb,
                chain.image,
                L::TRANSFER_SRC_OPTIMAL,
                chain.image,
                L::TRANSFER_DST_OPTIMAL,
                &[blit],
                if chain.linear { vk::Filter::LINEAR } else { vk::Filter::NEAREST },
            );
        }
    }
    emit(
        S::TRANSFER,
        S::VERTEX_SHADER | S::FRAGMENT_SHADER | S::COMPUTE_SHADER,
        &[
            barrier(range(0, last), L::TRANSFER_SRC_OPTIMAL, L::SHADER_READ_ONLY_OPTIMAL, A::TRANSFER_READ, A::SHADER_READ),
            barrier(range(last, 1), L::TRANSFER_DST_OPTIMAL, L::SHADER_READ_ONLY_OPTIMAL, A::TRANSFER_WRITE, A::SHADER_READ),
        ],
    );
}

/// Grava os comandos de `rec` em `cb` para a imagem `index`. `usage`: `ONE_TIME_SUBMIT` na gravação de cada quadro, vazio na da
/// criação (que pode ser enviada mais de uma vez).
///
/// # Safety
/// `cb` fora de execução, num pool que permite regravar um a um; os handles de `rec` válidos.
pub unsafe fn record(rec: &Recording<'_>, cb: vk::CommandBuffer, index: usize, usage: vk::CommandBufferUsageFlags) -> Result<FrameCounts, vk::Result> {
    let device = rec.device;
    let mut counts = FrameCounts::default();
    let frame_bytes = u64::from(rec.frame_extent.width) * u64::from(rec.frame_extent.height) * 4;
    unsafe {
        device.begin_command_buffer(cb, &vk::CommandBufferBeginInfo::default().flags(usage))?;

        // Ordena este trabalho contra TUDO que veio antes na fila (o frame anterior do efeito
        // inclusive): é o que permite compartilhar entre frames a cópia e as texturas intermediárias.
        // A origem continua ALL (o que veio antes é do jogo ou de outro efeito); o destino são só os
        // estágios que um efeito usa — transferência, desenho (vértice/fragmento/anexo) e compute.
        let memory = vk::MemoryBarrier::default()
            .src_access_mask(vk::AccessFlags::MEMORY_READ | vk::AccessFlags::MEMORY_WRITE)
            .dst_access_mask(vk::AccessFlags::MEMORY_READ | vk::AccessFlags::MEMORY_WRITE);
        counts.barrier_calls += 1;
        device.cmd_pipeline_barrier(
            cb,
            vk::PipelineStageFlags::ALL_COMMANDS,
            vk::PipelineStageFlags::TRANSFER
                | vk::PipelineStageFlags::VERTEX_SHADER
                | vk::PipelineStageFlags::FRAGMENT_SHADER
                | vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT
                | vk::PipelineStageFlags::COMPUTE_SHADER,
            vk::DependencyFlags::empty(),
            &[memory],
            &[],
            &[],
        );

        let stamp = |n: usize, counts: &mut FrameCounts| {
            if let Some(pool) = rec.profile {
                counts.timestamps += 1;
                device.cmd_write_timestamp(cb, vk::PipelineStageFlags::BOTTOM_OF_PIPE, pool, n as u32);
            }
        };
        if let Some(pool) = rec.profile {
            device.cmd_reset_query_pool(cb, pool, 0, profile_stamps(rec.passes.len()));
        }
        stamp(0, &mut counts);

        // Com imagem de trabalho (alvo sRGB), o "frame" dos passes é ela: a primeira etapa da cadeia copia os bytes do alvo para ela
        // e a última os devolve. Copiar entre formatos UNORM e sRGB de mesmo tamanho não converte nada. Entre as etapas ela repousa em
        // `TRANSFER_SRC`, e o que uma escreveu chega à seguinte pela barreira global acima.
        let layers0 = vk::ImageSubresourceLayers { aspect_mask: vk::ImageAspectFlags::COLOR, mip_level: 0, base_array_layer: 0, layer_count: 1 };
        let extent3 = vk::Extent3D { width: rec.frame_extent.width, height: rec.frame_extent.height, depth: 1 };
        let whole0 = vk::ImageCopy::default().src_subresource(layers0).dst_subresource(layers0).extent(extent3);
        let (frame, rest_layout) = match rec.work {
            Some(work) if !rec.place.first => (work, vk::ImageLayout::TRANSFER_SRC_OPTIMAL),
            Some(work) => {
                transitions(device, cb, &[(rec.frame, rec.rest_layout, vk::ImageLayout::TRANSFER_SRC_OPTIMAL), (work, vk::ImageLayout::UNDEFINED, vk::ImageLayout::TRANSFER_DST_OPTIMAL)], &mut counts);
                counts.copies += 1;
                counts.copy_bytes += frame_bytes;
                device.cmd_copy_image(cb, rec.frame, vk::ImageLayout::TRANSFER_SRC_OPTIMAL, work, vk::ImageLayout::TRANSFER_DST_OPTIMAL, &[whole0]);
                transition(device, cb, work, vk::ImageLayout::TRANSFER_DST_OPTIMAL, vk::ImageLayout::TRANSFER_SRC_OPTIMAL, &mut counts);
                (work, vk::ImageLayout::TRANSFER_SRC_OPTIMAL)
            }
            None => (rec.frame, rec.rest_layout),
        };
        // A profundidade do jogo fica em layout de leitura enquanto os passes a amostram e volta ao que era depois.
        if let Some(d) = &rec.depth
            && rec.passes.iter().any(|p| p.samples_depth)
        {
            depth_transition(device, cb, d, d.layout, vk::ImageLayout::DEPTH_STENCIL_READ_ONLY_OPTIMAL, &mut counts);
        }
        let mut frame_layout = rest_layout;
        let mut copy_valid = [false; 2]; // [UNORM, sRGB]: cada variante só é copiada quando um passe a lê
        let layers = vk::ImageSubresourceLayers { aspect_mask: vk::ImageAspectFlags::COLOR, mip_level: 0, base_array_layer: 0, layer_count: 1 };

        let whole = vk::ImageCopy::default()
            .src_subresource(layers)
            .dst_subresource(layers)
            .extent(vk::Extent3D { width: rec.frame_extent.width, height: rec.frame_extent.height, depth: 1 });

        for (k, pass) in rec.passes.iter().enumerate() {
            // Um carimbo marca o fim de tudo o que veio antes dele (ver `profile_stamps`).
            stamp(3 * k + 1, &mut counts);
            // A cópia do frame precisa refletir o que os passes anteriores escreveram nele. Só a
            // variante que este passe lê é copiada (UNORM e/ou sRGB): copiar a outra é banda à toa.
            let wanted = [(pass.samples_color_unorm, rec.copy), (pass.samples_color_srgb, rec.copy_srgb)];
            if wanted.iter().zip(copy_valid).any(|((need, _), valid)| *need && !valid) {
                transition(device, cb, frame, frame_layout, vk::ImageLayout::TRANSFER_SRC_OPTIMAL, &mut counts);
                frame_layout = vk::ImageLayout::TRANSFER_SRC_OPTIMAL;
                let (mut images, mut count) = ([vk::Image::null(); 2], 0);
                for (i, (need, copy)) in wanted.into_iter().enumerate() {
                    if need && !copy_valid[i] {
                        copy_valid[i] = true;
                        images[count] = copy.expect("a variante pedida foi alocada na construção");
                        count += 1;
                    }
                }
                transitions(device, cb, &images.map(|c| (c, vk::ImageLayout::UNDEFINED, vk::ImageLayout::TRANSFER_DST_OPTIMAL))[..count], &mut counts);
                for &copy in &images[..count] {
                    counts.copies += 1;
                    counts.copy_bytes += frame_bytes;
                    device.cmd_copy_image(cb, frame, vk::ImageLayout::TRANSFER_SRC_OPTIMAL, copy, vk::ImageLayout::TRANSFER_DST_OPTIMAL, &[whole]);
                }
                transitions(device, cb, &images.map(|c| (c, vk::ImageLayout::TRANSFER_DST_OPTIMAL, vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL))[..count], &mut counts);
            }

            if let Some(c) = &pass.compute {
                stamp(3 * k + 2, &mut counts);
                record_compute(device, cb, pass, c, rec.set0, &mut counts);
                stamp(3 * k + 3, &mut counts);
                for chain in &pass.mips {
                    generate_mips(device, cb, chain, &mut counts);
                }
                continue;
            }

            let shadow = if pass.srgb_shadow { rec.shadow } else { None };
            if let Some(shadow) = shadow {
                // O passe desenha no espelho sRGB (a GPU codifica ao escrever); o conteúdo atual do frame, se o
                // passe precisa dele, entra como cópia de bytes.
                if pass.preserves_frame {
                    if frame_layout != vk::ImageLayout::TRANSFER_SRC_OPTIMAL {
                        transition(device, cb, frame, frame_layout, vk::ImageLayout::TRANSFER_SRC_OPTIMAL, &mut counts);
                        frame_layout = vk::ImageLayout::TRANSFER_SRC_OPTIMAL;
                    }
                    transition(device, cb, shadow, vk::ImageLayout::UNDEFINED, vk::ImageLayout::TRANSFER_DST_OPTIMAL, &mut counts);
                    counts.copies += 1;
                    counts.copy_bytes += frame_bytes;
                    device.cmd_copy_image(cb, frame, vk::ImageLayout::TRANSFER_SRC_OPTIMAL, shadow, vk::ImageLayout::TRANSFER_DST_OPTIMAL, &[whole]);
                    transition(device, cb, shadow, vk::ImageLayout::TRANSFER_DST_OPTIMAL, vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL, &mut counts);
                }
            } else if pass.output == Output::Frame && frame_layout != vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL {
                transition(device, cb, frame, frame_layout, vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL, &mut counts);
                frame_layout = vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL;
            }

            stamp(3 * k + 2, &mut counts);
            let framebuffer = match pass.output {
                Output::Frame if shadow.is_some() => pass.framebuffers[0],
                Output::Frame => pass.framebuffers[index],
                Output::Textures => pass.framebuffers[0],
            };
            let area = vk::Rect2D { offset: vk::Offset2D::default(), extent: pass.extent };
            let clears = [vk::ClearValue { color: vk::ClearColorValue { float32: [0.0; 4] } }; MAX_COLOR_ATTACHMENTS];
            device.cmd_begin_render_pass(
                cb,
                &vk::RenderPassBeginInfo::default()
                    .render_pass(pass.render_pass)
                    .framebuffer(framebuffer)
                    .render_area(area)
                    .clear_values(&clears[..pass.attachment_count.min(MAX_COLOR_ATTACHMENTS)]),
                vk::SubpassContents::INLINE,
            );
            device.cmd_bind_pipeline(cb, vk::PipelineBindPoint::GRAPHICS, pass.pipeline);
            device.cmd_set_viewport(
                cb,
                0,
                &[vk::Viewport {
                    x: 0.0,
                    y: 0.0,
                    width: pass.viewport[0] as f32,
                    height: pass.viewport[1] as f32,
                    min_depth: 0.0,
                    max_depth: 1.0,
                }],
            );
            device.cmd_set_scissor(cb, 0, &[area]);
            match rec.set0 {
                Some(set0) => device.cmd_bind_descriptor_sets(cb, vk::PipelineBindPoint::GRAPHICS, pass.pipeline_layout, 0, &[set0, pass.set1], &[]),
                None => device.cmd_bind_descriptor_sets(cb, vk::PipelineBindPoint::GRAPHICS, pass.pipeline_layout, 1, &[pass.set1], &[]),
            }
            counts.draws += 1;
            device.cmd_draw(cb, pass.num_vertices, 1, 0, 0);
            device.cmd_end_render_pass(cb);
            stamp(3 * k + 3, &mut counts);
            for chain in &pass.mips {
                generate_mips(device, cb, chain, &mut counts);
            }

            if let Some(shadow) = shadow {
                // Do espelho para o frame: cópia de bytes, sem conversão (já saíram codificados).
                transition(device, cb, shadow, vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL, vk::ImageLayout::TRANSFER_SRC_OPTIMAL, &mut counts);
                if frame_layout != vk::ImageLayout::TRANSFER_DST_OPTIMAL {
                    transition(device, cb, frame, frame_layout, vk::ImageLayout::TRANSFER_DST_OPTIMAL, &mut counts);
                    frame_layout = vk::ImageLayout::TRANSFER_DST_OPTIMAL;
                }
                counts.copies += 1;
                counts.copy_bytes += frame_bytes;
                device.cmd_copy_image(cb, shadow, vk::ImageLayout::TRANSFER_SRC_OPTIMAL, frame, vk::ImageLayout::TRANSFER_DST_OPTIMAL, &[whole]);
            }
            if pass.output == Output::Frame {
                copy_valid = [false; 2]; // o frame mudou: uma amostragem de COLOR depois precisa de cópia nova
            }
        }

        stamp(3 * rec.passes.len() + 1, &mut counts);
        if frame_layout != rest_layout {
            transition(device, cb, frame, frame_layout, rest_layout, &mut counts);
        }
        if let Some(d) = &rec.depth
            && rec.passes.iter().any(|p| p.samples_depth)
        {
            depth_transition(device, cb, d, vk::ImageLayout::DEPTH_STENCIL_READ_ONLY_OPTIMAL, d.layout, &mut counts);
        }
        if rec.work.is_some() && rec.place.last {
            // O resultado volta para a imagem do swapchain (que a primeira etapa deixou em `TRANSFER_SRC`) e ela segue para a apresentação.
            transition(device, cb, rec.frame, vk::ImageLayout::TRANSFER_SRC_OPTIMAL, vk::ImageLayout::TRANSFER_DST_OPTIMAL, &mut counts);
            counts.copies += 1;
            counts.copy_bytes += frame_bytes;
            device.cmd_copy_image(cb, frame, vk::ImageLayout::TRANSFER_SRC_OPTIMAL, rec.frame, vk::ImageLayout::TRANSFER_DST_OPTIMAL, &[whole0]);
            transition(device, cb, rec.frame, vk::ImageLayout::TRANSFER_DST_OPTIMAL, rec.rest_layout, &mut counts);
        }
        stamp(3 * rec.passes.len() + 2, &mut counts);
        device.end_command_buffer(cb)?;
        Ok(counts)
    }
}

/// Um passe de compute: as imagens que ele escreve vão a `GENERAL`, o despacho roda e elas voltam a ser lidas por amostragem.
unsafe fn record_compute(device: &ash::Device, cb: vk::CommandBuffer, pass: &super::PassRes, c: &super::ComputeRes, set0: Option<vk::DescriptorSet>, counts: &mut FrameCounts) {
    use vk::{AccessFlags as A, ImageLayout as L, PipelineStageFlags as S};
    // Entrando: quem escreveu antes pode ser desenho, transferência ou outro compute (ALL), quem
    // lê/escreve agora é o compute. Saindo: o compute entrega para o próximo uso, que pode ser
    // amostragem, anexo, transferência (mips) ou outro compute — destino ALL, origem estreita.
    let memory = vk::MemoryBarrier::default().src_access_mask(A::MEMORY_WRITE).dst_access_mask(A::SHADER_READ | A::SHADER_WRITE);
    let to = |old: L, new: L, src_access: A, dst_access: A| {
        move |i: usize| {
            vk::ImageMemoryBarrier::default()
                .image(c.images[i])
                .old_layout(old)
                .new_layout(new)
                .src_access_mask(src_access)
                .dst_access_mask(dst_access)
                .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                .subresource_range(ALL_LEVELS)
        }
    };
    unsafe {
        counts.barrier_calls += 1;
        counts.image_barriers += c.images.len() as u32;
        with_barriers(c.images.len(), to(L::SHADER_READ_ONLY_OPTIMAL, L::GENERAL, A::MEMORY_READ | A::MEMORY_WRITE, A::SHADER_READ | A::SHADER_WRITE), |images| {
            device.cmd_pipeline_barrier(cb, S::ALL_COMMANDS, S::COMPUTE_SHADER, vk::DependencyFlags::empty(), &[memory], &[], images);
        });
        device.cmd_bind_pipeline(cb, vk::PipelineBindPoint::COMPUTE, pass.pipeline);
        match set0 {
            Some(set0) => device.cmd_bind_descriptor_sets(cb, vk::PipelineBindPoint::COMPUTE, pass.pipeline_layout, 0, &[set0, pass.set1, c.set2], &[]),
            None => device.cmd_bind_descriptor_sets(cb, vk::PipelineBindPoint::COMPUTE, pass.pipeline_layout, 1, &[pass.set1, c.set2], &[]),
        }
        counts.draws += 1;
        device.cmd_dispatch(cb, c.dispatch[0], c.dispatch[1], c.dispatch[2]);
        counts.barrier_calls += 1;
        counts.image_barriers += c.images.len() as u32;
        let memory = vk::MemoryBarrier::default().src_access_mask(A::SHADER_WRITE).dst_access_mask(A::MEMORY_READ | A::MEMORY_WRITE);
        with_barriers(c.images.len(), to(L::GENERAL, L::SHADER_READ_ONLY_OPTIMAL, A::SHADER_READ | A::SHADER_WRITE, A::MEMORY_READ | A::MEMORY_WRITE), |images| {
            device.cmd_pipeline_barrier(cb, S::COMPUTE_SHADER, S::ALL_COMMANDS, vk::DependencyFlags::empty(), &[memory], &[], images);
        });
    }
}
