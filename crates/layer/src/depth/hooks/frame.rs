//! O envio à fila e o fim do quadro: junta o que os command buffers gravaram, escolhe a candidata de profundidade e publica o resultado.

use super::*;

/// Em qual passe a foto MSAA é resolvida: o pedido da pessoa, senão o último passe do quadro
/// anterior (um resolve por quadro, com a profundidade final conhecida), senão todos os passes
/// (reserva declarada enquanto não há histórico).
fn msaa_capture_pass(pick: Option<u32>, last_frame_passes: usize) -> u32 {
    pick.filter(|p| *p > 0).unwrap_or(if last_frame_passes > 0 { last_frame_passes as u32 } else { ALL_PASSES })
}

/// Junta ao quadro o que os command buffers SUBMETIDOS executam (atribuição por submissão, D8):
/// passes, limpezas, transferências e cópias para a foto contam por execução — um command buffer
/// pré-gravado reusado conta de novo a cada submit, sem cópia viva extra. Vale para
/// `vkQueueSubmit` e `vkQueueSubmit2` (inclusive em lote: cada submit do lote passa por aqui);
/// command buffers secundários entram pelo `vkCmdExecuteCommands` do primário (ver barriers.rs).
pub(super) fn merge_submitted(data: &DeviceData, buffers: &[vk::CommandBuffer]) {
    if !data.depth.is_on() || buffers.is_empty() {
        return;
    }
    data.depth.submits.fetch_add(buffers.len() as u64, Ordering::Relaxed);
    let images = data.depth.images.lock_recover().clone();
    for b in buffers {
        let (passes, clears, transfers, layouts, copies, cb_draws) = {
            let cmds = data.depth.cmds.lock(b.as_raw());
            match cmds.get(&b.as_raw()) {
                Some(s) => {
                    data.depth.screen.push_frame(s.screen_passes.iter().copied());
                    (s.passes.clone(), s.clears.clone(), s.transfers.clone(), s.layouts.clone(), s.snapshot_copies, s.draws)
                }
                None => continue,
            }
        };
        // O layout de cada imagem segue a ordem dos envios (a ordem em que a GPU os executa).
        if !layouts.is_empty() {
            let mut map = data.depth.image_layouts.lock_recover();
            for (image, layout) in layouts {
                map.insert(image, layout);
            }
        }
        // Contadores de execução (antes eram de gravação: CB reusado não contava, CB gravado e
        // nunca submetido contava).
        let depth_draws: u32 = passes.iter().map(|p| p.draws).sum();
        data.depth.frame_depth_draws.fetch_add(depth_draws, Ordering::Relaxed);
        data.depth.frame_draws.fetch_add(cb_draws, Ordering::Relaxed);
        for c in &clears {
            match c.kind {
                crate::depth::observe::ClearKind::Attachments => {
                    data.depth.frame_clear_attachments.fetch_add(1, Ordering::Relaxed);
                }
                crate::depth::observe::ClearKind::DepthStencilImage => {
                    data.depth.frame_clear_images.fetch_add(1, Ordering::Relaxed);
                }
                _ => {}
            }
        }
        if copies > 0 {
            data.depth.copied_frame.store(true, Ordering::Relaxed);
            data.depth.snapshot_written.store(true, Ordering::Relaxed);
            data.depth.snapshot_stamp.store(data.depth.frame_seq.load(Ordering::Relaxed), Ordering::Relaxed);
        }
        if !passes.is_empty() || !clears.is_empty() || !transfers.is_empty() {
            data.depth.frame.lock_recover().merge_submitted(&passes, &clears, &transfers, &images);
        }
    }
}

pub(super) unsafe extern "system" fn queue_submit(queue: vk::Queue, count: u32, p_submits: *const vk::SubmitInfo<'_>, fence: vk::Fence) -> vk::Result {
    unsafe {
        let Some(data) = data_of(queue.as_raw()) else {
            if let Some(next) = crate::proc_addr::forward::<vk::PFN_vkQueueSubmit>("vkQueueSubmit") {
                return next(queue, count, p_submits, fence);
            }
            return vk::Result::ERROR_DEVICE_LOST;
        };
        // Classe submit: a observação é guardada; se panicar, a profundidade morre e o submit
        // original do jogo segue (fora do guard, uma vez só).
        if guarded(|| {
            if !data.is_dead() && data.depth.is_on() && !p_submits.is_null() {
                for submit in std::slice::from_raw_parts(p_submits, count as usize) {
                    if !submit.p_command_buffers.is_null() {
                        merge_submitted(&data, std::slice::from_raw_parts(submit.p_command_buffers, submit.command_buffer_count as usize));
                    }
                }
            }
        }).is_err() {
            data.depth.mark_dead("vkQueueSubmit");
        }
        crate::queue_lock::with(queue.as_raw(), || (data.device.fp_v1_0().queue_submit)(queue, count, p_submits, fence))
    }
}

pub(super) unsafe extern "system" fn queue_submit2(queue: vk::Queue, count: u32, p_submits: *const vk::SubmitInfo2<'_>, fence: vk::Fence) -> vk::Result {
    unsafe {
        let Some(data) = data_of(queue.as_raw()) else {
            if let Some(next) = crate::proc_addr::forward::<vk::PFN_vkQueueSubmit2>("vkQueueSubmit2") {
                return next(queue, count, p_submits, fence);
            }
            return vk::Result::ERROR_DEVICE_LOST;
        };
        let Some(next) = data.depth.next.queue_submit2 else { return vk::Result::ERROR_EXTENSION_NOT_PRESENT };
        if guarded(|| {
            if !data.is_dead() && data.depth.is_on() && !p_submits.is_null() {
                for submit in std::slice::from_raw_parts(p_submits, count as usize) {
                    if !submit.p_command_buffer_infos.is_null() {
                        let buffers: Vec<vk::CommandBuffer> = std::slice::from_raw_parts(submit.p_command_buffer_infos, submit.command_buffer_info_count as usize).iter().map(|i| i.command_buffer).collect();
                        merge_submitted(&data, &buffers);
                    }
                }
            }
        }).is_err() {
            data.depth.mark_dead("vkQueueSubmit2");
        }
        crate::queue_lock::with(queue.as_raw(), || next(queue, count, p_submits, fence))
    }
}

/// Lê o pedido da pessoa (`lrctl depth ...`) de tempos em tempos: `/dev/shm/.../depth-pick-<id da layer>`, com linhas
/// `candidate=N` e/ou `pass=N`.
pub(super) fn poll_pick(data: &DeviceData) {
    if data.depth.frames.fetch_add(1, Ordering::Relaxed) % 20 != 0 {
        return;
    }
    let Some(id) = crate::status::id() else { return };
    let text = ipc::read_control_file(&ipc::state_dir().join(format!("depth-pick-{id}")), 1024).unwrap_or_default();
    let number = |key: &str| text.lines().find_map(|l| l.strip_prefix(key)?.strip_prefix('=')?.trim().parse::<u32>().ok()).filter(|n| *n > 0);
    let signature = text.lines().find_map(|l| l.strip_prefix("signature=")).and_then(ipc::DepthSignature::parse);
    let pick = crate::depth::Pick { signature, candidate: number("candidate"), pass: number("pass"), clear: number("clear") };
    // Os ajustes de política (`lrctl depth policy`) valem na hora.
    let policy_text = ipc::read_control_file(&ipc::state_dir().join(format!("depth-policy-{id}")), 4096).unwrap_or_default();
    let flag = |key: &str| policy_text.lines().find_map(|l| l.strip_prefix(key)?.strip_prefix('=').map(|v| v.trim() == "on").filter(|_| matches!(l.split_once('=').map(|(_, v)| v.trim()), Some("on" | "off"))));
    let policy = crate::depth::Policy { split: flag("split"), copy: flag("copy"), snapshot: flag("snapshot"), resignal: flag("resignal") };
    {
        let mut current = data.depth.policy.lock_recover();
        if *current != policy {
            log!("política da profundidade: {:?}", policy);
            *current = policy;
        }
    }
    let mut current = data.depth.pick.lock_recover();
    if *current != pick {
        log!("pedido para a profundidade: assinatura {:?}, candidata {:?}, passe {:?}, limpeza {:?}", pick.signature.map(|s| s.text()), pick.candidate, pick.pass, pick.clear);
        *current = pick;
    }
}

/// Fim de um quadro (chamado no present): escolhe a candidata e publica a lista para o app de controle.
pub fn end_frame(data: &DeviceData, frame: (u32, u32)) {
    if !data.depth.is_on() {
        return;
    }
    unsafe { crate::depth::snapshot::reap_retired(data) };
    data.depth.pass_counter.store(0, Ordering::Relaxed);
    data.depth.clear_counter.store(0, Ordering::Relaxed);
    data.depth.draws_since_event.store(0, Ordering::Relaxed);
    let _ = std::mem::take(&mut *data.depth.frame_clears.lock_recover());
    // Idade da foto neste present (regra anti-ghosting: idade declarada; degradar é fase 5).
    let frame_now = data.depth.frame_seq.load(Ordering::Relaxed);
    let stamp = data.depth.snapshot_stamp.load(Ordering::Relaxed);
    data.depth.snapshot_age.store(if stamp == u64::MAX { u32::MAX } else { frame_now.saturating_sub(stamp).min(u64::from(u32::MAX - 1)) as u32 }, Ordering::Relaxed);
    data.depth.frame_seq.store(frame_now + 1, Ordering::Relaxed);
    poll_pick(data);
    // O present já usou a marca deste quadro (`copy_for_present`, antes de `end_frame`): começa a do próximo.
    data.depth.copied_frame.store(false, Ordering::Relaxed);
    let (frame_draws, frame_depth_draws) = (data.depth.frame_draws.swap(0, Ordering::Relaxed), data.depth.frame_depth_draws.swap(0, Ordering::Relaxed));
    let (frame_clear_attachments, frame_clear_images) = (data.depth.frame_clear_attachments.swap(0, Ordering::Relaxed), data.depth.frame_clear_images.swap(0, Ordering::Relaxed));
    let stats = std::mem::take(&mut *data.depth.frame.lock_recover());
    let screen_passes = data.depth.screen.take_frame();
    let screen_summary = crate::depth::screen::Screen::summary(&screen_passes);
    if stats.is_empty() {
        return;
    }
    let layouts = data.depth.image_layouts.lock_recover().clone();
    let mut candidates = stats.candidates(frame, &layouts);
    // O pedido da pessoa manda sobre a heurística, chaveado por ASSINATURA: a ordem da lista e o
    // handle mudam entre quadros/cenas/recriações, a assinatura não. O número antigo resolve uma
    // vez para a assinatura daquele momento e depois segue por ela.
    let pick = *data.depth.pick.lock_recover();
    let mut picked_by_number = false;
    {
        let wanted_sig = match (pick.signature, pick.candidate) {
            (Some(sig), _) => Some(sig),
            (None, Some(n)) => {
                let mut picked = data.depth.picked_image.lock_recover();
                if picked.0 != n {
                    *picked = (n, candidates.get(n as usize - 1).map(|c| c.signature));
                }
                picked.1
            }
            (None, None) => {
                *data.depth.picked_image.lock_recover() = (0, None);
                None
            }
        };
        if let Some(sig) = wanted_sig {
            // Assinatura exata (com ocorrência); se a ocorrência sumiu mas a base ficou, a primeira
            // da base herda — a imagem foi recriada e a idêntica que restou é a mesma candidata.
            let found = candidates.iter().find(|c| c.signature == sig).or_else(|| candidates.iter().find(|c| c.signature.base() == sig.base()));
            match found {
                // Só o que não dá para amostrar de jeito nenhum (MSAA sem `SAMPLED`) é recusado.
                Some(c) if c.unusable.is_some_and(crate::depth::observe::is_blocking) => {
                    if data.depth.refused_pick.swap(c.image, Ordering::Relaxed) != c.image {
                        log!("pedido ignorado: a candidata escolhida não serve para os efeitos");
                    }
                }
                Some(c) => {
                    let image = c.image;
                    for c in candidates.iter_mut() {
                        c.chosen = c.image == image;
                    }
                    picked_by_number = true;
                }
                None => {}
            }
        }
    }
    // Histerese por assinatura (ver `observe::sticky_step`): recriar a incumbente não zera.
    if !picked_by_number {
        let winner = candidates.iter().find(|c| c.chosen).map(|c| c.signature);
        let mut sticky = data.depth.sticky.lock_recover();
        let incumbent_usable = candidates.iter().any(|c| Some(c.signature) == sticky.0 && c.unusable.is_none());
        let (chosen_sig, next) = crate::depth::observe::sticky_step(*sticky, winner, incumbent_usable, STICKY_SWITCH_FRAMES);
        *sticky = next;
        if chosen_sig != winner {
            for c in candidates.iter_mut() {
                c.chosen = Some(c.signature) == chosen_sig;
            }
        }
    }
    let active = candidates.iter().find(|c| c.chosen).cloned();
    let now_image = active.as_ref().map_or(0, |c| c.image);
    data.depth.watched_image.store(now_image, Ordering::Relaxed);
    if data.depth.last_image.swap(now_image, Ordering::Relaxed) != now_image {
        data.depth.image_changes.fetch_add(1, Ordering::Relaxed);
    }

    // O que os efeitos recebem: a original (amostrável, com layout conhecido) ou, se pediram um passe, a foto dele.
    let linear = |format: i32| {
        unsafe { data.instance.instance.get_physical_device_format_properties(data.physical_device, vk::Format::from_raw(format)) }
            .optimal_tiling_features
            .contains(vk::FormatFeatureFlags::SAMPLED_IMAGE_FILTER_LINEAR)
    };
    // As limpezas que a regra atual enxerga, da imagem escolhida, por execução (submissão):
    // o mesmo conjunto de antes (ver `ClearRecord::counted`), agora atribuído ao quadro certo.
    let clear_events: Vec<crate::depth::ClearEvent> = match &active {
        Some(c) => stats.clears.iter().filter(|e| e.image == c.image && e.counted).map(|e| crate::depth::ClearEvent { draws_before: e.draws_before, splittable: e.splittable }).collect(),
        None => Vec::new(),
    };
    let clear_count = clear_events.len();
    let mut chosen = None;
    data.depth.snapshot_pass.store(0, Ordering::Relaxed);
    data.depth.snapshot_clear.store(0, Ordering::Relaxed);
    if let Some(c) = &active {
        // A regra automática da limpeza (como o "copiar antes de limpar" do ReShade): entre as limpezas da profundidade do
        // quadro, a primeira que apaga uma parte relevante deles é a da cena (a de mais desenhos vem depois, e o índice dela varia). O número da limpeza é estável de um quadro para o outro (o de
        // passes não é: o DXVK os divide como quer), e a escolha só muda depois de vários quadros discordando.
        let auto_clear = || {
            let mut state = data.depth.auto_clear.lock_recover();
            if state.0 != Some(c.signature) {
                *state = (Some(c.signature), 0, 0, 0);
            }
            let events: Vec<(u32, bool)> = clear_events.iter().map(|e| (e.draws_before, e.splittable)).collect();
            let best = crate::depth::observe::scene_clear(&events).unwrap_or(0);
            if state.1 == 0 {
                // Ainda sem escolha: só adota uma limpeza que aparece (a mesma) em vários quadros seguidos. Uma que aparece só de vez em
                // quando (a câmera, uma tela) faria a profundidade piscar entre a foto e a imagem ao vivo.
                if best != 0 && state.2 == best {
                    state.3 += 1;
                } else if best != 0 {
                    state.2 = best;
                    state.3 = 1;
                } else {
                    state.2 = 0;
                    state.3 = 0;
                }
                if state.3 >= AUTO_CLEAR_SWITCH_FRAMES {
                    crate::log::log!("profundidade: limpeza automática = {best} (de {clear_count}; desenhos antes de cada: {:?})", clear_events.iter().map(|e| e.draws_before).collect::<Vec<_>>());
                    *state = (Some(c.signature), best, best, 0);
                }
            } else if best == 0 {
                // Nenhuma limpeza relevante neste quadro: só esquece a escolha depois de muito tempo, e não enquanto a cena só encolheu.
                state.3 = if crate::depth::observe::clear_still_holds(&events, state.1, c.draws) { 0 } else { state.3 + 1 };
                if state.3 >= AUTO_SCENE_FORGET_FRAMES {
                    *state = (Some(c.signature), 0, 0, 0);
                }
            } else if best == state.1 {
                state.2 = best;
                state.3 = 0;
            } else if best == state.2 {
                state.3 += 1;
                if state.3 >= AUTO_CLEAR_SWITCH_FRAMES {
                    crate::log::log!("profundidade: limpeza automática mudou de {} para {best} (desenhos antes de cada: {:?})", state.1, clear_events.iter().map(|e| e.draws_before).collect::<Vec<_>>());
                    *state = (Some(c.signature), best, best, 0);
                }
            } else {
                state.2 = best;
                state.3 = 1;
            }
            // O quadro pode ter menos limpezas que o número escolhido (o Rocket League alterna entre 2 e 3, por exemplo): o pedido vale pelo que o
            // último quadro teve (a última limpeza que existe), e a foto continua sendo gravada todo quadro. Antes a regra não copiava nesses quadros,
            // a profundidade ficava congelada na foto antiga por 30 quadros e depois a escolha era largada e refeita (a profundidade ao vivo,
            // errada, aparecia nos 8 quadros seguintes).
            (state.1 > 0).then_some(if clear_count > 0 { state.1.min(clear_count as u32) } else { state.1 })
        };
        // Um pedido da pessoa (passe ou limpeza) manda; senão a regra da limpeza; senão a do passe (jogos sem limpezas que se
        // possa partir, como os de passes de renderização clássicos).
        let msaa = c.samples > 1;
        // Uma imagem MSAA só serve resolvida. O resolve sai uma vez: antes da limpeza escolhida, como nas
        // outras, ou, sem limpeza que valha, depois do último passe conhecido do quadro anterior (ou do passe
        // pedido pela pessoa); se o quadro tiver menos passes e o ponto não chegar, o present resolve como
        // reserva. Sem histórico (primeiro quadro, candidata nova), o reserva declarado é resolver depois de
        // todos os passes. Num dispositivo em que o resolve não pode ir no meio do quadro do jogo, sobra só o present.
        let resolve_fits = crate::depth::resolve::fits_game_commands(data);
        // Diagnóstico dos Xid 69: `LINUX_RESHADE_DEPTH_NO_SNAPSHOT=1` não parte passes nem copia a profundidade (os efeitos leem a imagem do
        // jogo, que pode estar velha ou limpa). Se os erros da GPU somem, a causa é a cópia dentro dos command buffers do jogo.
        let no_snapshot = !data.depth.snapshot_on();
        let wanted_clear = if no_snapshot || pick.pass.is_some() || (msaa && !resolve_fits) { None } else { pick.clear.or_else(auto_clear) };
        let auto_pass = || {
            // Com histerese: depois de usar a foto de um passe, só volta à imagem original se o jogo ficar muito tempo sem
            // recomeçar a imagem; o número do passe acompanha o último visto. Sem isso, a escolha trocava entre foto e
            // original a cada poucos quadros e a cadeia era reconstruída toda vez.
            let mut state = data.depth.auto_scene.lock_recover();
            if state.0 != Some(c.signature) {
                *state = (Some(c.signature), None, 0);
            }
            match (state.1, crate::depth::observe::scene_pass(stats.passes_of(c.image))) {
                (_, Some(p)) => *state = (Some(c.signature), Some(p), 0),
                (Some(_), None) => {
                    state.2 += 1;
                    if state.2 >= AUTO_SCENE_FORGET_FRAMES {
                        *state = (Some(c.signature), None, 0);
                    }
                }
                (None, None) => {}
            }
            state.1
        };
        let wanted_pass = if no_snapshot || wanted_clear.is_some() {
            None
        } else if msaa {
            resolve_fits.then(|| msaa_capture_pass(pick.pass, stats.passes_of(c.image).len()))
        } else {
            pick.pass.or_else(auto_pass)
        };
        // Modo cópia (o do ReShade): sempre há foto, e a cópia da hora dos efeitos a renova quando nenhuma regra copiou no quadro.
        let copy_live = data.depth.copy_on() && !no_snapshot && !msaa && c.sampled && c.layout != 0;
        // A imagem viva também serve de reserva do resolve MSAA no present.
        let resolved = msaa && !no_snapshot;
        *data.depth.live.lock_recover() = (copy_live || resolved).then_some(crate::depth::Live { image: c.image, format: c.format, samples: c.samples, width: c.width, height: c.height });
        // O formato publicado aos efeitos é o da FOTO, não o da imagem do jogo.
        let foto_format = crate::depth::resolve::photo_format(c.samples, c.format, resolve_fits);
        let snapshot = (wanted_pass.is_some() || wanted_clear.is_some() || copy_live || resolved).then_some(()).and_then(|()| {
            // A foto: precisa da imagem da foto, e a imagem original precisa ter TRANSFER_SRC (armado). MSAA: foto de uma amostra.
            unsafe { crate::depth::snapshot::ensure(data, vk::Format::from_raw(foto_format), c.width, c.height, msaa) }
        });
        match snapshot {
            Some(image) => {
                data.depth.snapshot_pass.store(wanted_pass.unwrap_or(0), Ordering::Relaxed);
                data.depth.snapshot_clear.store(wanted_clear.unwrap_or(0), Ordering::Relaxed);
                // Antes da primeira foto a imagem não tem layout: os efeitos só a recebem depois.
                if data.depth.snapshot_written.load(Ordering::Relaxed) || copy_live || msaa {
                    chosen = Some(crate::depth::Chosen { image: image.as_raw(), format: foto_format, layout: vk::ImageLayout::DEPTH_STENCIL_READ_ONLY_OPTIMAL.as_raw(), width: c.width, height: c.height, linear: linear(foto_format) });
                }
            }
            // Sem foto, os efeitos leem a imagem do jogo. A MSAA não serve: eles esperam uma amostra por pixel.
            None if c.sampled && c.layout != 0 && !msaa => {
                chosen = Some(crate::depth::Chosen { image: c.image, format: c.format, layout: c.layout, width: c.width, height: c.height, linear: linear(c.format) });
            }
            None => {}
        }
    }
    *data.depth.chosen.lock_recover() = chosen;

    let mut last = data.depth.last_published.lock_recover();
    // Para entender o que o jogo desenha na profundidade (e achar o ponto certo de usá-la): os passes da escolhida.
    let mut passes_summary = String::new();
    if let Some(c) = &active {
        let briefs: Vec<String> = stats
            .passes_of(c.image)
            .iter()
            .enumerate()
            .filter(|(_, p)| p.draws > 0 || !matches!(p.load, crate::depth::observe::LoadOp::Load))
            .map(|(i, p)| format!("{}:{}d/{}i {:?}->{:?}", i + 1, p.draws, p.indirect, p.load, p.store))
            .collect();
        passes_summary = briefs.join(" ");
        if !screen_summary.is_empty() {
            passes_summary = format!("tela: {screen_summary} | {passes_summary}");
        }
        // Os contadores mudam a cada quadro: só se atualizam de 90 em 90, para não reescrever o status sem parar.
        {
            let mut diag = data.depth.diag.lock_recover();
            if data.depth.diag_frames.fetch_add(1, Ordering::Relaxed) % 90 == 0 || diag.is_empty() {
                *diag = format!(
                    "trocas da imagem: {}, reconstruções da cadeia: {}; um quadro: {} desenhos ({} em passes com profundidade), limpezas de profundidade fora de passe: {} de anexos e {} de imagens; limpeza escolhida: {} de {} [desenhos antes de cada uma: {}]; última mudança que reconstruiu: {}; presents sem efeito/com efeito: {}/{}; passes partidos/pulados: {}/{}; resolves MSAA: {}",
                    data.depth.image_changes.load(Ordering::Relaxed),
                    data.depth.chain_rebuilds.load(Ordering::Relaxed),
                    frame_draws,
                    frame_depth_draws,
                    frame_clear_attachments,
                    frame_clear_images,
                    data.depth.snapshot_clear.load(Ordering::Relaxed),
                    clear_count,
                    clear_events.iter().map(|e| format!("{}{}", e.draws_before, if e.splittable { "" } else { "!" })).collect::<Vec<_>>().join(" "),
                    data.depth.last_key_change.lock_recover(),
                    data.depth.fx_presents[0].load(Ordering::Relaxed),
                    data.depth.fx_presents[1].load(Ordering::Relaxed),
                    data.depth.splits_done.load(Ordering::Relaxed),
                    data.depth.splits_skipped.load(Ordering::Relaxed),
                    data.depth.msaa_resolves.load(Ordering::Relaxed),
                );
            }
            passes_summary = format!("{} | {passes_summary}", *diag);
        }
        // O resumo tem contadores e muda quase a cada quadro: só se registra de 90 em 90 e, passado o começo, bem menos (era 81% do log de
        // uma sessão de 24 minutos). O que vale agora está sempre em `lrctl depth diag`.
        let frame = u64::from(data.depth.diag_frames.load(Ordering::Relaxed));
        if frame % 90 == 1 && data.depth.passes_logged.lock_recover().due(&passes_summary, frame) {
            log!("passes da profundidade escolhida: {passes_summary}");
        }
    }
    if *last != candidates {
        if let Some(c) = &active {
            let key = |c: &crate::depth::observe::Candidate| (c.width, c.height, c.format, c.load, c.store, c.reversed);
            if last.iter().find(|p| p.chosen).map(key) != Some(key(c)) {
                log!(
                    "profundidade escolhida: {}x{} formato {} · {} desenhos, {} vértices, {} passe(s) · começa com {:?}, termina com {:?} · invertida: {:?}",
                    c.width,
                    c.height,
                    c.format,
                    c.draws,
                    c.vertices,
                    c.passes,
                    c.load,
                    c.store,
                    c.reversed
                );
            }
        }
        // Para entender jogos em que a comparação de profundidade não aparece: o que os pipelines criados declaram.
        {
            let pipelines = data.depth.pipelines.read_recover();
            let count = |c: Compare| pipelines.values().filter(|v| v.compare == c).count();
            let (greater, less, other) = (count(Compare::Greater), count(Compare::Less), count(Compare::Other));
            let mut logged = data.depth.pipelines_logged.lock_recover();
            if *logged != (greater, less, other) {
                *logged = (greater, less, other);
                log!("pipelines com teste de profundidade fixo: {greater} comparam 'maior', {less} 'menor', {other} outros");
            }
        }
        *last = candidates.clone();
    }
    // Estado da regra + log de DECISÕES (não de quadros): só registra quando a escolha, o ponto
    // de captura ou a orientação mudam. A margem é desenhos da escolhida menos a segunda utilizável.
    {
        let automatic = candidates.iter().find(|c| c.automatic).map(|c| c.signature);
        let margin = match &active {
            Some(c) => {
                let runner = candidates.iter().filter(|o| o.image != c.image && o.unusable.is_none()).map(|o| o.draws).max().unwrap_or(0);
                i64::from(c.draws) - i64::from(runner)
            }
            None => 0,
        };
        let capture = if data.depth.snapshot_clear.load(Ordering::Relaxed) > 0 {
            format!("clear:{}", data.depth.snapshot_clear.load(Ordering::Relaxed))
        } else if data.depth.snapshot_pass.load(Ordering::Relaxed) == ALL_PASSES {
            "pass:all".to_string()
        } else if data.depth.snapshot_pass.load(Ordering::Relaxed) > 0 {
            format!("pass:{}", data.depth.snapshot_pass.load(Ordering::Relaxed))
        } else if chosen.is_some() {
            "live".to_string()
        } else {
            "none".to_string()
        };
        let sticky = *data.depth.sticky.lock_recover();
        let auto_clear = data.depth.auto_clear.lock_recover().1;
        let auto_pass = data.depth.auto_scene.lock_recover().1;
        let mut rule = data.depth.rule_state.lock_recover();
        let chosen_sig = active.as_ref().map(|c| c.signature);
        if rule.chosen != chosen_sig || rule.capture != capture {
            rule.since_frame = frame_now;
        }
        *rule = crate::depth::RuleState {
            chosen: chosen_sig,
            automatic,
            capture: capture.clone(),
            since_frame: rule.since_frame,
            sticky_challenger: sticky.1,
            sticky_frames: sticky.2,
            auto_clear,
            auto_pass,
            margin_draws: margin,
            state: if picked_by_number { "manual" } else if sticky.2 > 0 { "sticky" } else if active.is_some() { "automatic" } else { "none" },
        };
        // Sem a margem: ela muda a cada quadro e o log é de decisões, não de quadros (a
        // margem corrente vai no status/diagnóstico estruturado).
        let decision = format!(
            "sig={} capture={} reversed={:?} state={} automatic={} challenger={}",
            chosen_sig.map_or_else(|| "none".to_string(), |s| s.text()),
            capture,
            active.as_ref().and_then(|c| c.reversed),
            rule.state,
            rule.automatic.map_or_else(|| "none".to_string(), |s| s.text()),
            rule.sticky_challenger.map_or_else(|| "none".to_string(), |s| s.text())
        );
        if data.depth.decision_log.lock_recover().due(&decision, frame_now) {
            log!("depth-decision v1 frame={frame_now} {decision} age={}", data.depth.snapshot_age.load(Ordering::Relaxed));
        }
    }
    // Shadow mode (fase 5, passo 1): o decisor novo roda sobre a mesma telemetria e só
    // loga/publica a divergência contra a cascata. Nada aqui alimenta `chosen`,
    // `snapshot_clear/pass` ou macros — o comportamento observável é o da cascata.
    let shadow_output = {
        use crate::depth::shadow::{Capture as ShadowCapture, Cascade, CascadeState, Input as ShadowInput};
        let inputs: Vec<crate::depth::shadow::CandidateInput> = candidates
            .iter()
            .take(16)
            .map(|c| crate::depth::shadow::candidate_input(c, stats.passes_of(c.image), &stats.clears, &stats.transfers))
            .collect();
        let [path, direct_path] = [false, true].map(|direct| crate::depth::shadow::color_path(direct, &stats.transfers, &screen_passes));
        let rule = data.depth.rule_state.lock_recover().clone();
        let cascade_capture = if data.depth.snapshot_clear.load(Ordering::Relaxed) > 0 {
            ShadowCapture::Clear(data.depth.snapshot_clear.load(Ordering::Relaxed))
        } else if data.depth.snapshot_pass.load(Ordering::Relaxed) == ALL_PASSES {
            ShadowCapture::PassAll
        } else if data.depth.snapshot_pass.load(Ordering::Relaxed) > 0 {
            ShadowCapture::Pass(data.depth.snapshot_pass.load(Ordering::Relaxed))
        } else if chosen.is_some() {
            ShadowCapture::Live
        } else {
            ShadowCapture::None
        };
        let cascade = Cascade {
            chosen: active.as_ref().map(|c| c.signature),
            capture: cascade_capture,
            reversed: active.as_ref().and_then(|c| c.reversed),
            state: match rule.state {
                "manual" => CascadeState::Manual,
                "sticky" => CascadeState::Sticky,
                "automatic" => CascadeState::Automatic,
                _ => CascadeState::None,
            },
            msaa: active.as_ref().is_some_and(|c| c.samples > 1),
        };
        let input = ShadowInput {
            frame,
            candidates: &inputs,
            candidates_truncated: candidates.len() > inputs.len(),
            path,
            direct_path,
            pre_transform: data.depth.pre_transform.load(Ordering::Relaxed),
            cascade,
        };
        let output = data.depth.shadow.lock_recover().step(&input);
        if output.log_needed {
            let sig = |s: Option<ipc::DepthSignature>| s.map_or_else(|| "none".to_string(), |s| s.text());
            let boolean = |b: Option<bool>| match b {
                Some(true) => "yes",
                Some(false) => "no",
                None => "none",
            };
            log!(
                "depth-shadow v1 frame={frame_now} candidate={} candidate_state={} candidate_margin_milli={} candidate_reason={} cascade_candidate={} cascade_state={} segment={} segment_state={} segment_margin_milli={} segment_reason={} cascade_capture={} reversed={} reversed_state={} reversed_margin_milli={} reversed_reason={} cascade_reversed={} upside={} upside_state={} upside_margin_milli={} upside_reason={} color_path={} candidates_truncated={} diverge_candidate={} diverge_segment={} diverge_reversed={} counters=frames:{},informative:{},candidate_agree:{},candidate_diverge:{},candidate_abstain:{},segment_agree:{},segment_diverge:{},segment_abstain:{},reversed_agree:{},reversed_diverge:{},reversed_abstain:{},upside_decided:{},upside_abstain:{},manual:{}",
                sig(output.candidate.value),
                output.candidate.state.text(),
                output.candidate.margin_milli,
                output.candidate.reason,
                sig(cascade.chosen),
                rule.state,
                output.segment.value.map_or_else(|| "none".to_string(), |c| c.text()),
                output.segment.state.text(),
                output.segment.margin_milli,
                output.segment.reason,
                cascade.capture.text(),
                boolean(output.reversed.value),
                output.reversed.state.text(),
                output.reversed.margin_milli,
                output.reversed.reason,
                boolean(cascade.reversed),
                boolean(output.upside.value),
                output.upside.state.text(),
                output.upside.margin_milli,
                output.upside.reason,
                output.path.text(),
                output.candidates_truncated,
                output.candidate_diverges,
                output.segment_diverges,
                output.reversed_diverges,
                output.counters.frames,
                output.counters.informative,
                output.counters.candidate_agree,
                output.counters.candidate_diverge,
                output.counters.candidate_abstain,
                output.counters.segment_agree,
                output.counters.segment_diverge,
                output.counters.segment_abstain,
                output.counters.reversed_agree,
                output.counters.reversed_diverge,
                output.counters.reversed_abstain,
                output.counters.upside_decided,
                output.counters.upside_abstain,
                output.counters.manual_frames,
            );
        }
        output
    };
    {
        let rule = data.depth.rule_state.lock_recover().clone();
        let age = data.depth.snapshot_age.load(Ordering::Relaxed);
        let diag = ipc::DepthDiag {
            frame: frame_now,
            capture: rule.capture.clone(),
            since_frame: rule.since_frame,
            state: rule.state.to_string(),
            margin_draws: rule.margin_draws,
            snapshot_age: (age != u32::MAX).then_some(age),
            pre_transform: data.depth.pre_transform.load(Ordering::Relaxed),
            submits: data.depth.submits.load(Ordering::Relaxed),
            sticky_frames: rule.sticky_frames,
            auto_clear: rule.auto_clear,
            auto_pass: rule.auto_pass,
            shadow: Some(ipc::DepthShadow {
                candidate: shadow_output.candidate.value,
                candidate_state: shadow_output.candidate.state.text().into(),
                candidate_margin_milli: shadow_output.candidate.margin_milli,
                candidate_reason: shadow_output.candidate.reason.into(),
                segment: shadow_output.segment.value.map_or_else(|| "none".to_string(), |c| c.text()),
                segment_state: shadow_output.segment.state.text().into(),
                segment_margin_milli: shadow_output.segment.margin_milli,
                segment_reason: shadow_output.segment.reason.into(),
                reversed: shadow_output.reversed.value,
                reversed_state: shadow_output.reversed.state.text().into(),
                reversed_margin_milli: shadow_output.reversed.margin_milli,
                reversed_reason: shadow_output.reversed.reason.into(),
                upside: shadow_output.upside.value,
                upside_state: shadow_output.upside.state.text().into(),
                upside_margin_milli: shadow_output.upside.margin_milli,
                upside_reason: shadow_output.upside.reason.into(),
                color_path: shadow_output.path.text().into(),
                counters: ipc::DepthShadowCounters {
                    frames: shadow_output.counters.frames,
                    informative: shadow_output.counters.informative,
                    candidate_agree: shadow_output.counters.candidate_agree,
                    candidate_diverge: shadow_output.counters.candidate_diverge,
                    candidate_abstain: shadow_output.counters.candidate_abstain,
                    segment_agree: shadow_output.counters.segment_agree,
                    segment_diverge: shadow_output.counters.segment_diverge,
                    segment_abstain: shadow_output.counters.segment_abstain,
                    reversed_agree: shadow_output.counters.reversed_agree,
                    reversed_diverge: shadow_output.counters.reversed_diverge,
                    reversed_abstain: shadow_output.counters.reversed_abstain,
                    upside_decided: shadow_output.counters.upside_decided,
                    upside_abstain: shadow_output.counters.upside_abstain,
                    manual_frames: shadow_output.counters.manual_frames,
                },
            }),
        };
        let clears: Vec<ipc::DepthClearStatus> = match &active {
            Some(c) => stats
                .clears
                .iter()
                .filter(|e| e.image == c.image)
                .map(|e| ipc::DepthClearStatus {
                    draws_before: e.draws_before,
                    splittable: e.splittable,
                    kind: match e.kind {
                        crate::depth::observe::ClearKind::LoadClear => "load_clear",
                        crate::depth::observe::ClearKind::Restart => "restart",
                        crate::depth::observe::ClearKind::Attachments => "attachments",
                        crate::depth::observe::ClearKind::DepthStencilImage => "depth_stencil_image",
                    }
                    .into(),
                    depth: e.depth,
                    stencil: e.stencil,
                    partial: e.partial,
                    counted: e.counted,
                })
                .collect(),
            None => Vec::new(),
        };
        let pass_list: Vec<ipc::DepthPassStatus> = match &active {
            Some(c) => stats
                .passes_of(c.image)
                .iter()
                .map(|p| ipc::DepthPassStatus {
                    draws: p.draws,
                    indirect: p.indirect,
                    load: format!("{:?}", p.load).to_lowercase(),
                    store: format!("{:?}", p.store).to_lowercase(),
                    area: p.area,
                    area_offset: p.area_offset,
                })
                .collect(),
            None => Vec::new(),
        };
        let diagnostic = ipc::DepthDiagnostic {
            game: crate::status::game_id(),
            frame: diag.frame,
            capture: diag.capture.clone(),
            since_frame: diag.since_frame,
            state: diag.state.clone(),
            margin_draws: diag.margin_draws,
            snapshot_age: diag.snapshot_age,
            pre_transform: diag.pre_transform,
            submits: diag.submits,
            candidates: candidates.iter().map(to_status).collect(),
            clears: clears.clone(),
            passes: pass_list.clone(),
            transfers: stats
                .transfers
                .iter()
                .map(|t| format!("{} src={:#x} dst={:#x} src_offset={:?} dst_offset={:?} extent={:?} regions={} flip_y={} src_depth={} dst_depth={} dst_screen={}", t.kind, t.src, t.dst, t.src_offset, t.dst_offset, t.extent, t.regions, t.flip_y, t.src_is_depth, t.dst_is_depth, t.dst_to_screen))
                .collect(),
            shadow: diag.shadow.clone(),
            shadow_scores: shadow_output.scores[..shadow_output.score_count]
                .iter()
                .flatten()
                .map(|s| {
                    format!(
                        "{} score_milli={} veto={} aspect_milli={} work_milli={} group_milli={} structure_milli={} stability_milli={}",
                        s.signature.text(),
                        s.score_milli,
                        s.veto.unwrap_or("-"),
                        s.aspect_milli,
                        s.work_milli,
                        s.group_milli,
                        s.structure_milli,
                        s.stability_milli
                    )
                })
                .collect(),
        };
        crate::status::set_depth(candidates.iter().map(to_status).collect(), passes_summary, diag, clears, pass_list, diagnostic);
    }
}

/// Libera o que a observação criou (a imagem da foto). Chamado ao destruir o dispositivo.
pub fn destroy(data: &DeviceData) {
    unsafe { crate::depth::snapshot::destroy(data) };
}

pub(super) fn to_status(c: &crate::depth::observe::Candidate) -> ipc::DepthStatus {
    let load = match c.load {
        LoadOp::Load => "load",
        LoadOp::Clear => "clear",
        LoadOp::DontCare => "dont_care",
        LoadOp::None => "none",
    };
    let store = match c.store {
        StoreOp::Store => "store",
        StoreOp::DontCare => "dont_care",
        StoreOp::None => "none",
    };
    ipc::DepthStatus {
        width: c.width,
        height: c.height,
        format: c.format,
        samples: c.samples,
        draws: c.draws,
        vertices: c.vertices,
        passes: c.passes,
        load: load.into(),
        store: store.into(),
        reversed: c.reversed,
        last_pass: c.last_pass,
        chosen: c.chosen,
        automatic: c.automatic,
        unusable: c.unusable.map(String::from),
        sampled: c.sampled,
        layout: c.layout,
        signature: Some(c.signature),
        greater: c.greater,
        less: c.less,
        first_clear_milli: c.first_clear.map(|v| (v * 1000.0) as i32),
        area: c.area,
        area_offset: c.area_offset,
        viewport_milli: [(c.viewport.x * 1000.0) as i32, (c.viewport.y * 1000.0) as i32, (c.viewport.width * 1000.0) as i32, (c.viewport.height * 1000.0) as i32],
        viewport_source: match c.viewport.source {
            crate::depth::observe::ViewportSource::Dynamic => "dynamic",
            crate::depth::observe::ViewportSource::Pipeline => "pipeline",
            crate::depth::observe::ViewportSource::Unknown => "unknown",
        }
        .into(),
        viewport_changes: c.viewport.changes,
        colors: c.colors[..c.color_count as usize]
            .iter()
            .map(|a| format!("{}:{:?}:{:?}:{}:{}", a.format, a.load, a.store, u8::from(a.to_screen), u8::from(a.resolve)))
            .collect::<Vec<_>>()
            .join(";"),
        clears: c.clears,
        scene_clears: c.scene_clears,
        partial_clears: c.partial_clears,
        stencil_only_clears: c.stencil_only_clears,
    }
}

#[cfg(test)]
mod msaa_capture_tests {
    use super::{ALL_PASSES, msaa_capture_pass};

    #[test]
    fn the_msaa_resolve_happens_once_at_the_last_known_pass() {
        assert_eq!(msaa_capture_pass(None, 7), 7, "um resolve, depois do último passe conhecido");
        assert_eq!(msaa_capture_pass(Some(3), 7), 3, "o pedido da pessoa manda");
        assert_eq!(msaa_capture_pass(None, 0), ALL_PASSES, "sem histórico, a reserva declarada é todos os passes");
    }
}
