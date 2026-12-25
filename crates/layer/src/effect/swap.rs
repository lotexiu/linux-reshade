//! O ciclo de vida da cadeia de um swapchain: construir quando preciso, trocar, aposentar e destruir.

use super::*;

impl SwapchainFx {
    pub fn new(handle: u64, images: Vec<vk::Image>, format: vk::Format, extent: vk::Extent2D, unusable: Option<String>) -> Self {
        let state = unusable.clone().map_or(EffectState::Idle, EffectState::Unavailable);
        let fx = Self { handle, images, format, extent, unusable, fx: Fx::Unbuilt, retiring: None, graveyard: Vec::new(), seen_epoch: u64::MAX, failed_depth: None, steps: Vec::new(), state, last_present: None };
        crate::status::update(handle, fx.status());
        fx
    }

    /// As imagens do swapchain (handles brutos), para esquecer registros delas na destruição.
    pub fn image_handles(&self) -> Vec<u64> {
        self.images.iter().map(|i| i.as_raw()).collect()
    }

    pub(super) fn status(&self) -> SwapchainStatus {
        SwapchainStatus {
            width: self.extent.width,
            height: self.extent.height,
            format: self.format.as_raw(),
            images: self.images.len() as u32,
            effect: self.state.clone(),
        }
    }

    /// Muda o estado e, se mudou, conta ao app de controle.
    pub(super) fn set_state(&mut self, state: EffectState) {
        if self.state != state {
            self.state = state;
            crate::status::update(self.handle, self.status());
        }
    }

    /// A escolha de efeito mudou (ou é a primeira vez): resolve o bundle desta resolução e descarta o
    /// que foi construído com outro. Não toca na GPU além disso; a construção é preguiçosa.
    /// Aplica a resolução já feita fora do lock (a carga do bundle lê o disco: ver `process`).
    pub(super) unsafe fn on_epoch(&mut self, data: &DeviceData, epoch: u64, resolved: Resolved) {
        let previous_epoch = self.seen_epoch;
        let previous_steps = self.steps.len();
        self.seen_epoch = epoch;
        if self.unusable.is_some() {
            return;
        }
        let (steps, state) = match resolved {
            Resolved::None => (Vec::new(), EffectState::Idle),
            Resolved::Waiting(dirs) => {
                let dirs: Vec<_> = dirs.iter().map(|d| d.display().to_string()).collect();
                log!("swapchain {}x{}: ainda não há bundle, esperando {}", self.extent.width, self.extent.height, dirs.join(", "));
                (Vec::new(), EffectState::Waiting)
            }
            Resolved::Invalid(why) => (Vec::new(), EffectState::Failed(why)),
            Resolved::Ready(steps) => (steps, EffectState::Ready),
        };
        let new_signature = signature(&steps);
        // Carimbo de diagnóstico de cada reconstrução pedida, com o motivo: é a linha que
        // separa "trocou definição/macro" de "trocou preset" de "resize" (o resize aparece no
        // vkCreateSwapchainKHR com o swapchain antigo) num log de crash de GPU.
        if signature(&self.steps) != new_signature {
            let motivo = if previous_epoch == u64::MAX {
                "primeira escolha"
            } else if steps.is_empty() {
                "efeitos desligados ou sem bundle para a resolução"
            } else if kinds(&self.steps) == kinds(&steps) {
                "definições/macros (mesmos efeitos, outras variantes)"
            } else {
                "troca de preset/efeitos"
            };
            log!("cadeia: reconstrução pedida (motivo={motivo}, epoch={epoch}, swapchain={:#x} {}x{}, etapas {previous_steps} -> {})", self.handle, self.extent.width, self.extent.height, steps.len());
        }
        if let Fx::Ready(built) = &self.fx {
            if built.signature != new_signature {
                log!("efeito do swapchain {:#x} descartado: o bundle mudou (a cadeia é outra)", self.handle);
                crate::status::set_techniques(Vec::new());
                if !steps.is_empty() && (hard_swap() || kinds(&self.steps) == kinds(&steps)) {
                    // Mesmos efeitos e técnicas, outras variantes: foi uma mudança de definições (macros). Como no ReShade, os efeitos saem de
                    // vez e voltam quando a cadeia nova ficar pronta (um piscar), sem a velha e a nova coexistindo.
                    log!("definições mudaram (mesmos efeitos, outras variantes): troca completa, sem a cadeia velha");
                    unsafe { self.drop_everything(&data.device) };
                } else {
                    // A cadeia velha segue desenhando até a nova ficar pronta (ligar/desligar efeito não deve piscar).
                    self.retire(&data.device);
                }
            } else if let Some(built) = match &mut self.fx { Fx::Ready(b) => Some(b), _ => None } {
                // A mesma cadeia: só os uniforms do plano podem ter mudado.
                log!("plano: mesma cadeia, só os valores dos uniforms foram atualizados");
                for (runtime, &from) in built.params.iter_mut().zip(&built.origin) {
                    if let (StepSource::Plan(bytes), Some(StepParams::Plan(new))) = (&mut runtime.source, steps.get(from).map(|s| &s.params)) {
                        *bytes = new.clone();
                    }
                }
            }
        }
        if let Fx::Building(job) = &self.fx
            && job.signature != new_signature
        {
            if job.incremental {
                // Termina e instala (as texturas compartilhadas estão na thread); depois da instalação a escolha é olhada de novo e a
                // diferença vira o próximo trabalho.
            } else {
                log!("criação da cadeia descartada: a escolha mudou");
                // Sem esperar a thread terminar (a primeira compilação leva segundos e parava o jogo): ela se desfaz sozinha.
                discard_job_in_background(&mut self.fx, &data.device, self.handle);
            }
        }
        // Uma falha anterior era da cadeia antiga: com outra vale tentar de novo.
        if matches!(self.fx, Fx::Failed(_)) && signature(&self.steps) != new_signature {
            self.fx = Fx::Unbuilt;
        }
        if steps.is_empty() {
            // Nenhum efeito para esta resolução: nada mais a desenhar.
            unsafe { self.drop_retiring(&data.device) };
        }
        self.steps = steps;
        let state = match &self.fx {
            Fx::Failed(why) => EffectState::Failed(why.clone()),
            _ => state,
        };
        self.set_state(state);
    }

    /// `LINUX_RESHADE_SAFE_SWAP=1`: espera a GPU ficar ociosa antes de destruir uma cadeia de efeitos.
    pub(super) fn safe_swap() -> bool {
        static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        *ON.get_or_init(|| std::env::var_os("LINUX_RESHADE_SAFE_SWAP").is_some_and(|v| v != "0"))
    }

    /// Resize: o jogo vai recriar este swapchain (`oldSwapchain`) e o driver aposenta o antigo
    /// na criação do novo. Uma criação de cadeia ainda em andamento grava command buffers sobre
    /// as imagens do antigo — aposentar no meio dela é o segfault visto na RTX 3060 (thread
    /// `lr-build` gravando `cmd_copy_image` no driver). Espera ela terminar e descarta o
    /// resultado antes de a recriação ir ao driver; a cadeia pronta, se houver, fica (a gravação
    /// dela já terminou e o destroy do antigo espera as fences, como sempre). Se a criação
    /// passar do prazo do `destroy_fx`, ela vai para a limpeza em segundo plano e quem chama
    /// espera essa limpeza (ver `settle_old_swapchain`): sem prazo total, porque vazar não é
    /// opção aqui — o jogo precisa do swapchain novo, e um resize já é um ponto de parada dele.
    pub(super) unsafe fn settle_pending_build(&mut self, device: &ash::Device) {
        if !matches!(self.fx, Fx::Building(_)) {
            return;
        }
        log!("resize: esperando a criação da cadeia do swapchain antigo {:#x} terminar antes de aposentar ele", self.handle);
        let started = Instant::now();
        unsafe {
            // A aposentada apelida as texturas compartilhadas que uma criação incremental
            // levou para a thread: sai antes de o resultado parcial ser descartado, como no
            // destroy. O swapchain antigo morre de qualquer forma; se a recriação falhar, a
            // próxima apresentação cria a cadeia de novo (`Unbuilt` com os passos guardados).
            self.drop_retiring(device);
            Self::destroy_fx(&mut self.fx, device, self.handle);
        }
        log!("resize: criação da cadeia do swapchain antigo {:#x} encerrada em {} ms", self.handle, started.elapsed().as_millis());
    }

    /// Espera as cópias de profundidade que leem `image`, uma imagem que o jogo vai destruir. Quem não espera destrói (e libera a memória
    /// de) uma imagem que a GPU ainda vai ler: o jogo só acompanha os envios dele, e o nosso vem depois.
    pub(super) unsafe fn finish_depth_copies(&self, device: &ash::Device, image: u64) -> DestroyOutcome {
        let ready = match &self.fx {
            Fx::Ready(built) => Some(built),
            _ => None,
        };
        let fences: Vec<vk::Fence> = ready.into_iter().chain(&self.retiring).chain(self.graveyard.iter().map(|(built, _)| built)).flat_map(|built| built.fences_reading(image)).collect();
        if fences.is_empty() {
            return DestroyOutcome::Done;
        }
        let started = Instant::now();
        let wait = unsafe { device.wait_for_fences(&fences, true, DESTROY_FENCE_TIMEOUT_NS) };
        log!("imagem de profundidade {image:#x} destruída pelo jogo: {} cópia(s) dela na fila da GPU, espera de {} ms", fences.len(), started.elapsed().as_millis());
        if may_destroy(wait) { DestroyOutcome::Done } else { DestroyOutcome::Retired }
    }

    /// Libera os recursos de GPU.
    ///
    /// # Safety
    /// A GPU não pode estar executando trabalho deste swapchain (o chamador espera o dispositivo ficar ocioso).
    pub unsafe fn destroy(&mut self, device: &ash::Device) -> DestroyOutcome {
        let outcome = unsafe { self.drop_retiring(device).and(self.flush_graveyard(device, true)).and(Self::destroy_fx(&mut self.fx, device, self.handle)) };
        self.fx = Fx::Failed("destroyed".into());
        crate::status::remove(self.handle);
        outcome
    }

    /// A cadeia em uso sai de cena, mas continua desenhando até a próxima ficar pronta.
    pub(super) fn retire(&mut self, device: &ash::Device) {
        if let Fx::Ready(_) = &self.fx {
            let old = std::mem::replace(&mut self.fx, Fx::Unbuilt);
            // Uma cadeia já aposentada que ainda não foi trocada sai de vez (só uma espera).
            unsafe { self.bury_retiring(device) };
            if let Fx::Ready(built) = old {
                self.retiring = Some(built);
            }
        }
    }

    /// Como `drop_retiring`, mas com `LINUX_RESHADE_LATE_FREE=1` a cadeia só é destruída uns 300 presents depois.
    pub(super) unsafe fn bury_retiring(&mut self, device: &ash::Device) -> DestroyOutcome {
        if late_free() && let Some(built) = self.retiring.take() {
            log!("cadeia aposentada guardada: será destruída em {LATE_FREE_PRESENTS} presents");
            self.graveyard.push((built, LATE_FREE_PRESENTS));
            DestroyOutcome::Done
        } else {
            unsafe { self.drop_retiring(device) }
        }
    }

    /// Conta um present para as cadeias guardadas e destrói as que chegaram ao fim (todas, com `all`).
    pub(super) unsafe fn flush_graveyard(&mut self, device: &ash::Device, all: bool) -> DestroyOutcome {
        let mut outcome = DestroyOutcome::Done;
        let mut i = 0;
        while i < self.graveyard.len() {
            self.graveyard[i].1 = self.graveyard[i].1.saturating_sub(1);
            if all || self.graveyard[i].1 == 0 {
                let (built, _) = self.graveyard.remove(i);
                let mut old = Fx::Ready(built);
                outcome = outcome.and(unsafe { Self::destroy_fx(&mut old, device, self.handle) });
                log!("cadeia guardada destruída");
            } else {
                i += 1;
            }
        }
        outcome
    }

    /// Destrói já a cadeia em uso, a aposentada e as guardadas (espera as fences de cada uma); o swapchain fica sem efeito até criar outra.
    pub(super) unsafe fn drop_everything(&mut self, device: &ash::Device) -> DestroyOutcome {
        let outcome = unsafe {
            if Self::safe_swap()
                && let Err(e) = device.device_wait_idle()
            {
                log!("SAFE_SWAP: device_wait_idle falhou (erro {}); as fences de cada cadeia decidem", e.as_raw());
            }
            let mut outcome = self.drop_retiring(device).and(self.flush_graveyard(device, true));
            if matches!(self.fx, Fx::Ready(_)) {
                outcome = outcome.and(Self::destroy_fx(&mut self.fx, device, self.handle));
            }
            outcome
        };
        self.fx = Fx::Unbuilt;
        outcome
    }

    pub(super) unsafe fn drop_retiring(&mut self, device: &ash::Device) -> DestroyOutcome {
        if let Some(built) = self.retiring.take() {
            // Diagnóstico dos Xid 69 (erro de classe da GPU) que aparecem depois de trocar a cadeia de efeitos: com
            // `LINUX_RESHADE_SAFE_SWAP=1` a GPU fica ociosa antes de a cadeia antiga ser destruída. Se os erros somem, a causa é um
            // recurso destruído enquanto a GPU ainda o usava.
            if Self::safe_swap()
                && let Err(e) = unsafe { device.device_wait_idle() }
            {
                log!("SAFE_SWAP: device_wait_idle falhou (erro {}); as fences da cadeia decidem", e.as_raw());
            }
            log!("cadeia aposentada: destruindo os recursos dela (espera as fences)");
            let mut old = Fx::Ready(built);
            let outcome = unsafe { Self::destroy_fx(&mut old, device, self.handle) };
            log!("cadeia aposentada destruída");
            outcome
        } else {
            DestroyOutcome::Done
        }
    }

    /// Destrói a cadeia de `fx` (pronta ou em criação). `owner` é o handle do swapchain dono dela
    /// (0 se nenhum), para a aposentadoria saber a quem ela pertencia.
    pub(super) unsafe fn destroy_fx(fx: &mut Fx, device: &ash::Device, owner: u64) -> DestroyOutcome {
        let built = match std::mem::replace(fx, Fx::Unbuilt) {
            Fx::Ready(built) => Some(built),
            // Uma criação em andamento: espera a thread terminar (com prazo) e descarta o
            // resultado (nada o usou). Sem prazo, um destroy segurava o jogo pelo tempo de
            // compilação do driver; estourado o prazo, a limpeza em segundo plano assume e quem
            // destrói o objeto de baixo espera por ela — ou vaza o objeto (ver `wait_cleanups`).
            Fx::Building(mut job) => {
                match job.result.take().map(|result| (result.recv_timeout(JOIN_TIMEOUT), result)) {
                    Some((Ok(out), _)) => {
                        if let Some(thread) = job.thread.take() {
                            let _ = thread.join();
                        }
                        // A cadeia inteira volta para ser destruída como uma pronta; parcial e
                        // falha saem aqui (efeitos novos antes das texturas que apelidam).
                        match out {
                            SendOut(Ok(Output::Full(built))) => Some(built),
                            other => {
                                // Parcial/falha nunca foram à GPU: saem já. O resultado só
                                // importa para a cadeia inteira, destruída abaixo.
                                unsafe { destroy_output(other, device, owner) };
                                None
                            }
                        }
                    }
                    Some((Err(std::sync::mpsc::RecvTimeoutError::Timeout), result)) => {
                        log!("criação da cadeia não terminou em {JOIN_TIMEOUT:?}: limpeza em segundo plano assume");
                        discard_parts(job.thread.take(), Some(result), device, owner);
                        return DestroyOutcome::Retired;
                    }
                    _ => {
                        if let Some(thread) = job.thread.take() {
                            let _ = thread.join();
                        }
                        None
                    }
                }
            }
            _ => None,
        };
        let Some(built) = built else { return DestroyOutcome::Done };
        // Só o trabalho da própria cadeia precisa terminar (suas fences). `vkDeviceWaitIdle` exige que nenhuma outra thread
        // use NENHUMA fila durante a espera, e o jogo submete de outras threads: era a suspeita dos erros de GPU (Xid 69)
        // ao trocar de efeitos. Se as fences não sinalizarem, a GPU ainda pode estar executando a
        // cadeia: ela é aposentada (destruída quando sinalizarem), nunca destruída no timeout.
        let wait_started = Instant::now();
        let wait = if built.fences.is_empty() { Ok(()) } else { unsafe { device.wait_for_fences(&built.fences, true, DESTROY_FENCE_TIMEOUT_NS) } };
        if !built.fences.is_empty() {
            log!("destruição da cadeia do swapchain {owner:#x}: espera das fences {} ms ({})", wait_started.elapsed().as_millis(), match wait { Ok(()) => "sinalizaram".to_string(), Err(e) => format!("erro {}", e.as_raw()) });
        }
        if may_destroy(wait) {
            unsafe { Self::destroy_built_now(built, device) };
            DestroyOutcome::Done
        } else {
            retire_built(device, owner, built, "fence não sinalizou no destroy");
            DestroyOutcome::Retired
        }
    }

    /// Destrói os recursos da cadeia já, sem esperar: quem chama garantiu que a GPU terminou
    /// com ela (fences sinalizadas ou dispositivo ocioso).
    ///
    /// # Safety
    /// A GPU não pode estar executando trabalho desta cadeia.
    pub(super) unsafe fn destroy_built_now(mut built: Built, device: &ash::Device) {
        unsafe {
            if let Some(timer) = built.gpu.as_mut() {
                timer.destroy(device);
            }
            built.chain.destroy(device);
            // Um present já enfileirado ainda pode esperar o semáforo do efeito: ele sai alguns presents depois.
            retire_semaphores(device, built.semaphores.drain(..));
            for f in built.fences.drain(..) {
                device.destroy_fence(f, None);
            }
        }
    }

}

#[cfg(test)]
mod tests {
    use super::*;

    /// Resize com a criação ainda em andamento: `settle_pending_build` só volta depois que a
    /// thread de criação terminou e o resultado foi descartado — aposentar o swapchain antigo
    /// antes disso é a janela do segfault. Sem dispositivo Vulkan, o teste se pula.
    #[test]
    fn settling_a_pending_build_waits_for_the_build_thread() {
        let Ok(entry) = (unsafe { ash::Entry::load() }) else {
            eprintln!("sem loader Vulkan: teste pulado");
            return;
        };
        let Ok(instance) = (unsafe { entry.create_instance(&vk::InstanceCreateInfo::default(), None) }) else {
            eprintln!("sem instância Vulkan: teste pulado");
            return;
        };
        let physical = unsafe { instance.enumerate_physical_devices() }.ok().and_then(|devices| devices.into_iter().next());
        let Some(physical) = physical else {
            eprintln!("sem dispositivo Vulkan: teste pulado");
            unsafe { instance.destroy_instance(None) };
            return;
        };
        unsafe {
            let priorities = [1.0];
            let queues = [vk::DeviceQueueCreateInfo::default().queue_family_index(0).queue_priorities(&priorities)];
            let device = instance.create_device(physical, &vk::DeviceCreateInfo::default().queue_create_infos(&queues), None).expect("dispositivo");
            let mut fx = SwapchainFx::new(0x5E77_1E00, Vec::new(), vk::Format::B8G8R8A8_UNORM, vk::Extent2D { width: 8, height: 4 }, None);
            // Sem criação pendente, não espera nada.
            let started = Instant::now();
            fx.settle_pending_build(&device);
            assert!(started.elapsed() < std::time::Duration::from_millis(100), "sem criação pendente o resize não espera");
            // Criação pendente que demora: o settle espera ela e descarta o resultado.
            let (result_tx, result_rx) = std::sync::mpsc::channel();
            let thread = std::thread::spawn(move || {
                std::thread::sleep(std::time::Duration::from_millis(300));
                let _ = result_tx.send(SendOut(Err(Failure { why: "teste".into(), shared: None })));
            });
            fx.fx = Fx::Building(Job {
                thread: Some(thread),
                result: Some(result_rx),
                steps: Vec::new(),
                incremental: false,
                signature: Vec::new(),
                depth_image: None,
                depth_key: None,
                started: Instant::now(),
            });
            let started = Instant::now();
            fx.settle_pending_build(&device);
            assert!(started.elapsed() >= std::time::Duration::from_millis(250), "o settle voltou antes de a criação terminar: {:?}", started.elapsed());
            assert!(matches!(fx.fx, Fx::Unbuilt), "o resultado descartado deixa o swapchain sem cadeia, pronto para recriar");
            device.destroy_device(None);
            instance.destroy_instance(None);
        }
    }
}
