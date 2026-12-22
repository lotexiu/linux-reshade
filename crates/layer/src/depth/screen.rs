//! Observa os passes que desenham na imagem do swapchain (a "tela"), para achar onde a cena termina e a interface do
//! jogo começa: base do modo "efeito antes da UI" (ver `docs/projeto/antes-da-ui.md`). Só observa; não muda nada no jogo.

use super::observe::LoadOp;
use std::collections::{HashMap, HashSet};
use std::sync::Mutex;
use vk_layer::guard::MutexRecover as _;

/// O que aconteceu com uma imagem do swapchain.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub enum Kind {
    /// Um passe de renderização.
    #[default]
    Pass,
    Blit,
    Copy,
    Resolve,
    Clear,
    /// Uma barreira para este layout (número do `VkImageLayout`).
    Barrier(i32),
}

/// Um evento na imagem do swapchain: um passe de renderização, uma escrita por transferência ou uma barreira.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct ScreenPass {
    pub kind: Kind,
    pub load: LoadOp,
    pub draws: u32,
}

impl ScreenPass {
    pub fn event(kind: Kind) -> Self {
        Self { kind, load: LoadOp::None, draws: 0 }
    }
}

#[derive(Default)]
pub(crate) struct Screen {
    /// Views de imagens do swapchain.
    views: Mutex<HashSet<u64>>,
    /// framebuffer -> views dos anexos (só os que têm uma view do swapchain).
    framebuffers: Mutex<HashMap<u64, Vec<u64>>>,
    /// render pass -> `loadOp` de cada anexo.
    render_pass_loads: Mutex<HashMap<u64, Vec<LoadOp>>>,
    /// Os passes do quadro, na ordem dos envios à fila.
    frame: Mutex<Vec<ScreenPass>>,
    /// Cache de "esta imagem é do swapchain?".
    images: Mutex<HashMap<u64, bool>>,
}

impl Screen {
    pub fn add_view(&self, view: u64) {
        self.views.lock_recover().insert(view);
    }

    pub fn is_view(&self, view: u64) -> bool {
        self.views.lock_recover().contains(&view)
    }

    pub fn add_framebuffer(&self, framebuffer: u64, views: &[u64]) {
        if views.iter().any(|v| self.is_view(*v)) {
            self.framebuffers.lock_recover().insert(framebuffer, views.to_vec());
        }
    }

    pub fn add_render_pass(&self, render_pass: u64, loads: Vec<LoadOp>) {
        self.render_pass_loads.lock_recover().insert(render_pass, loads);
    }

    /// O passe que começa agora desenha no swapchain? (`views` vem do início do passe se o framebuffer não tem imagens.)
    pub fn begin_pass(&self, render_pass: u64, framebuffer: u64, views: Option<Vec<u64>>) -> Option<ScreenPass> {
        let views = views.or_else(|| self.framebuffers.lock_recover().get(&framebuffer).cloned())?;
        let position = views.iter().position(|v| self.is_view(*v))?;
        let load = self.render_pass_loads.lock_recover().get(&render_pass).and_then(|l| l.get(position).copied()).unwrap_or(LoadOp::None);
        Some(ScreenPass { kind: Kind::Pass, load, draws: 0 })
    }

    /// A imagem é de um swapchain? `probe` pergunta de verdade na primeira vez.
    pub fn is_image(&self, image: u64, probe: impl FnOnce() -> bool) -> bool {
        *self.images.lock_recover().entry(image).or_insert_with(probe)
    }

    /// A view foi destruída: sai do conjunto, e os framebuffers que a citavam saem junto (um
    /// framebuffer válido é destruído antes das views, mas um registro velho com o handle da
    /// view casaria com uma view nova que reusasse o handle).
    pub fn forget_view(&self, view: u64) {
        self.views.lock_recover().remove(&view);
        self.framebuffers.lock_recover().retain(|_, views| !views.contains(&view));
    }

    pub fn forget_framebuffer(&self, framebuffer: u64) {
        self.framebuffers.lock_recover().remove(&framebuffer);
    }

    pub fn forget_render_pass(&self, render_pass: u64) {
        self.render_pass_loads.lock_recover().remove(&render_pass);
    }

    /// A imagem foi destruída (ou o swapchain dela): a resposta cacheada de "é do swapchain?"
    /// não pode valer para um handle reusado por outra imagem.
    pub fn forget_image(&self, image: u64) {
        self.images.lock_recover().remove(&image);
    }

    pub fn push_frame(&self, passes: impl IntoIterator<Item = ScreenPass>) {
        self.frame.lock_recover().extend(passes);
    }

    /// Os passes do quadro que acabou (o shadow usa o caminho da cor; o resumo é o log).
    pub fn take_frame(&self) -> Vec<ScreenPass> {
        std::mem::take(&mut *self.frame.lock_recover())
    }

    /// Resumo de uma linha dos passes do quadro.
    pub fn summary(passes: &[ScreenPass]) -> String {
        passes.iter().enumerate().map(|(i, p)| match p.kind {
                Kind::Pass => format!("{}:pass {}d {:?}", i + 1, p.draws, p.load),
                Kind::Blit => format!("{}:blit", i + 1),
                Kind::Copy => format!("{}:copy", i + 1),
                Kind::Resolve => format!("{}:resolve", i + 1),
                Kind::Clear => format!("{}:clear", i + 1),
                Kind::Barrier(l) => format!("{}:barreira->{l}", i + 1),
            }).collect::<Vec<_>>().join(" ")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn destroyed_objects_do_not_leave_registrations_for_a_reused_handle() {
        let screen = Screen::default();
        screen.add_view(10);
        screen.add_framebuffer(20, &[10, 11]);
        screen.add_render_pass(30, vec![LoadOp::Clear]);
        assert!(screen.is_image(40, || true));
        assert!(screen.is_view(10));
        assert!(screen.begin_pass(30, 20, None).is_some());

        // Destruir a view derruba também o framebuffer que a citava.
        screen.forget_view(10);
        assert!(!screen.is_view(10));
        assert!(screen.begin_pass(30, 20, None).is_none(), "framebuffer velho não casa com handle reusado");

        screen.forget_render_pass(30);
        screen.forget_image(40);
        // O handle reusado pergunta de novo em vez de herdar a resposta velha.
        assert!(!screen.is_image(40, || false));

        screen.add_view(10);
        screen.add_framebuffer(20, &[10]);
        screen.forget_framebuffer(20);
        assert!(screen.begin_pass(30, 20, None).is_none());
    }
}
