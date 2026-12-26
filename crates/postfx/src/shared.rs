//! Texturas compartilhadas entre os efeitos de uma cadeia, como no ReShade: duas declarações de uma textura com o mesmo
//! nome e as mesmas propriedades (tipo, tamanho, formato, níveis) são a mesma imagem. É assim que o `LAUNCHPAD` do Marty
//! entrega normais, movimento e profundidade linear aos outros efeitos dele (`MXAO`, `RTGI`...).

use crate::chain::Step;
use crate::image::GpuImage;
use ash::vk;
use fx_bundle::manifest::{Texture, TextureFormat, TextureType};
use std::collections::HashMap;

/// As propriedades que precisam coincidir para duas declarações serem a mesma textura.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct Desc {
    kind: TextureType,
    width: u32,
    height: u32,
    depth: u32,
    levels: u32,
    format: TextureFormat,
}

impl Desc {
    pub fn of(t: &Texture) -> Self {
        Self { kind: t.kind, width: t.width, height: t.height, depth: t.depth, levels: t.levels, format: t.format }
    }
}

/// Os usos que alguma etapa da cadeia faz da textura: a imagem compartilhada precisa servir a todos.
#[derive(Clone, Copy, Default, Debug)]
pub(crate) struct Uses {
    pub render_target: bool,
    pub stored: bool,
    /// Alguma etapa amostra a textura podendo ler níveis de mipmap acima do 0 (`max_lod > 0`):
    /// sem consumidor assim, gerar a cadeia de mips é trabalho à toa.
    pub sampled_mips: bool,
}

#[derive(Default)]
pub struct Shared {
    entries: HashMap<String, (Desc, GpuImage)>,
    /// Os usos que a união de todas as cadeias vistas até aqui faz de cada textura.
    uses: HashMap<String, Uses>,
    /// Com que usos cada imagem foi criada (não dá para acrescentar uso a uma imagem pronta).
    created: HashMap<String, Uses>,
    /// Imagens substituídas por outra declaração do mesmo nome com propriedades diferentes:
    /// efeitos já construídos ainda apelidam a antiga, então ela só é destruída no `destroy`
    /// (antes, sobrescrever a entrada vazava a imagem e a memória dela para sempre).
    retired: Vec<GpuImage>,
    /// Com alvo sRGB, a imagem UNORM em que todas as etapas trabalham (ver [`crate::effect::Place`]), com o formato e o tamanho dela.
    work: Option<(vk::Format, vk::Extent2D, GpuImage)>,
}

/// O que se faz com a imagem de trabalho: os passes desenham nela, e os bytes do quadro entram e saem por cópia.
pub(crate) const WORK_USAGE: vk::ImageUsageFlags =
    vk::ImageUsageFlags::from_raw(vk::ImageUsageFlags::COLOR_ATTACHMENT.as_raw() | vk::ImageUsageFlags::TRANSFER_SRC.as_raw() | vk::ImageUsageFlags::TRANSFER_DST.as_raw());

/// Os usos que as etapas fazem de cada textura.
fn uses_of(steps: &[Step<'_>]) -> HashMap<String, Uses> {
    let mut uses: HashMap<String, Uses> = HashMap::new();
    for step in steps {
        let m = &step.bundle.manifest;
        let Some(tech) = m.techniques.get(step.technique) else { continue };
        for pass in &tech.passes {
            for name in pass.render_targets.iter().flatten() {
                uses.entry(name.clone()).or_default().render_target = true;
            }
            for b in &pass.storages {
                if let Some(st) = m.storages.get(b.storage as usize) {
                    uses.entry(st.texture.clone()).or_default().stored = true;
                }
            }
            for b in &pass.samplers {
                if let Some(sampler) = m.samplers.get(b.sampler as usize)
                    && sampler.max_lod > 0.0
                {
                    uses.entry(sampler.texture.clone()).or_default().sampled_mips = true;
                }
            }
        }
    }
    uses
}

impl Shared {
    /// Olha todas as etapas e anota, por nome de textura, se alguma a usa como alvo de renderização ou de armazenamento
    /// (a imagem criada pela primeira etapa já precisa ter esses usos para a etapa seguinte poder escrevê-la).
    pub fn scan(steps: &[Step<'_>]) -> Self {
        Self { uses: uses_of(steps), ..Self::default() }
    }

    /// Acrescenta os usos de novas etapas à união (nunca diminui). `false` se alguma imagem já criada não tem os usos (ou os mipmaps gerados) que as
    /// etapas pedem: nesse caso a cadeia precisa ser refeita do zero (a união já fica anotada para a refeita servir).
    pub fn merge_scan(&mut self, steps: &[Step<'_>]) -> bool {
        let mut ok = true;
        for (name, u) in uses_of(steps) {
            let entry = self.uses.entry(name.clone()).or_default();
            entry.render_target |= u.render_target;
            entry.stored |= u.stored;
            entry.sampled_mips |= u.sampled_mips;
            if let Some(created) = self.created.get(&name)
                && ((u.render_target && !created.render_target) || (u.stored && !created.stored) || (u.sampled_mips && !created.sampled_mips))
            {
                ok = false;
            }
        }
        ok
    }

    /// A união dos usos vista até aqui (para a próxima cadeia a criar já nascer com eles).
    pub fn known_uses(&self) -> HashMap<String, (bool, bool, bool)> {
        self.uses.iter().map(|(k, u)| (k.clone(), (u.render_target, u.stored, u.sampled_mips))).collect()
    }

    /// Começa com usos já conhecidos (de uma cadeia anterior).
    pub fn with_known_uses(mut self, known: &HashMap<String, (bool, bool, bool)>) -> Self {
        for (name, (render_target, stored, sampled_mips)) in known {
            let entry = self.uses.entry(name.clone()).or_default();
            entry.render_target |= *render_target;
            entry.stored |= *stored;
            entry.sampled_mips |= *sampled_mips;
        }
        self
    }

    pub(crate) fn uses(&self, name: &str) -> Uses {
        self.uses.get(name).copied().unwrap_or_default()
    }

    /// A imagem já criada por outra etapa com este nome e estas propriedades, se houver.
    pub(crate) fn find(&self, name: &str, desc: &Desc) -> Option<GpuImage> {
        self.entries.get(name).filter(|(d, _)| d == desc).map(|(_, image)| image.alias())
    }

    /// Guarda a imagem recém-criada (a cadeia passa a ser a dona) e devolve o apelido que o efeito usa.
    pub(crate) fn insert(&mut self, name: &str, desc: Desc, image: GpuImage) -> GpuImage {
        let alias = image.alias();
        self.created.insert(name.to_string(), self.uses(name));
        if let Some((_, old)) = self.entries.insert(name.to_string(), (desc, image)) {
            self.retired.push(old);
        }
        alias
    }

    /// A imagem de trabalho da cadeia: a primeira etapa que precisa dela a cria e as outras recebem um apelido da mesma.
    ///
    /// # Safety
    /// `device` válido e `memory` do mesmo dispositivo físico; quem recebe o apelido não vive mais que esta estrutura.
    pub(crate) unsafe fn work(&mut self, device: &ash::Device, memory: &vk::PhysicalDeviceMemoryProperties, format: vk::Format, extent: vk::Extent2D) -> Result<GpuImage, vk::Result> {
        if let Some((f, e, image)) = &self.work
            && (*f, *e) == (format, extent)
        {
            return Ok(image.alias());
        }
        let image = unsafe { GpuImage::new(device, memory, format, extent, WORK_USAGE)? };
        let alias = image.alias();
        if let Some((_, _, old)) = self.work.replace((format, extent, image)) {
            self.retired.push(old);
        }
        Ok(alias)
    }

    /// Imagens de tela cheia que são da cadeia, e não de uma etapa (hoje, a de trabalho).
    pub(crate) fn frame_images(&self) -> u32 {
        u32::from(self.work.is_some())
    }

    /// A imagem guardada sob este nome (diagnóstico).
    pub(crate) fn image(&self, name: &str) -> Option<vk::Image> {
        self.entries.get(name).map(|(_, image)| image.image)
    }

    /// # Safety
    /// A GPU não pode estar usando as imagens, e os efeitos que as apelidam já foram destruídos.
    pub unsafe fn destroy(&mut self, device: &ash::Device) {
        for (_, (_, mut image)) in self.entries.drain() {
            unsafe { image.destroy(device) };
        }
        for mut image in self.retired.drain(..) {
            unsafe { image.destroy(device) };
        }
        if let Some((_, _, mut image)) = self.work.take() {
            unsafe { image.destroy(device) };
        }
    }
}
