//! As limpezas da profundidade ("copiar antes de limpar", como o ReShade) e o que impede de partir um passe (consultas, renderização condicional, transform feedback).

use super::*;
use crate::depth::{AttachmentCopy, AttachmentStructs, Blocked};

/// Conta uma limpeza (ou recomeço) da imagem observada. Devolve se é para copiar antes dela: é a que a pessoa (ou a regra automática) quer, ou
/// a primeira que dá para copiar depois que a escolhida não deu (uma consulta aberta no passe) e só apagou o estêncil. Nesse caso a
/// profundidade da cena segue na imagem até uma limpeza que a apague (`erases`), e esse é o último momento de pegá-la: no gol do Rocket League
/// o jogo a apaga logo depois, e a cópia da hora dos efeitos acharia a imagem vazia. Só na escolha automática (ver `observe::scene_depth`).
pub(super) fn register_clear_event(data: &DeviceData, image: u64, splittable: bool, erases: bool) -> bool {
    if image == 0 || image != data.depth.watched_image.load(Ordering::Relaxed) {
        return false;
    }
    let ordinal = data.depth.clear_counter.fetch_add(1, Ordering::Relaxed) + 1;
    let due = ordinal == data.depth.snapshot_clear.load(Ordering::Relaxed) || data.depth.clear_owed.load(Ordering::Relaxed);
    let owed = due && !splittable && !erases && data.depth.pick.lock_recover().clear.is_none();
    data.depth.clear_owed.store(owed, Ordering::Relaxed);
    due && splittable
}

/// A cópia para a foto pode ser gravada num command buffer do jogo, com o que se sabe agora? Partir o passe sem copiar é só risco
/// (fechar e reabrir o passe do jogo à toa), então quem parte confere antes. `foto` é `(formato, largura, altura, tem resolve)`;
/// `resolve_fits`: o resolve MSAA não mexe no que o jogo ligou (ver `resolve::fits_game_commands`).
fn copy_fits(info: ImageInfo, foto: (i32, u32, u32, bool), layout: vk::ImageLayout, resolve_fits: bool) -> bool {
    let (format, width, height, has_resolve) = foto;
    layout != vk::ImageLayout::UNDEFINED && (width, height, format) == (info.width, info.height, info.format) && (info.samples <= 1 || (has_resolve && resolve_fits))
}

/// A imagem e a foto de destino, se a cópia pode ser gravada num command buffer do jogo (ver `copy_fits`).
fn copy_target(data: &DeviceData, image: u64, layout: vk::ImageLayout) -> Option<(ImageInfo, vk::Image)> {
    let info = data.depth.images.lock_recover().get(&image).copied()?;
    let (dst, foto) = data.depth.snapshot.lock_recover().as_ref().map(|s| (s.image, (s.format.as_raw(), s.width, s.height, s.resolve.is_some())))?;
    copy_fits(info, foto, layout, crate::depth::resolve::fits_game_commands(data)).then_some((info, dst))
}

/// Grava a cópia da profundidade de `image` (no layout `layout`) para a foto da layer, fora de um passe de renderização.
/// Devolve se a cópia foi gravada de fato (sem foto, ou com formato/tamanho que não confere, não grava nada).
pub(super) unsafe fn snapshot_now(data: &DeviceData, cmd: vk::CommandBuffer, image: u64, layout: vk::ImageLayout) -> bool {
    let Some((info, dst)) = copy_target(data, image, layout) else { return false };
    let source = crate::depth::snapshot::Source { image: vk::Image::from_raw(image), layout, format: vk::Format::from_raw(info.format), samples: info.samples, width: info.width, height: info.height };
    if !unsafe { crate::depth::snapshot::record(data, cmd, &source, dst) } {
        return false;
    }
    // A cópia foi GRAVADA neste command buffer; ela conta (e carimba a foto) quando ele for
    // submetido — um command buffer pré-gravado reusado copia de novo a cada submissão.
    match data.depth.cmds.lock(cmd.as_raw()).get_mut(&cmd.as_raw()) {
        Some(state) => state.snapshot_copies += 1,
        None => {
            data.depth.copied_frame.store(true, Ordering::Relaxed);
            data.depth.snapshot_stamp.store(data.depth.frame_seq.load(Ordering::Relaxed), Ordering::Relaxed);
        }
    }
    if !data.depth.snapshot_written.swap(true, Ordering::Relaxed) {
        let (clear, pass) = (data.depth.snapshot_clear.load(Ordering::Relaxed), data.depth.snapshot_pass.load(Ordering::Relaxed));
        if clear > 0 {
            log!("foto da profundidade gravada antes da limpeza {clear} (primeira vez)");
        } else {
            log!("foto da profundidade gravada (primeira vez; passe {})", if pass == ALL_PASSES { "todos".to_string() } else { pass.to_string() });
        }
    }
    true
}

/// O único motivo de não partir que forçar `STORE` ao começar o passe resolve (ver `passes.rs`).
pub(super) const STORE_BLOCKED: Blocked = Blocked::Reason("um anexo não guarda o conteúdo ao fim do passe (storeOp diferente de STORE)");

/// As estruturas de anexo que a layer sabe repetir ao reabrir um passe. As duas são um cabeçalho e um inteiro de 32 bits, e descrevem o anexo,
/// não o momento: valem igual nas duas metades do passe. O `ash` desta versão não as tem.
/// - `VkAttachmentFeedbackLoopInfoEXT` (`feedbackLoopEnable`), de `VK_KHR_unified_image_layouts`: o DXVK 3 a põe nos anexos de um passe
///   comum. Recusar esse passe deixava os efeitos do ATLYSS com a profundidade vazia.
/// - `VkRenderingAttachmentFlagsInfoKHR` (`flags`), de `VK_KHR_maintenance10`.
const REPEATABLE: [vk::StructureType; 2] = [vk::StructureType::from_raw(1_000_527_001), vk::StructureType::from_raw(1_000_630_002)];

/// As flags de `VkRenderingInfo` que valem iguais nas duas metades de um passe partido: descrevem o passe, não um momento dele, e a
/// reabertura as repete. Ficam de fora suspender e retomar (0x2, 0x4) e as de resolve próprio (0x40, 0x80), que têm antes e depois.
/// O `ash` desta versão só conhece a primeira.
/// - 0x1 `CONTENTS_SECONDARY_COMMAND_BUFFERS` e 0x10 `CONTENTS_INLINE`: de onde vêm os comandos do passe.
/// - 0x8 `ENABLE_LEGACY_DITHERING`.
/// - 0x100 `LOCAL_READ_CONCURRENT_ACCESS_CONTROL`, de `VK_KHR_maintenance10`: o DXVK 3.1 a liga quando um alvo do passe também pode ser
///   lido como input attachment. Recusar esse passe deixava os efeitos do Rocket League com a profundidade do quadro anterior.
const REPEATABLE_FLAGS: u32 = 0x1 | 0x8 | 0x10 | 0x100;

/// O formato comum das estruturas de `REPEATABLE`.
#[repr(C)]
#[derive(Clone, Copy)]
struct ChainedStruct {
    s_type: vk::StructureType,
    p_next: *const std::ffi::c_void,
    value: u32,
}

/// As estruturas encadeadas a partir de `p_next`, se a layer sabe repetir todas; senão, o `sType` da primeira que ela não conhece.
///
/// # Safety
/// `p_next` é nulo ou o começo de uma cadeia de estruturas Vulkan válida.
unsafe fn known_structs(mut p_next: *const std::ffi::c_void) -> Result<AttachmentStructs, vk::StructureType> {
    let mut found = AttachmentStructs::default();
    let mut slots = found.iter_mut();
    while !p_next.is_null() {
        let s_type = unsafe { (*(p_next as *const vk::BaseInStructure)).s_type };
        // Cada `sType` só pode aparecer uma vez numa cadeia: sem lugar sobrando, ela é inválida (ou dá voltas).
        let Some(slot) = slots.next().filter(|_| REPEATABLE.contains(&s_type)) else { return Err(s_type) };
        let known = unsafe { *(p_next as *const ChainedStruct) };
        *slot = Some((s_type, known.value));
        p_next = known.p_next;
    }
    Ok(found)
}

/// Os anexos guardados, prontos para reabrir o passe: `LOAD` no que tem conteúdo e as estruturas encadeadas refeitas. A segunda lista é a
/// memória dessas estruturas: precisa viver até o `vkCmdBeginRendering`.
fn reopened(copies: &[AttachmentCopy]) -> (Vec<vk::RenderingAttachmentInfo<'static>>, Vec<ChainedStruct>) {
    let chained = |copy: &AttachmentCopy| copy.structs.iter().flatten().count();
    let mut structs: Vec<ChainedStruct> = copies.iter().flat_map(|copy| copy.structs.iter().flatten()).map(|&(s_type, value)| ChainedStruct { s_type, p_next: std::ptr::null(), value }).collect();
    // Os ponteiros só são ligados com a lista completa: daqui em diante ela não muda de lugar.
    let base = structs.as_mut_ptr();
    let mut start = 0;
    let infos = copies
        .iter()
        .map(|copy| {
            let mut info = copy.info;
            // Anexo sem view mantém o `loadOp` original: não há conteúdo para carregar.
            if info.image_view.as_raw() != 0 {
                info.load_op = vk::AttachmentLoadOp::LOAD;
            }
            let end = start + chained(copy);
            for i in (start..end).rev() {
                // SAFETY: `i` é um índice da lista; o ponteiro encadeado é o do elemento seguinte do mesmo anexo.
                unsafe {
                    (*base.add(i)).p_next = info.p_next;
                    info.p_next = base.add(i) as *const std::ffi::c_void;
                }
            }
            start = end;
            info
        })
        .collect();
    (infos, structs)
}

/// Por que um passe de renderização dinâmica não pode ser partido numa limpeza, se não pode. Partir é fechar o passe,
/// copiar a profundidade e reabrir o mesmo passe com `LOAD` em todos os anexos: só vale se a layer sabe reconstruir o
/// passe exatamente como ele era e se o conteúdo de cada anexo sobrevive ao fim da primeira metade.
///
/// - Estrutura encadeada (`pNext`) no passe, ou num anexo e fora de `REPEATABLE`: a layer não sabe o que ela significa nem
///   como repeti-la, então não parte (antes ela era zerada em silêncio na reabertura).
/// - Suspender/retomar e flags fora de `REPEATABLE_FLAGS`: idem.
/// - Anexo transitório: o conteúdo morre no fim do passe por definição, e forçar `STORE` não o preserva.
/// - Anexo com `storeOp` diferente de `STORE` (`DONT_CARE`/`NONE`): a primeira metade seria descartada e a segunda
///   leria lixo com `LOAD`. Quem começa o passe observado força `STORE` nos anexos (ver `passes.rs`); se isso não
///   aconteceu (a política mudou no meio, a imagem virou a observada depois), o passe não é partido. Anexo sem view
///   (slot não usado) não tem conteúdo para preservar.
/// - Layout do estêncil diferente do da profundidade: a cópia faz a barreira dos dois aspectos com o layout da
///   profundidade, o que estaria errado para o estêncil.
///
/// Não há `finalLayout` para avaliar: na renderização dinâmica o layout de cada anexo é o `imageLayout` dele, que a
/// reabertura repete e a cópia devolve como estava.
///
/// # Safety
/// `info_p_next` e o `p_next` de cada anexo são nulos ou o começo de uma cadeia de estruturas Vulkan válida.
unsafe fn split_blocked(
    flags: vk::RenderingFlags,
    info_p_next: *const std::ffi::c_void,
    colors: &[vk::RenderingAttachmentInfo<'_>],
    depth: Option<&vk::RenderingAttachmentInfo<'_>>,
    stencil: Option<&vk::RenderingAttachmentInfo<'_>>,
    is_transient_view: impl Fn(u64) -> bool,
) -> Option<Blocked> {
    if !info_p_next.is_null() {
        return Some(Blocked::Struct { owner: "o passe", s_type: unsafe { (*(info_p_next as *const vk::BaseInStructure)).s_type }.as_raw() });
    }
    let unknown = flags.as_raw() & !REPEATABLE_FLAGS;
    if unknown != 0 {
        return Some(Blocked::Flags(unknown));
    }
    let Some(depth) = depth else { return Some(Blocked::Reason("o passe não tem anexo de profundidade")) };
    let mut attachments = colors.iter().chain([depth]).chain(stencil);
    if let Some(s_type) = attachments.clone().find_map(|a| unsafe { known_structs(a.p_next) }.err()) {
        return Some(Blocked::Struct { owner: "um anexo", s_type: s_type.as_raw() });
    }
    if attachments.clone().any(|a| a.image_view.as_raw() != 0 && is_transient_view(a.image_view.as_raw())) {
        return Some(Blocked::Reason("um anexo é transitório e o conteúdo dele não sobrevive ao fim do passe"));
    }
    if let Some(stencil) = stencil
        && stencil.image_view.as_raw() != 0
        && stencil.image_layout != depth.image_layout
    {
        return Some(Blocked::Reason("o layout do estêncil difere do da profundidade"));
    }
    if attachments.any(|a| a.image_view.as_raw() != 0 && a.store_op != vk::AttachmentStoreOp::STORE) {
        return Some(STORE_BLOCKED);
    }
    None
}

/// O motivo de não partir o passe que está para começar, se houver (para decidir se vale forçar `STORE` nos anexos).
pub(super) unsafe fn rendering_blocked(data: &DeviceData, info: &vk::RenderingInfo<'_>) -> Option<Blocked> {
    unsafe {
        let colors: &[vk::RenderingAttachmentInfo<'_>] = if info.p_color_attachments.is_null() { &[] } else { std::slice::from_raw_parts(info.p_color_attachments, info.color_attachment_count as usize) };
        let depth = (!info.p_depth_attachment.is_null()).then(|| &*info.p_depth_attachment);
        let stencil = (!info.p_stencil_attachment.is_null()).then(|| &*info.p_stencil_attachment);
        let transient_views = data.depth.transient_views.lock_recover();
        split_blocked(info.flags, info.p_next, colors, depth, stencil, |view| transient_views.contains(&view))
    }
}

/// Guarda uma cópia do `VkRenderingInfo` se o passe é sobre a imagem observada (para partir o passe numa limpeza),
/// junto do motivo de não partir, quando há um.
pub(super) unsafe fn remember_rendering(data: &DeviceData, cmd: vk::CommandBuffer, info: &vk::RenderingInfo<'_>, image: u64) {
    unsafe {
        let blocked = rendering_blocked(data, info);
        let own = |a: &vk::RenderingAttachmentInfo<'_>| {
            // Com uma estrutura desconhecida o passe já foi marcado como não partível acima: esta cópia não chega a reabri-lo.
            let structs = known_structs(a.p_next).unwrap_or_default();
            let mut c = *a;
            c.p_next = std::ptr::null();
            // SAFETY: sem `p_next`, a struct não referencia nada além dela mesma.
            AttachmentCopy { info: std::mem::transmute::<vk::RenderingAttachmentInfo<'_>, vk::RenderingAttachmentInfo<'static>>(c), structs }
        };
        let colors = if info.p_color_attachments.is_null() { Vec::new() } else { std::slice::from_raw_parts(info.p_color_attachments, info.color_attachment_count as usize).iter().map(own).collect() };
        let depth = (!info.p_depth_attachment.is_null()).then(|| own(&*info.p_depth_attachment));
        let stencil = (!info.p_stencil_attachment.is_null()).then(|| own(&*info.p_stencil_attachment));
        let copy = crate::depth::RenderingCopy { flags: info.flags, render_area: info.render_area, layer_count: info.layer_count, view_mask: info.view_mask, colors, depth, stencil, image, blocked };
        if let Some(state) = data.depth.cmds.lock(cmd.as_raw()).get_mut(&cmd.as_raw()) {
            state.rendering = Some(copy);
        }
    }
}

/// Parte o passe de renderização dinâmica em gravação: fecha, copia a profundidade, reabre o mesmo passe sem apagar
/// nada. Só parte se a cópia vai acontecer de fato; devolve se ela foi gravada.
pub(super) unsafe fn split_rendering(data: &DeviceData, cmd: vk::CommandBuffer, copy: &crate::depth::RenderingCopy) -> bool {
    unsafe {
        let (Some(end), Some(begin)) = (data.depth.next.cmd_end_rendering, data.depth.next.cmd_begin_rendering) else { return false };
        let Some(depth) = copy.depth else { return false };
        let layout = depth.info.image_layout;
        if copy.blocked.is_some() || !data.depth.snapshot_on() || copy_target(data, copy.image, layout).is_none() {
            return false;
        }
        // Reabre com `LOAD`: o conteúdo (cor, profundidade e estêncil) segue como estava — todos os anexos guardaram
        // (`STORE` forçado ao começar o passe observado, conferido em `split_blocked`). O `storeOp` da reabertura
        // continua `STORE`, para uma segunda partição no mesmo passe também preservar; o custo é guardar os anexos no
        // fim do passe mesmo quando o jogo os descartaria (em GPU de tile, escrever e reler a cor; só no passe
        // observado e só com a partição ligada — `lrctl depth policy split=off` desliga).
        // Monta tudo antes de fechar o passe: depois do `end`, nada entre ele e o `begin` pode
        // panicar sem reabrir, senão a limpeza do jogo cairia fora de passe.
        let attachments: Vec<AttachmentCopy> = copy.colors.iter().copied().chain([depth]).chain(copy.stencil).collect();
        let (infos, _structs) = reopened(&attachments);
        let (colors, rest) = infos.split_at(copy.colors.len());
        let mut info = vk::RenderingInfo::default().flags(copy.flags).render_area(copy.render_area).layer_count(copy.layer_count).view_mask(copy.view_mask).color_attachments(colors).depth_attachment(&rest[0]);
        if let Some(stencil) = rest.get(1) {
            info = info.stencil_attachment(stencil);
        }
        end(cmd);
        let copied = guarded(|| snapshot_now(data, cmd, copy.image, layout));
        begin(cmd, &info);
        match copied {
            Ok(copied) => copied,
            Err(()) => {
                data.depth.mark_dead("vkCmdClearAttachments (cópia da foto)");
                false
            }
        }
    }
}

pub(super) unsafe extern "system" fn cmd_clear_attachments(cmd: vk::CommandBuffer, count: u32, p_attachments: *const vk::ClearAttachment, rect_count: u32, p_rects: *const vk::ClearRect) {
    unsafe {

        let Some(data) = data_of(cmd.as_raw()) else {
            // Command buffer de dispositivo não registrado: grava pelo próximo elo, sem anotar.
            if let Some(next) = crate::proc_addr::forward::<vk::PFN_vkCmdClearAttachments>("vkCmdClearAttachments") {
                next(cmd, count, p_attachments, rect_count, p_rects);
            }
            return;
        };
        observe(&data, "vkCmdClearAttachments", || {
        if data.depth.is_on() && !p_attachments.is_null() && std::slice::from_raw_parts(p_attachments, count as usize).iter().any(|a| a.aspect_mask.intersects(vk::ImageAspectFlags::DEPTH | vk::ImageAspectFlags::STENCIL)) {
            // A limpeza é dentro do passe em gravação: se é sobre a imagem observada, é uma limpeza dela.
            let (image, copy, scopes) = match data.depth.cmds.lock(cmd.as_raw()).get(&cmd.as_raw()) {
                Some(state) => (state.current.map_or(0, |p| p.image), state.rendering.clone(), state.open_scopes),
                None => (0, None, 0),
            };
            // Partir o passe só se pedido: o ReShade não copia dentro de um passe ativo (é inválido, e consultas ou renderização condicional
            // abertas no passe não sobrevivem ao fim dele). O "antes da limpeza N" explícito da pessoa vale como pedido.
            let pick_clear = data.depth.pick.lock_recover().clear.is_some();
            let wanted = copy.is_some() && (data.depth.split_on() || pick_clear);
            // Só se parte com o passe válido de partir: nenhuma consulta, renderização condicional ou transform feedback
            // aberta nele, e nenhum motivo estrutural (ver `split_blocked`).
            let blocked = copy.as_ref().and_then(|c| c.blocked);
            let allow = wanted && scopes == 0 && blocked.is_none();
            // Evento certo (D10): aspecto, retângulo e parcialidade. Só-estêncil e parcial não
            // apagam a cena e não podem contar como a limpeza que delimita o segmento.
            if image != 0 {
                let attachments = std::slice::from_raw_parts(p_attachments, count as usize);
                let rects: &[vk::ClearRect] = if p_rects.is_null() { &[] } else { std::slice::from_raw_parts(p_rects, rect_count as usize) };
                let area = data.depth.cmds.lock(cmd.as_raw()).get(&cmd.as_raw()).and_then(|st| st.current).map(|p| (p.area_offset, p.area));
                for a in attachments.iter().filter(|a| a.aspect_mask.intersects(vk::ImageAspectFlags::DEPTH | vk::ImageAspectFlags::STENCIL)) {
                    let rect = rects.first();
                    let partial = rect.is_some_and(|r| {
                        r.base_array_layer > 0
                            || area.is_some_and(|(offset, extent)| r.rect.offset.x != offset.0 || r.rect.offset.y != offset.1 || r.rect.extent.width != extent.0 || r.rect.extent.height != extent.1)
                    });
                    if let Some(state) = data.depth.cmds.lock(cmd.as_raw()).get_mut(&cmd.as_raw())
                    {
                        state.push_clear(crate::depth::observe::ClearRecord {
                            image,
                            kind: crate::depth::observe::ClearKind::Attachments,
                            depth: a.aspect_mask.contains(vk::ImageAspectFlags::DEPTH),
                            stencil: a.aspect_mask.contains(vk::ImageAspectFlags::STENCIL),
                            rect: rect.map_or((0, 0, 0, 0), |r| (r.rect.offset.x, r.rect.offset.y, r.rect.extent.width, r.rect.extent.height)),
                            base_layer: rect.map_or(0, |r| r.base_array_layer),
                            layer_count: rect.map_or(0, |r| r.layer_count),
                            partial,
                            // A regra automática não pode escolher uma limpeza que a política não deixa copiar: a foto ficaria parada.
                            splittable: allow,
                            counted: true,
                            ..Default::default()
                        });
                    }
                }
            }
            // Contar e avisar só quando a partição está em jogo (há limpeza escolhida ou pedido manual): nos quadros de
            // aprendizado, e quando a foto sai depois de um passe, não partir é o esperado, não uma recusa.
            let in_play = pick_clear || data.depth.snapshot_clear.load(Ordering::Relaxed) != 0;
            if wanted && !allow && in_play && image != 0 && data.depth.splits_skipped.fetch_add(1, Ordering::Relaxed) == 0 {
                match blocked {
                    Some(reason) => log!("passe não partido: {reason}; a cópia da hora dos efeitos cobre"),
                    None => log!("passe não partido: há consulta, renderização condicional ou transform feedback aberto nele ({scopes}); a cópia da hora dos efeitos cobre"),
                }
            }
            let erases = std::slice::from_raw_parts(p_attachments, count as usize).iter().any(|a| a.aspect_mask.contains(vk::ImageAspectFlags::DEPTH));
            if register_clear_event(&data, image, allow, erases) && let Some(copy) = copy {
                // Só parte (e só conta) se a cópia vai acontecer: sem foto, ou com formato/tamanho que não confere,
                // fechar e reabrir o passe do jogo seria risco sem benefício.
                if split_rendering(&data, cmd, &copy) {
                    data.depth.splits_done.fetch_add(1, Ordering::Relaxed);
                } else if data.depth.splits_skipped.fetch_add(1, Ordering::Relaxed) == 0 {
                    log!("passe não partido: a cópia da profundidade não aconteceria (sem foto, ou formato/tamanho diferente); a cópia da hora dos efeitos cobre");
                }
            }
        }
        });
        (data.device.fp_v1_0().cmd_clear_attachments)(cmd, count, p_attachments, rect_count, p_rects);
    }
}

pub(super) unsafe extern "system" fn cmd_clear_depth_stencil_image(
    cmd: vk::CommandBuffer,
    image: vk::Image,
    layout: vk::ImageLayout,
    p_value: *const vk::ClearDepthStencilValue,
    count: u32,
    p_ranges: *const vk::ImageSubresourceRange,
) {
    unsafe {

        let Some(data) = data_of(cmd.as_raw()) else {
            // Command buffer de dispositivo não registrado: grava pelo próximo elo, sem anotar.
            if let Some(next) = crate::proc_addr::forward::<vk::PFN_vkCmdClearDepthStencilImage>("vkCmdClearDepthStencilImage") {
                next(cmd, image, layout, p_value, count, p_ranges);
            }
            return;
        };
        observe(&data, "vkCmdClearDepthStencilImage", || {
            if data.depth.is_on() && data.depth.images.lock_recover().contains_key(&image.as_raw()) {
                // Evento certo por sub-recurso: aspecto e camadas/mips dizem se é parcial ou só-estêncil.
                let info = data.depth.images.lock_recover().get(&image.as_raw()).copied();
                if !p_ranges.is_null() {
                    for range in std::slice::from_raw_parts(p_ranges, count as usize) {
                        let partial = range.base_mip_level > 0
                            || range.base_array_layer > 0
                            || info.is_some_and(|i| (range.level_count != vk::REMAINING_MIP_LEVELS && range.level_count < i.mip_levels) || (range.layer_count != vk::REMAINING_ARRAY_LAYERS && range.layer_count < i.array_layers));
                        if let Some(state) = data.depth.cmds.lock(cmd.as_raw()).get_mut(&cmd.as_raw())
                        {
                            state.push_clear(crate::depth::observe::ClearRecord {
                                image: image.as_raw(),
                                kind: crate::depth::observe::ClearKind::DepthStencilImage,
                                depth: range.aspect_mask.contains(vk::ImageAspectFlags::DEPTH),
                                stencil: range.aspect_mask.contains(vk::ImageAspectFlags::STENCIL),
                                base_layer: range.base_array_layer,
                                layer_count: range.layer_count,
                                partial,
                                splittable: true,
                                counted: true,
                                ..Default::default()
                            });
                        }
                    }
                }
                // Fora de um passe: dá para copiar logo antes.
                if register_clear_event(&data, image.as_raw(), true, true) {
                    snapshot_now(&data, cmd, image.as_raw(), layout);
                }
            }
        });
        (data.device.fp_v1_0().cmd_clear_depth_stencil_image)(cmd, image, layout, p_value, count, p_ranges);
    }
}

/// Conta um escopo que precisa terminar na mesma instância de passe (consulta, renderização condicional, transform feedback).
pub(super) fn scope_changed(data: &DeviceData, cmd: vk::CommandBuffer, opened: bool) {
    if !data.depth.is_on() {
        return;
    }
    if let Some(state) = data.depth.cmds.lock(cmd.as_raw()).get_mut(&cmd.as_raw()) {
        state.open_scopes = if opened { state.open_scopes + 1 } else { state.open_scopes.saturating_sub(1) };
    }
}

pub(super) unsafe extern "system" fn cmd_begin_query(cmd: vk::CommandBuffer, pool: vk::QueryPool, query: u32, flags: vk::QueryControlFlags) {
    unsafe {

        let Some(data) = data_of(cmd.as_raw()) else {
            // Command buffer de dispositivo não registrado: grava pelo próximo elo, sem anotar.
            if let Some(next) = crate::proc_addr::forward::<vk::PFN_vkCmdBeginQuery>("vkCmdBeginQuery") {
                next(cmd, pool, query, flags);
            }
            return;
        };
        observe(&data, "vkCmdBeginQuery", || scope_changed(&data, cmd, true));
        (data.device.fp_v1_0().cmd_begin_query)(cmd, pool, query, flags);
    }
}

pub(super) unsafe extern "system" fn cmd_end_query(cmd: vk::CommandBuffer, pool: vk::QueryPool, query: u32) {
    unsafe {

        let Some(data) = data_of(cmd.as_raw()) else {
            // Command buffer de dispositivo não registrado: grava pelo próximo elo, sem anotar.
            if let Some(next) = crate::proc_addr::forward::<vk::PFN_vkCmdEndQuery>("vkCmdEndQuery") {
                next(cmd, pool, query);
            }
            return;
        };
        observe(&data, "vkCmdEndQuery", || scope_changed(&data, cmd, false));
        (data.device.fp_v1_0().cmd_end_query)(cmd, pool, query);
    }
}

pub(super) unsafe extern "system" fn cmd_begin_query_indexed(cmd: vk::CommandBuffer, pool: vk::QueryPool, query: u32, flags: vk::QueryControlFlags, index: u32) {
    unsafe {
        let Some(data) = data_of(cmd.as_raw()) else {
            // Command buffer de dispositivo não registrado: grava pelo próximo elo, sem anotar.
            if let Some(next) = crate::proc_addr::forward::<vk::PFN_vkCmdBeginQueryIndexedEXT>("vkCmdBeginQueryIndexedEXT") {
                next(cmd, pool, query, flags, index);
            }
            return;
        };
        let Some(next) = data.depth.next.cmd_begin_query_indexed else { return };
        observe(&data, "vkCmdBeginQueryIndexedEXT", || scope_changed(&data, cmd, true));
        next(cmd, pool, query, flags, index);
    }
}

pub(super) unsafe extern "system" fn cmd_end_query_indexed(cmd: vk::CommandBuffer, pool: vk::QueryPool, query: u32, index: u32) {
    unsafe {
        let Some(data) = data_of(cmd.as_raw()) else {
            // Command buffer de dispositivo não registrado: grava pelo próximo elo, sem anotar.
            if let Some(next) = crate::proc_addr::forward::<vk::PFN_vkCmdEndQueryIndexedEXT>("vkCmdEndQueryIndexedEXT") {
                next(cmd, pool, query, index);
            }
            return;
        };
        let Some(next) = data.depth.next.cmd_end_query_indexed else { return };
        observe(&data, "vkCmdEndQueryIndexedEXT", || scope_changed(&data, cmd, false));
        next(cmd, pool, query, index);
    }
}

pub(super) unsafe extern "system" fn cmd_begin_conditional_rendering(cmd: vk::CommandBuffer, p_begin: *const vk::ConditionalRenderingBeginInfoEXT<'_>) {
    unsafe {
        let Some(data) = data_of(cmd.as_raw()) else {
            // Command buffer de dispositivo não registrado: grava pelo próximo elo, sem anotar.
            if let Some(next) = crate::proc_addr::forward::<vk::PFN_vkCmdBeginConditionalRenderingEXT>("vkCmdBeginConditionalRenderingEXT") {
                next(cmd, p_begin);
            }
            return;
        };
        let Some(next) = data.depth.next.cmd_begin_conditional_rendering else { return };
        observe(&data, "vkCmdBeginConditionalRenderingEXT", || scope_changed(&data, cmd, true));
        next(cmd, p_begin);
    }
}

pub(super) unsafe extern "system" fn cmd_end_conditional_rendering(cmd: vk::CommandBuffer) {
    unsafe {
        let Some(data) = data_of(cmd.as_raw()) else {
            // Command buffer de dispositivo não registrado: grava pelo próximo elo, sem anotar.
            if let Some(next) = crate::proc_addr::forward::<vk::PFN_vkCmdEndConditionalRenderingEXT>("vkCmdEndConditionalRenderingEXT") {
                next(cmd);
            }
            return;
        };
        let Some(next) = data.depth.next.cmd_end_conditional_rendering else { return };
        observe(&data, "vkCmdEndConditionalRenderingEXT", || scope_changed(&data, cmd, false));
        next(cmd);
    }
}

pub(super) unsafe extern "system" fn cmd_begin_transform_feedback(cmd: vk::CommandBuffer, first: u32, count: u32, p_buffers: *const vk::Buffer, p_offsets: *const vk::DeviceSize) {
    unsafe {
        let Some(data) = data_of(cmd.as_raw()) else {
            // Command buffer de dispositivo não registrado: grava pelo próximo elo, sem anotar.
            if let Some(next) = crate::proc_addr::forward::<vk::PFN_vkCmdBeginTransformFeedbackEXT>("vkCmdBeginTransformFeedbackEXT") {
                next(cmd, first, count, p_buffers, p_offsets);
            }
            return;
        };
        let Some(next) = data.depth.next.cmd_begin_transform_feedback else { return };
        observe(&data, "vkCmdBeginTransformFeedbackEXT", || scope_changed(&data, cmd, true));
        next(cmd, first, count, p_buffers, p_offsets);
    }
}

pub(super) unsafe extern "system" fn cmd_end_transform_feedback(cmd: vk::CommandBuffer, first: u32, count: u32, p_buffers: *const vk::Buffer, p_offsets: *const vk::DeviceSize) {
    unsafe {
        let Some(data) = data_of(cmd.as_raw()) else {
            // Command buffer de dispositivo não registrado: grava pelo próximo elo, sem anotar.
            if let Some(next) = crate::proc_addr::forward::<vk::PFN_vkCmdEndTransformFeedbackEXT>("vkCmdEndTransformFeedbackEXT") {
                next(cmd, first, count, p_buffers, p_offsets);
            }
            return;
        };
        let Some(next) = data.depth.next.cmd_end_transform_feedback else { return };
        observe(&data, "vkCmdEndTransformFeedbackEXT", || scope_changed(&data, cmd, false));
        next(cmd, first, count, p_buffers, p_offsets);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn attachment(view: u64, store_op: vk::AttachmentStoreOp) -> vk::RenderingAttachmentInfo<'static> {
        vk::RenderingAttachmentInfo::default().image_view(vk::ImageView::from_raw(view)).image_layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL).store_op(store_op)
    }

    /// Os testes só encadeiam estruturas vivas no próprio teste (ou nenhuma).
    fn check(flags: vk::RenderingFlags, colors: &[vk::RenderingAttachmentInfo<'_>], depth: &vk::RenderingAttachmentInfo<'_>, stencil: Option<&vk::RenderingAttachmentInfo<'_>>) -> Option<Blocked> {
        unsafe { split_blocked(flags, std::ptr::null(), colors, Some(depth), stencil, |view| view == TRANSIENT) }
    }

    fn blocked(colors: &[vk::RenderingAttachmentInfo<'static>], depth: &vk::RenderingAttachmentInfo<'static>) -> Option<Blocked> {
        check(vk::RenderingFlags::empty(), colors, depth, None)
    }

    /// A view que os testes tratam como de anexo transitório.
    const TRANSIENT: u64 = 0x7AA5;
    const FEEDBACK_LOOP: vk::StructureType = REPEATABLE[0];
    const ATTACHMENT_FLAGS: vk::StructureType = REPEATABLE[1];
    const UNKNOWN: vk::StructureType = vk::StructureType::RENDERING_FRAGMENT_SHADING_RATE_ATTACHMENT_INFO_KHR;

    fn chained(s_type: vk::StructureType, value: u32, next: Option<&ChainedStruct>) -> ChainedStruct {
        ChainedStruct { s_type, p_next: next.map_or(std::ptr::null(), |n| std::ptr::from_ref(n).cast()), value }
    }

    #[test]
    fn a_pass_whose_attachments_all_store_can_be_split() {
        let color = attachment(1, vk::AttachmentStoreOp::STORE);
        let depth = attachment(2, vk::AttachmentStoreOp::STORE);
        assert_eq!(blocked(&[color], &depth), None);
        // Anexo sem view é um slot não usado: não há conteúdo para preservar.
        let unused = attachment(0, vk::AttachmentStoreOp::DONT_CARE);
        assert_eq!(blocked(&[unused, color], &depth), None);
    }

    #[test]
    fn a_color_attachment_that_does_not_store_blocks_the_split() {
        // O caso do A4: cor DONT_CARE/NONE reaberta com LOAD leria o que o driver descartou.
        let depth = attachment(2, vk::AttachmentStoreOp::STORE);
        for store_op in [vk::AttachmentStoreOp::DONT_CARE, vk::AttachmentStoreOp::NONE] {
            assert_eq!(blocked(&[attachment(1, store_op)], &depth), Some(STORE_BLOCKED));
        }
        let color = attachment(1, vk::AttachmentStoreOp::STORE);
        assert_eq!(blocked(&[color], &attachment(2, vk::AttachmentStoreOp::DONT_CARE)), Some(STORE_BLOCKED));
    }

    #[test]
    fn unknown_chained_structures_block_the_split_instead_of_being_dropped() {
        let depth = attachment(2, vk::AttachmentStoreOp::STORE);
        let unknown = chained(UNKNOWN, 1, None);
        let after_known = chained(FEEDBACK_LOOP, 1, Some(&unknown));
        for head in [&unknown, &after_known] {
            let mut color = attachment(1, vk::AttachmentStoreOp::STORE);
            color.p_next = std::ptr::from_ref(head).cast();
            assert_eq!(blocked(&[color], &depth), Some(Blocked::Struct { owner: "um anexo", s_type: UNKNOWN.as_raw() }));
            let mut chained_depth = depth;
            chained_depth.p_next = std::ptr::from_ref(head).cast();
            assert_eq!(blocked(&[], &chained_depth), Some(Blocked::Struct { owner: "um anexo", s_type: UNKNOWN.as_raw() }));
        }
        // O motivo leva o `sType`: é ele que diz o que falta ensinar à layer.
        assert!(blocked(&[], &depth).is_none());
        assert_eq!(Blocked::Struct { owner: "um anexo", s_type: UNKNOWN.as_raw() }.to_string(), format!("um anexo tem estrutura encadeada (pNext, sType {}) que a layer não sabe reconstruir", UNKNOWN.as_raw()));
        // pNext no VkRenderingInfo (mesmo de um tipo que ela repete num anexo) também não é reconstruível.
        let known = chained(FEEDBACK_LOOP, 1, None);
        let on_the_pass = unsafe { split_blocked(vk::RenderingFlags::empty(), std::ptr::from_ref(&known).cast(), &[], Some(&depth), None, |_| false) };
        assert_eq!(on_the_pass, Some(Blocked::Struct { owner: "o passe", s_type: FEEDBACK_LOOP.as_raw() }));
    }

    #[test]
    fn only_the_flags_that_describe_the_whole_pass_survive_the_split() {
        let depth = attachment(2, vk::AttachmentStoreOp::STORE);
        let with = |flags: u32| check(vk::RenderingFlags::from_raw(flags), &[], &depth, None);
        // 0x100 é a que o DXVK 3.1 liga: recusá-la deixava o Rocket League com a profundidade do quadro anterior.
        for repeated in [0x1, 0x8, 0x10, 0x100, 0x1 | 0x8 | 0x10 | 0x100] {
            assert_eq!(with(repeated), None, "0x{repeated:x}");
        }
        let (suspending, resuming) = (vk::RenderingFlags::SUSPENDING.as_raw(), vk::RenderingFlags::RESUMING.as_raw());
        for refused in [suspending, resuming, 0x40, 0x80, 1 << 20] {
            // O motivo leva só o que impede: é o que falta ensinar à layer.
            assert_eq!(with(refused | 0x100), Some(Blocked::Flags(refused)), "0x{refused:x}");
        }
        assert!(Blocked::Flags(0x40).to_string().ends_with("(0x40)"));
    }

    #[test]
    fn known_attachment_structures_are_repeated_when_the_pass_reopens() {
        // O DXVK 3 encadeia `VkAttachmentFeedbackLoopInfoEXT` nos anexos de todo passe: recusar deixava a foto sem a cena.
        let flags = chained(ATTACHMENT_FLAGS, 0b10, None);
        let both = chained(FEEDBACK_LOOP, 1, Some(&flags));
        let only = chained(FEEDBACK_LOOP, 0, None);
        let mut color = attachment(1, vk::AttachmentStoreOp::STORE);
        color.p_next = std::ptr::from_ref(&both).cast();
        let mut depth = attachment(2, vk::AttachmentStoreOp::STORE);
        depth.p_next = std::ptr::from_ref(&only).cast();
        let unused = attachment(0, vk::AttachmentStoreOp::DONT_CARE);
        assert_eq!(blocked(&[color, unused], &depth), None);

        let copy = |a: &vk::RenderingAttachmentInfo<'static>| AttachmentCopy { info: vk::RenderingAttachmentInfo { p_next: std::ptr::null(), ..*a }, structs: unsafe { known_structs(a.p_next) }.unwrap() };
        let copies = [copy(&color), copy(&unused), copy(&depth)];
        let (infos, _structs) = reopened(&copies);
        let values = |info: &vk::RenderingAttachmentInfo<'static>| unsafe { known_structs(info.p_next) }.unwrap();
        assert_eq!(values(&infos[0]), [Some((FEEDBACK_LOOP, 1)), Some((ATTACHMENT_FLAGS, 0b10))]);
        assert_eq!(values(&infos[1]), [None, None]);
        assert_eq!(values(&infos[2]), [Some((FEEDBACK_LOOP, 0)), None]);
        // São cópias da layer: a cadeia do jogo só vale durante a chamada dele.
        assert!(infos[0].p_next != color.p_next && infos[2].p_next != depth.p_next);
        // O que tem conteúdo volta com `LOAD`; o slot vazio fica como estava.
        assert_eq!([infos[0].load_op, infos[2].load_op], [vk::AttachmentLoadOp::LOAD; 2]);
        assert_eq!(infos[1].load_op, unused.load_op);
    }

    #[test]
    fn a_transient_attachment_blocks_the_split_even_if_it_stores() {
        let color = attachment(TRANSIENT, vk::AttachmentStoreOp::STORE);
        let depth = attachment(2, vk::AttachmentStoreOp::STORE);
        assert!(blocked(&[color], &depth).is_some_and(|r| r.to_string().contains("transitório")));
    }

    #[test]
    fn a_stencil_layout_different_from_depth_blocks_the_split() {
        let mut depth = attachment(2, vk::AttachmentStoreOp::STORE);
        depth.image_layout = vk::ImageLayout::DEPTH_STENCIL_ATTACHMENT_OPTIMAL;
        let mut stencil = attachment(2, vk::AttachmentStoreOp::STORE);
        stencil.image_layout = vk::ImageLayout::STENCIL_ATTACHMENT_OPTIMAL;
        assert!(check(vk::RenderingFlags::empty(), &[], &depth, Some(&stencil)).is_some());
        stencil.image_layout = depth.image_layout;
        assert_eq!(check(vk::RenderingFlags::empty(), &[], &depth, Some(&stencil)), None);
        // Estêncil que não guarda também bloqueia (o stencilStoreOp do passe dinâmico é o storeOp do anexo dele).
        stencil.store_op = vk::AttachmentStoreOp::NONE;
        assert_eq!(check(vk::RenderingFlags::empty(), &[], &depth, Some(&stencil)), Some(STORE_BLOCKED));
    }

    #[test]
    fn the_copy_only_happens_with_a_matching_snapshot() {
        let info = ImageInfo { width: 256, height: 256, format: vk::Format::D32_SFLOAT_S8_UINT.as_raw(), samples: 1, sampled: true, usage: 32, mip_levels: 1, array_layers: 1 };
        let layout = vk::ImageLayout::DEPTH_STENCIL_ATTACHMENT_OPTIMAL;
        let foto = (info.format, 256, 256, false);
        assert!(copy_fits(info, foto, layout, true));
        assert!(copy_fits(info, foto, layout, false), "sem MSAA é uma cópia: o resolve não entra");
        // Layout indefinido, formato ou tamanho diferente: não copia, não parte.
        assert!(!copy_fits(info, foto, vk::ImageLayout::UNDEFINED, true));
        assert!(!copy_fits(info, (vk::Format::D24_UNORM_S8_UINT.as_raw(), 256, 256, false), layout, true));
        assert!(!copy_fits(info, (info.format, 128, 256, false), layout, true));
    }

    #[test]
    fn an_msaa_resolve_only_goes_into_the_games_commands_when_it_keeps_their_state() {
        let info = ImageInfo { width: 256, height: 256, format: vk::Format::D24_UNORM_S8_UINT.as_raw(), samples: 4, sampled: true, usage: 32, mip_levels: 1, array_layers: 1 };
        let layout = vk::ImageLayout::GENERAL;
        assert!(copy_fits(info, (info.format, 256, 256, true), layout, true));
        assert!(!copy_fits(info, (info.format, 256, 256, false), layout, true), "a foto ainda não recebe resolve");
        // O resolve por desenho trocaria o pipeline e os descritores do jogo: ele espera o present.
        assert!(!copy_fits(info, (info.format, 256, 256, true), layout, false));
        assert!(!copy_fits(info, (vk::Format::D32_SFLOAT.as_raw(), 256, 256, true), layout, false));
    }
}
