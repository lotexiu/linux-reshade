//! O que acontece a cada present: aplicar a cadeia (`process`) e as consultas sobre os swapchains.

use super::*;
use vk_layer::guard::MutexRecover as _;

/// Atraso de teste da thread de criação (ver o uso em `process`); lido uma vez só.
fn test_build_delay() -> Option<std::time::Duration> {
    static DELAY: std::sync::OnceLock<Option<std::time::Duration>> = std::sync::OnceLock::new();
    *DELAY.get_or_init(|| std::env::var("LINUX_RESHADE_TEST_BUILD_DELAY_MS").ok().and_then(|v| v.parse::<u64>().ok()).filter(|ms| *ms > 0).map(std::time::Duration::from_millis))
}

/// Trata um present: atualiza o estado do efeito do swapchain (sempre) e, com os efeitos ligados,
/// aplica o efeito. Devolve o semáforo que o present deve esperar no lugar dos originais; `None`
/// significa "apresente como o jogo pediu".
///
/// # Safety
/// `info` deve ser o `VkPresentInfoKHR` recebido do jogo, e `queue` a fila do present.
pub unsafe fn process(data: &DeviceData, queue: vk::Queue, info: &vk::PresentInfoKHR<'_>, enabled: bool, allow_resignal: bool) -> Option<vk::Semaphore> {
    // Vários swapchains num mesmo present compartilham a lista de espera: fora do caso comum.
    if info.swapchain_count != 1 {
        return None;
    }
    unsafe {
        reap_semaphores(&data.device, false);
        // Cadeias aposentadas por fence que não sinalizou: destruídas assim que sinalizarem.
        reap_retired_chains(&data.device, false);
        let swapchain = *info.p_swapchains;
        let index = *info.p_image_indices as usize;

        // O mutex do mapa só acha o swapchain; quem serializa o present é o mutex dele. Os outros
        // swapchains (e o destroy deles) não esperam a carga de bundle, a fence ou o envio daqui.
        let fx_arc = data.swapchains.lock_recover().get(&swapchain.as_raw()).cloned()?;

        // Mesmo com os efeitos desligados: é aqui que se descobre que falta um bundle para esta
        // resolução, e o app de controle só sabe a tempo de compilá-lo se a layer avisar já. A
        // resolução lê o disco, então roda sem nenhum lock de swapchain; a aplicação, sob o dele.
        let epoch = bundle::epoch();
        let to_resolve = {
            let fx = fx_arc.lock_recover();
            (fx.seen_epoch != epoch && fx.unusable.is_none()).then_some((fx.extent.width, fx.extent.height))
        };
        let resolved = to_resolve.map(|(width, height)| bundle::resolve(width, height));
        let mut fx_guard = fx_arc.lock_recover();
        let fx = &mut *fx_guard;
        if fx.seen_epoch != epoch {
            match resolved {
                // A época avançou durante a carga: este present segue com a cadeia atual e o
                // próximo resolve a escolha nova (aplicar a velha aposentaria a cadeia à toa).
                Some(resolved) if bundle::epoch() == epoch => fx.on_epoch(data, epoch, resolved),
                Some(_) => {}
                None => fx.seen_epoch = epoch, // swapchain inutilizável: nada a resolver
            }
        }
        CHAIN_BUILDING.store(matches!(fx.fx, Fx::Building(_)), std::sync::atomic::Ordering::Relaxed);
        if !enabled || fx.unusable.is_some() || index >= fx.images.len() {
            if !enabled && crate::stats::enabled() {
                // Sem efeitos rodando, a medição da GPU de antes não vale mais.
                crate::stats::set_gpu(None, &[]);
            }
            return None;
        }

        // Uma etapa pede profundidade: liga a observação (custo zero enquanto nenhuma pede).
        let needs_depth = steps_need_depth(&fx.steps);
        if needs_depth {
            data.depth.need();
        }
        // A profundidade escolhida mudou (outra imagem, outro layout, apareceu ou sumiu): reconstrói a cadeia.
        if needs_depth && let Fx::Ready(built) = &fx.fx {
            let now = data.depth.chosen().map(|d| (d.image, d.layout));
            if built.depth_key != now {
                let old = built.depth_key;
                fx.retire(&data.device);
                data.depth.chain_rebuilds.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                *data.depth.last_key_change.lock_recover() = format!("{old:x?} -> {now:x?}");
                log!("cadeia: reconstrução pedida (motivo=profundidade escolhida mudou {old:x?} -> {now:x?}, swapchain={:#x})", fx.handle);
            }
        }

        if needs_depth && matches!(fx.fx, Fx::Failed(_)) && fx.failed_depth != data.depth.chosen().map(|d| (d.image, d.layout)) {
            fx.fx = Fx::Unbuilt;
        }

        if matches!(fx.fx, Fx::Unbuilt) {
            if fx.steps.is_empty() {
                return None; // sem bundle para esta resolução: nada a desenhar
            }
            let family = *data.queues.lock_recover().get(&queue.as_raw())?;
            // A criação (a compilação dos shaders pelo driver leva segundos) roda noutra thread: o jogo continua sem o efeito
            // até ela terminar, em vez de parar.
            let depth = if steps_need_depth(&fx.steps) { data.depth.chosen() } else { None };
            let args = BuildArgs {
                device: data.device.clone(),
                memory: data.memory,
                images: fx.images.clone(),
                format: fx.format,
                extent: fx.extent,
                steps: fx.steps.clone(),
                depth,
                queue_family: family,
                set_loader_data: data.set_loader_data,
            };
            let signature = signature(&fx.steps);
            // Uma cadeia aposentada que tem efeitos iguais aos novos (mesmo bundle, técnica e profundidade) os cede: só o que mudou é
            // criado, e o que não mudou segue com o histórico (os efeitos temporais não "piscam" porque outro foi ligado).
            let depth_key_now = depth.map(|d| (d.image, d.layout));
            let mut plan: Option<SendPlan> = None;
            if let Some(old) = fx.retiring.as_mut()
                && old.depth_key == depth_key_now
                && old.fences.len() == fx.images.len()
            {
                let chain_steps: Vec<Step<'_>> = fx.steps.iter().map(|s| Step { bundle: &s.bundle, technique: s.technique }).collect();
                if old.chain.shared_mut().merge_scan(&chain_steps) {
                    let mut available: Vec<Option<(u64, usize)>> = old.chain.keys().into_iter().map(Some).collect();
                    let reuse: Vec<Option<usize>> = fx
                        .steps
                        .iter()
                        .map(|s| {
                            let position = available.iter().position(|k| *k == Some((s.bundle.id, s.technique)));
                            if let Some(p) = position {
                                available[p] = None;
                            }
                            position
                        })
                        .collect();
                    if reuse.iter().any(Option::is_some) {
                        plan = Some(SendPlan(reuse, old.chain.take_shared()));
                    }
                }
            }
            let incremental = plan.is_some();
            let steps_for_job = fx.steps.clone();
            let (result_tx, result_rx) = std::sync::mpsc::channel();
            let owner = swapchain.as_raw();
            let work = move || {
                // Teste do resize durante a criação (`scripts/dev.sh smoke-resize`):
                // `LINUX_RESHADE_TEST_BUILD_DELAY_MS` segura a thread de criação antes de ela
                // tocar nas imagens, para a recriação do swapchain cair no meio da criação
                // de forma determinística, sem depender do tempo de compilação do driver.
                if let Some(delay) = test_build_delay() {
                    std::thread::sleep(delay);
                }
                let out = SendOut(match plan {
                    Some(SendPlan(reuse, shared)) => build_partial(args, reuse, shared),
                    None => build_chain(args).map(Output::Full).map_err(|why| Failure { why, shared: None }),
                });
                // Antes de entregar: quem espera o resultado (present, destroy, resize) só
                // acorda depois desta linha, e o log separa "ainda criando" de "terminou".
                log!("criação da cadeia terminou (swapchain={owner:#x})");
                let _ = result_tx.send(out);
            };
            match std::thread::Builder::new().name("lr-build".into()).spawn(work) {
                Ok(thread) => {
                    log!("criação da cadeia iniciada noutra thread ({} etapa(s){}, epoch={epoch}, swapchain={:#x} {}x{}, profundidade={:?})", fx.steps.len(), if incremental { ", só as que mudaram" } else { "" }, swapchain.as_raw(), fx.extent.width, fx.extent.height, depth.map(|d| d.image));
                    fx.fx = Fx::Building(Job { thread: Some(thread), result: Some(result_rx), steps: steps_for_job, incremental, signature, depth_image: depth.map(|d| d.image), depth_key: depth_key_now, started: Instant::now() });
                }
                Err(e) => {
                    log!("não consegui criar a thread da cadeia: {e}");
                    fx.set_state(EffectState::Failed(format!("thread: {e}")));
                    fx.fx = Fx::Failed(format!("thread: {e}"));
                }
            }
            // Com uma cadeia aposentada o quadro segue com ela; sem nenhuma, passa sem efeito.
            if fx.retiring.is_none() {
                return None;
            }
        }
        let build_finished = matches!(&fx.fx, Fx::Building(job) if job.thread.as_ref().is_some_and(|t| t.is_finished()));
        if matches!(&fx.fx, Fx::Building(_)) && !build_finished && fx.retiring.is_none() {
            return None; // ainda criando: o quadro passa sem o efeito
        }
        if build_finished && let Fx::Building(job) = &mut fx.fx {
            let started = job.started;
            let built_with = job.depth_key;
            let job_steps = std::mem::take(&mut job.steps);
            let incremental = job.incremental;
            // A thread já terminou (conferido acima): o resultado está no canal e o join não espera.
            let result = match (job.result.take(), job.thread.take()) {
                (Some(result), Some(thread)) => {
                    let out = result.recv();
                    let _ = thread.join();
                    out.map_err(|_| -> Box<dyn std::any::Any + Send> { Box::new("sem resultado") })
                }
                _ => Err(Box::new("sem thread") as Box<dyn std::any::Any + Send>),
            };
            let outcome: Result<Built, (String, Option<postfx::shared::Shared>)> = match result {
                Ok(SendOut(Ok(Output::Full(built)))) => Ok(built),
                Ok(SendOut(Ok(Output::Partial(partial)))) => assemble_partial(fx.retiring.take(), partial, &job_steps, built_with, &data.device, fx.handle),
                Ok(SendOut(Err(failure))) => Err((failure.why, failure.shared)),
                Err(_) => Err(("the chain creation thread failed".to_string(), None)),
            };
            fx.fx = match outcome {
                Ok(mut built) => {
                    // A inicialização das texturas (só as dos efeitos novos) precisa da fila: aqui, na thread que a usa.
                    match crate::queue_lock::with(queue.as_raw(), || built.chain.finish_init(&data.device, queue)) {
                        Ok(()) => {
                            log!("efeito criado para o swapchain {:#x} ({} imagens) em {} ms", swapchain.as_raw(), fx.images.len(), started.elapsed().as_millis());
                            log!("cadeia de {} etapa(s) criada", built.chain.len());
                            crate::status::set_techniques(
                                job_steps
                                    .iter()
                                    .enumerate()
                                    .map(|(i, step)| TechniqueStatus {
                                        name: step.bundle.manifest.techniques.get(step.technique).map(|t| t.name.clone()).unwrap_or_default(),
                                        state: match built.skipped.iter().find(|(s, _)| *s == i) {
                                            Some((_, why)) => TechniqueState::Skipped(why.clone()),
                                            None => TechniqueState::Applied,
                                        },
                                    })
                                    .collect(),
                            );
                            for (step, ignored) in built.chain.ignored_sources() {
                                log!("etapa {step}: uniform sem fonte no runtime (fica no valor padrão): {ignored}");
                            }
                            fx.set_state(EffectState::Ready);
                            if incremental {
                                // A escolha pode ter mudado de novo durante o trabalho: olha-a outra vez no próximo present.
                                fx.seen_epoch = u64::MAX;
                            }
                            Fx::Ready(built)
                        }
                        Err(e) => {
                            let why = e.to_string();
                            log!("efeito indisponível no swapchain {:#x}: {why}", swapchain.as_raw());
                            let mut dead = Fx::Ready(built);
                            SwapchainFx::destroy_fx(&mut dead, &data.device, fx.handle);
                            fx.failed_depth = built_with;
                            fx.set_state(EffectState::Failed(why.clone()));
                            Fx::Failed(why)
                        }
                    }
                }
                Err((why, shared)) => {
                    log!("efeito indisponível no swapchain {:#x}: {why}", swapchain.as_raw());
                    // A cadeia aposentada também apelida as texturas compartilhadas: sai antes delas.
                    fx.drop_retiring(&data.device);
                    if let Some(mut shared) = shared {
                        shared.destroy(&data.device);
                    }
                    fx.failed_depth = built_with;
                    fx.set_state(EffectState::Failed(why.clone()));
                    Fx::Failed(why)
                }
            };
        }
        // A cadeia nova pronta (ou que falhou) substitui a aposentada.
        if matches!(fx.fx, Fx::Ready(_) | Fx::Failed(_)) && fx.retiring.is_some() {
            fx.bury_retiring(&data.device);
        }
        if !fx.graveyard.is_empty() {
            fx.flush_graveyard(&data.device, false);
        }
        let now = Instant::now();
        let previous = fx.last_present.replace(now);
        let built = match &mut fx.fx {
            Fx::Ready(built) => built,
            // Numa criação incremental a cadeia aposentada cedeu as texturas compartilhadas à thread de criação (que as altera e liga os efeitos
            // novos a elas): desenhar com a cadeia velha agora usaria imagens que outra thread mexe. O quadro passa sem efeito até a nova ficar pronta.
            Fx::Building(job) if job.incremental || quiet_swap() => return None,
            _ => match fx.retiring.as_mut() {
                Some(built) => built,
                None => return None,
            },
        };

        // A cópia da profundidade sai na orientação que esta cadeia espera.
        data.depth.effects_expect(built.upside);

        // A execução anterior desta imagem precisa ter terminado antes de reenviar o mesmo buffer.
        let fence = built.fences[index];
        if data.device.wait_for_fences(&[fence], true, FENCE_TIMEOUT_NS).is_err() || data.device.reset_fences(&[fence]).is_err() {
            log!("efeito pulado: a execução anterior da imagem {index} não terminou (fence não sinalizou em {} ms)", FENCE_TIMEOUT_NS / 1_000_000);
            return None;
        }

        // Medição de desempenho (só quando pedida): lê o que a GPU gravou da última vez que usou esta imagem e garante o cronômetro.
        let measure = crate::stats::enabled();
        if measure {
            if built.gpu.is_none() {
                let family = data.queues.lock_recover().get(&queue.as_raw()).copied();
                let names: Vec<String> = built
                    .origin
                    .iter()
                    .map(|&i| fx.steps.get(i).and_then(|s| s.bundle.manifest.techniques.get(s.technique)).map_or_else(|| format!("step {i}"), |t| t.name.clone()))
                    .collect();
                built.gpu = family.and_then(|f| GpuTimer::new(data, f, fx.images.len(), names));
            }
            if let Some(timer) = built.gpu.as_mut() {
                timer.collect(&data.device, index);
                if data.presents.load(std::sync::atomic::Ordering::Relaxed) % 30 == 0 {
                    crate::stats::set_gpu(Some(timer.depth_us), &timer.steps);
                }
            }
        }

        // A fence garante que a GPU terminou com o buffer de uniforms desta imagem: pode reescrevê-lo.
        // Primeiro os parâmetros de cada etapa (a imagem inteira do buffer)...
        let own = crate::control::channel().map(|c| c as &dyn ipc::ParamSource);
        let global = crate::control::reader().map(|r| r as &dyn ipc::ParamSource);
        for (step, runtime) in built.params.iter_mut().enumerate() {
            match &mut runtime.source {
                StepSource::Published(state) => {
                    if (own.is_some() || global.is_some()) && let Some(bytes) = state.next(index, own, global, runtime.params_id) {
                        built.chain.write_uniforms(step, index, 0, bytes);
                    }
                }
                StepSource::Plan(plan) => {
                    if let Some(bytes) = plan.take_for(index) {
                        built.chain.write_uniforms(step, index, 0, bytes);
                    }
                }
            }
        }
        // ...depois os valores do runtime (tempo etc.), que valem mais que qualquer parâmetro.
        built.chain.set_active_control(active_control().as_deref());
        built.chain.update_sources(index, &frame_info(now, previous, data.presents.load(std::sync::atomic::Ordering::Relaxed)));

        // Os comandos deste quadro foram gravados depois do envio anterior desta imagem (ver o fim desta função). Se aquilo falhou, tenta
        // de novo; vem antes da cópia de profundidade, que marca a foto como escrita, porque sem comandos nada deste quadro é enviado.
        if let Err(e) = built.chain.ensure_recorded(&data.device, index) {
            log!("efeito pulado: a gravação dos comandos da imagem {index} falhou: erro {}", e.as_raw());
            // A fence já foi resetada: um lote vazio a sinaliza de novo.
            let _ = crate::queue_lock::with(queue.as_raw(), || data.device.queue_submit(queue, &[vk::SubmitInfo::default()], fence));
            return None;
        }

        // A profundidade que a cadeia lê é a foto: se nenhuma regra copiou neste quadro, copia agora (como o ReShade faz na hora dos
        // efeitos), com o layout de agora, no mesmo envio e antes dos efeitos.
        let mut depth_copy = None;
        let mut depth_source = 0;
        if let (Some(key), Some(snapshot)) = (built.depth_key, data.depth.snapshot_raw())
            && key.0 == snapshot
        {
            let family = data.queues.lock_recover().get(&queue.as_raw()).copied().unwrap_or(0);
            match crate::depth::copy_for_present(data, family, index) {
                crate::depth::PresentCopy::Recorded(cb, source) => (depth_copy, depth_source) = (Some(cb), source),
                crate::depth::PresentCopy::NotNeeded => {}
                crate::depth::PresentCopy::Unavailable => {
                    // Sem cópia nunca gravada a foto está sem layout: não dá para os efeitos a lerem. A fence já foi resetada: um lote
                    // vazio a sinaliza de novo.
                    if !data.depth.snapshot_written.load(std::sync::atomic::Ordering::Relaxed) {
                        let _ = crate::queue_lock::with(queue.as_raw(), || data.device.queue_submit(queue, &[vk::SubmitInfo::default()], fence));
                        return None;
                    }
                }
            }
            crate::depth::note_photo_age(data);
        }

        let waits = std::slice::from_raw_parts(info.p_wait_semaphores, info.wait_semaphore_count as usize);
        // As listas do envio são reaproveitadas entre presents (sem alocar por quadro).
        let mut scratch = std::mem::take(&mut built.scratch);
        // ALL_COMMANDS: nada do efeito pode começar antes de o jogo terminar de desenhar o frame.
        scratch.stages.clear();
        scratch.stages.resize(waits.len(), vk::PipelineStageFlags::ALL_COMMANDS);
        built.chain.command_buffers_into(index, &mut scratch.effects);
        let effects = &scratch.effects;
        let command_buffers = &mut scratch.command_buffers;
        command_buffers.clear();
        let mut timed = false;
        if measure && let Some(timer) = &built.gpu && timer.stamps.get(index).is_some_and(|c| c.len() == effects.len() + 2) {
            // Carimbos: antes da cópia de profundidade, depois dela (o intervalo dela é o primeiro) e
            // depois de cada efeito. A soma dos intervalos fecha com o total da cadeia.
            let stamps = &timer.stamps[index];
            command_buffers.push(stamps[0]);
            command_buffers.extend(depth_copy);
            command_buffers.push(stamps[1]);
            for (i, cb) in effects.iter().enumerate() {
                command_buffers.push(*cb);
                command_buffers.push(stamps[i + 2]);
            }
            timed = true;
        } else {
            command_buffers.extend(depth_copy);
            command_buffers.extend(effects.iter().copied());
        }
        // Modo "ressinalizar": o envio dos efeitos espera os semáforos do jogo e os sinaliza DE NOVO, e o present segue esperando os mesmos
        // semáforos que o jogo entregou (a lista de espera do present não é trocada). O DXVK novo (3.x) usa `VK_EXT_swapchain_maintenance1`
        // (fence de apresentação) e `present_id2`, que contam com o que o present espera de fato. Padrão: trocar pelo nosso semáforo.
        let resignal = allow_resignal && data.depth.resignal_on() && !waits.is_empty();
        scratch.signal.clear();
        if resignal {
            scratch.signal.extend_from_slice(waits);
        } else {
            scratch.signal.push(built.semaphores[index]);
        }
        let submit = vk::SubmitInfo::default()
            .wait_semaphores(waits)
            .wait_dst_stage_mask(&scratch.stages)
            .command_buffers(&scratch.command_buffers)
            .signal_semaphores(&scratch.signal);
        let submitted = crate::queue_lock::with(queue.as_raw(), || data.device.queue_submit(queue, &[submit], fence));
        let signal0 = scratch.signal.first().copied();
        built.scratch = scratch;
        match submitted {
            Ok(()) => {
                // Depois do submit os semáforos do jogo já foram consumidos/ressinalizados:
                // nada aqui pode panicar, senão o present original esperaria semáforo gasto.
                if timed && let Some(timer) = built.gpu.as_mut() && let Some(written) = timer.written.get_mut(index) {
                    *written = true;
                }
                if let Some(source) = built.depth_sources.get_mut(index) {
                    *source = depth_source;
                }
                // Com a GPU já trabalhando neste quadro, grava os comandos do próximo uso desta imagem: cada gravação é enviada uma vez só,
                // como faz o ReShade, porque reenviar as da criação da cadeia derruba a GPU no driver da NVIDIA (ver `Effect::record_next`).
                // O erro não se perde: `ensure_recorded` tenta de novo antes do próximo envio.
                if !static_commands() {
                    let _ = built.chain.record_next(&data.device, index);
                }
                if resignal {
                    data.depth.resignal_applied.store(true, std::sync::atomic::Ordering::Relaxed);
                    None
                } else {
                    signal0
                }
            }
            Err(e) => {
                log!("vkQueueSubmit do efeito falhou: erro {}", e.as_raw());
                // A fence já foi resetada; um lote vazio a sinaliza de novo para não travar o frame seguinte.
                let _ = crate::queue_lock::with(queue.as_raw(), || data.device.queue_submit(queue, &[vk::SubmitInfo::default()], fence));
                None
            }
        }
    }
}

/// Alguma etapa amostra a profundidade do jogo (semântica `DEPTH` num sampler de um passe da técnica)?
pub(super) fn steps_need_depth(steps: &[ResolvedStep]) -> bool {
    steps.iter().any(|s| {
        let m = &s.bundle.manifest;
        let Some(t) = m.techniques.get(s.technique) else { return false };
        t.passes.iter().flat_map(|p| &p.samplers).any(|b| {
            m.samplers.get(b.sampler as usize).is_some_and(|sampler| m.textures.iter().any(|tex| tex.unique_name == sampler.texture && tex.semantic.as_deref() == Some("DEPTH")))
        })
    })
}

/// Como as etapas que leem a profundidade a esperam: a definição `RESHADE_DEPTH_INPUT_IS_UPSIDE_DOWN` com que cada bundle foi compilado
/// (sem ela vale 0, o padrão do `ReShade.fxh`). `None` se nenhuma lê a profundidade ou se elas divergem.
pub(super) fn steps_expect_upside(steps: &[ResolvedStep]) -> Option<bool> {
    let mut expected = steps
        .iter()
        .filter(|s| steps_need_depth(std::slice::from_ref(s)))
        .map(|s| s.bundle.manifest.defines.get("RESHADE_DEPTH_INPUT_IS_UPSIDE_DOWN").is_some_and(|v| v.trim() != "0"));
    let first = expected.next()?;
    expected.all(|other| other == first).then_some(first)
}

/// O jogo vai destruir uma imagem de profundidade: os efeitos que a usam saem antes (têm uma view
/// dela) e as cópias de profundidade em andamento que a leem terminam antes. `Retired` = alguma
/// cadeia ficou aposentada/pendente referenciando a imagem: quem ia destruí-la vaza ela em vez de
/// destruir debaixo da view ou da cópia.
pub fn on_depth_image_destroyed(data: &DeviceData, image: u64) -> DestroyOutcome {
    // Sem o mutex do mapa (e quem chama nunca segura o `snapshot`: ver a ordem em `state.rs`):
    // cada swapchain é travado por vez, e um present de outro swapchain não espera este aviso.
    let mut outcome = DestroyOutcome::Done;
    let swapchains: Vec<_> = data.swapchains.lock_recover().values().cloned().collect();
    for fx_arc in swapchains {
        let mut fx_guard = fx_arc.lock_recover();
        let fx = &mut *fx_guard;
        outcome = outcome.and(unsafe { fx.finish_depth_copies(&data.device, image) });
        if fx.retiring.as_ref().is_some_and(|b| b.depth_key.is_some_and(|k| k.0 == image)) {
            outcome = outcome.and(unsafe { fx.drop_retiring(&data.device) });
        }
        if matches!(&fx.fx, Fx::Ready(b) if b.depth_key.is_some_and(|k| k.0 == image)) || matches!(&fx.fx, Fx::Building(j) if j.depth_image == Some(image)) {
            outcome = outcome.and(unsafe { SwapchainFx::destroy_fx(&mut fx.fx, &data.device, fx.handle) });
            fx.fx = Fx::Unbuilt;
            log!("efeito descartado: o jogo destruiu a imagem de profundidade que ele usava");
        }
        // Cadeias guardadas (LATE_FREE) também têm view da imagem.
        if fx.graveyard.iter().any(|(b, _)| b.depth_key.is_some_and(|k| k.0 == image)) {
            outcome = outcome.and(unsafe { fx.flush_graveyard(&data.device, true) });
        }
    }
    if retired_chains_touching(data.device.handle().as_raw(), None, Some(image)) > 0 {
        outcome = DestroyOutcome::Retired;
    }
    outcome
}

/// Resize: antes de o `vkCreateSwapchainKHR` com `oldSwapchain` aposentar o antigo no driver,
/// encerra o que ainda mexe nas imagens dele fora da thread do jogo — a criação de cadeia em
/// andamento e uma criação já descartada para a limpeza em segundo plano (troca de escolha no
/// meio da criação). Sem isso, a thread `lr-build` grava command buffers sobre imagens de um
/// swapchain aposentado, que é o segfault visto na RTX 3060. Só o swapchain antigo espera: o
/// mutex dele é o único segurado, e present de outro swapchain não para.
pub fn settle_old_swapchain(data: &DeviceData, old: u64) {
    let device = data.device.handle().as_raw();
    // O mutex do antigo fica segurado durante a espera toda: um present dele não começa uma
    // criação nova no meio do resize. A limpeza em segundo plano não precisa desse mutex.
    let fx_arc = data.swapchains.lock_recover().get(&old).cloned();
    let mut fx = fx_arc.as_ref().map(|fx| fx.lock_recover());
    if let Some(fx) = fx.as_mut() {
        unsafe { fx.settle_pending_build(&data.device) };
    }
    while !wait_cleanups_owner(device, old, std::time::Duration::from_secs(10)) {
        log!("resize: ainda esperando a limpeza da criação descartada do swapchain antigo {old:#x}");
    }
    drop(fx);
}

/// A imagem que o swapchain apresenta agora (para a captura de tela); `None` se o swapchain não aceita o uso extra.
pub fn frame_target(data: &DeviceData, swapchain: u64, index: usize) -> Option<crate::screenshot::Target> {
    let fx_arc = data.swapchains.lock_recover().get(&swapchain).cloned()?;
    let fx = fx_arc.lock_recover();
    if fx.unusable.is_some() {
        return None;
    }
    Some(crate::screenshot::Target { image: *fx.images.get(index)?, extent: fx.extent, format: fx.format })
}

/// O tamanho do maior swapchain do dispositivo (a "tela" a que a profundidade deve se parecer); 0x0 se não há.
pub fn largest_extent(data: &DeviceData) -> (u32, u32) {
    let swapchains: Vec<_> = data.swapchains.lock_recover().values().cloned().collect();
    swapchains.iter().map(|fx| fx.lock_recover().extent).map(|e| (e.width, e.height)).max_by_key(|(w, h)| u64::from(*w) * u64::from(*h)).unwrap_or((0, 0))
}

/// A imagem é de um swapchain deste dispositivo?
pub fn is_swapchain_image(data: &DeviceData, image: u64) -> bool {
    let swapchains: Vec<_> = data.swapchains.lock_recover().values().cloned().collect();
    swapchains.iter().any(|fx| fx.lock_recover().images.iter().any(|i| i.as_raw() == image))
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::sync::{Arc, Barrier, Mutex};
    use vk_layer::guard::MutexRecover as _;

    /// A ordem de locks nova (mapa -> swapchain -> snapshot; a troca da foto solta o `snapshot`
    /// antes de avisar os efeitos) não trava mesmo com o interleave forçado por barreira a cada
    /// volta — a ordem antiga (snapshot -> swapchains no aviso) travava neste mesmo desenho.
    #[test]
    fn present_and_snapshot_swap_do_not_deadlock() {
        let map: Arc<Mutex<HashMap<u64, Arc<Mutex<()>>>>> = Arc::new(Mutex::new(HashMap::from([(1, Arc::new(Mutex::new(())))])));
        let snapshot: Arc<Mutex<Option<u64>>> = Arc::new(Mutex::new(Some(7)));
        let barrier = Arc::new(Barrier::new(2));
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        for present in [true, false] {
            let (map, snapshot, barrier, done_tx) = (map.clone(), snapshot.clone(), barrier.clone(), done_tx.clone());
            std::thread::spawn(move || {
                for _ in 0..50 {
                    barrier.wait(); // as voltas não desencontram
                    if present {
                        // `process`: clona o Arc, trava o swapchain, depois lê o snapshot.
                        let fx = map.lock_recover().get(&1).cloned().unwrap();
                        let _fx = fx.lock_recover();
                        barrier.wait();
                        let _ = snapshot.lock_recover().as_ref().copied();
                    } else {
                        // `snapshot::ensure`: retira a foto, solta o lock, só depois avisa.
                        let old = snapshot.lock_recover().take();
                        barrier.wait();
                        if old.is_some() {
                            let fx = map.lock_recover().get(&1).cloned().unwrap();
                            let _fx = fx.lock_recover();
                        }
                        *snapshot.lock_recover() = Some(7);
                    }
                }
                let _ = done_tx.send(());
            });
        }
        for _ in 0..2 {
            done_rx.recv_timeout(std::time::Duration::from_secs(5)).expect("deadlock na ordem de locks");
        }
    }
}
