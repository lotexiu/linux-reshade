//! Executa uma técnica de um bundle (passes de pós-processamento) sobre as imagens de um alvo.
//!
//! Visão geral de um frame, por imagem do alvo (command buffers por imagem, gravados a cada quadro por quem apresenta):
//! barreira global -> (se algum passe amostra `COLOR`) copia o frame para uma imagem amostrável ->
//! passes em ordem, cada um num render pass próprio -> frame de volta ao layout de repouso.
//!
//! Limites da v1, recusados com `Error::Unsupported` em vez de falhar em silêncio: alvo sRGB,
//! mipmaps, sRGB por sampler/passe, texturas vindas de arquivo, profundidade, vários anexos mistos
//! entre frame e texturas, e compute.

mod build;
mod convert;
mod pipeline;
pub use pipeline::cache as pipeline_cache;
mod record;
mod resources;
mod sources;

pub use convert::is_srgb;
pub use record::FrameCounts;
pub use sources::{FrameInfo, utc_date};

use crate::backbuffer::BackbufferCopies;
use crate::error::{Error, unsupported};
use crate::image::{ALL_LEVELS, COLOR_RANGE, Dims, GpuImage};
use crate::shared::{Desc, Shared};
use ash::vk;
use fx_bundle::Bundle;
use fx_bundle::manifest::{Texture, TextureFormat};
use pipeline::Output;
use resources::UniformBuffer;
use sources::Sources;
use std::collections::HashMap;

/// Uma imagem de profundidade do jogo que os efeitos podem amostrar (a original, sem cópia).
#[derive(Clone, Copy)]
pub struct DepthInput {
    pub image: vk::Image,
    /// Formato de profundidade (com ou sem estêncil). A imagem precisa ter o uso `SAMPLED`.
    pub format: vk::Format,
    /// O layout em que a imagem está quando os efeitos começam e para o qual volta quando terminam
    /// (não pode ser `UNDEFINED`: o conteúdo seria descartado).
    pub layout: vk::ImageLayout,
    /// Tamanho da imagem de profundidade (pode ser menor que a tela: o jogo renderiza a uma resolução interna, como com FSR).
    pub extent: vk::Extent2D,
    /// O formato aceita filtro linear ao ser amostrado.
    pub linear_filter: bool,
}

/// Formatos de profundidade que também têm estêncil (a barreira precisa nomear os dois aspectos).
pub fn depth_has_stencil(format: vk::Format) -> bool {
    matches!(format, vk::Format::D16_UNORM_S8_UINT | vk::Format::D24_UNORM_S8_UINT | vk::Format::D32_SFLOAT_S8_UINT)
}

/// Onde a etapa está na cadeia. Só importa com alvo sRGB: os passes trabalham numa imagem UNORM, que é uma só para a cadeia inteira; a
/// primeira etapa traz os bytes do quadro para ela e a última os devolve. (Com cada etapa trazendo e devolvendo, uma cadeia de N etapas
/// fazia 2N cópias de tela cheia a mais que a mesma cadeia num alvo UNORM; assim faz 2.)
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Place {
    pub first: bool,
    pub last: bool,
}

impl Place {
    /// Um efeito fora de cadeia: traz e devolve o quadro.
    pub const ALONE: Self = Self { first: true, last: true };

    /// A posição `n` de uma cadeia de `len` etapas.
    pub fn of(n: usize, len: usize) -> Self {
        Self { first: n == 0, last: n + 1 == len }
    }
}

impl Default for Place {
    fn default() -> Self {
        Self::ALONE
    }
}

/// O que o efeito processa.
pub struct Target<'a> {
    /// Imagens do alvo; precisam ter `COLOR_ATTACHMENT | TRANSFER_SRC | TRANSFER_DST` no uso.
    pub images: &'a [vk::Image],
    pub format: vk::Format,
    pub extent: vk::Extent2D,
    /// Layout em que cada imagem chega e para o qual volta (`PRESENT_SRC_KHR` num swapchain).
    pub rest_layout: vk::ImageLayout,
    /// Família da fila em que os command buffers serão submetidos.
    pub queue_family: u32,
    /// Chamado em cada command buffer logo após a alocação. Uma layer Vulkan usa isto para
    /// `vkSetDeviceLoaderData`; sem isso, as layers abaixo não reconhecem o objeto. `None` fora de layers.
    pub init_command_buffer: Option<&'a dyn Fn(vk::CommandBuffer) -> Result<(), vk::Result>>,
    /// A profundidade do jogo, se há uma que os efeitos possam usar. Sem ela, um efeito que amostra `DEPTH` é recusado.
    pub depth: Option<DepthInput>,
}

/// A inicialização das texturas já gravada (e os buffers de origem dos pixels), à espera de ir para a fila.
pub(crate) struct PendingInit {
    cb: vk::CommandBuffer,
    staging: Vec<resources::UniformBuffer>,
}

impl PendingInit {
    unsafe fn submit(self, device: &ash::Device, pool: vk::CommandPool, queue: vk::Queue) -> Result<(), Error> {
        let mut me = self;
        let result = unsafe {
            let cbs = [me.cb];
            let sent = device.queue_submit(queue, &[vk::SubmitInfo::default().command_buffers(&cbs)], vk::Fence::null()).and_then(|()| device.queue_wait_idle(queue));
            device.free_command_buffers(pool, &cbs);
            sent
        };
        for mut buffer in me.staging.drain(..) {
            unsafe { buffer.destroy(device) };
        }
        result.map_err(Error::from)
    }
}

/// Recursos de um passe.
#[derive(Default)]
pub(crate) struct PassRes {
    pub output: Output,
    pub render_pass: vk::RenderPass,
    pub pipeline: vk::Pipeline,
    pub pipeline_layout: vk::PipelineLayout,
    pub set1_layout: vk::DescriptorSetLayout,
    pub set1: vk::DescriptorSet,
    /// Um por imagem do alvo (`Output::Frame`) ou um só (`Output::Textures`).
    pub framebuffers: Vec<vk::Framebuffer>,
    pub extent: vk::Extent2D,
    pub viewport: [u32; 2],
    pub attachment_count: usize,
    pub num_vertices: u32,
    /// Amostra `COLOR` sem sRGB (precisa da cópia UNORM) / com `SRGBTexture` (precisa da cópia sRGB).
    pub samples_color_unorm: bool,
    pub samples_color_srgb: bool,
    /// O passe amostra a profundidade do jogo.
    pub samples_depth: bool,
    /// Escreve no frame com `SRGBWriteEnable`: desenha numa imagem sRGB e copia os bytes para o frame.
    pub srgb_shadow: bool,
    /// O passe precisa do conteúdo atual do frame (blend, viewport menor): o espelho começa como cópia dele.
    pub preserves_frame: bool,
    /// Texturas com mipmaps que este passe escreve: os níveis seguintes são gerados depois dele.
    pub mips: Vec<MipChain>,
    /// Passe de compute (sem render pass nem framebuffer).
    pub compute: Option<ComputeRes>,
}

/// O que um passe de compute precisa além do pipeline.
#[derive(Default)]
pub(crate) struct ComputeRes {
    pub set2_layout: vk::DescriptorSetLayout,
    pub set2: vk::DescriptorSet,
    /// Grupos de threads a despachar.
    pub dispatch: [u32; 3],
    /// As imagens (todos os níveis) que o passe escreve: vão a `GENERAL` durante o despacho.
    pub images: Vec<vk::Image>,
}

/// O que gerar os níveis de mipmap de uma textura precisa saber.
#[derive(Clone, Copy)]
pub(crate) struct MipChain {
    pub image: vk::Image,
    pub extent: vk::Extent2D,
    pub levels: u32,
    /// Formatos de 32 bits float não filtram linearmente em toda GPU: o blit usa o vizinho mais próximo.
    pub linear: bool,
}

/// O que um intervalo do perfil mediu.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum TimeKind {
    /// O desenho (ou o despacho) do passe.
    Draw,
    /// Cópias do quadro e barreiras entre um passe e outro.
    Copies,
    /// Geração dos mipmaps, e a cópia de volta do espelho sRGB quando o passe tem um.
    After,
}

/// Os carimbos de tempo por passe (diagnóstico).
struct PassProfile {
    pool: vk::QueryPool,
    labels: Vec<String>,
}

/// As imagens do alvo e como elas repousam (a parte de [`Target`] que a gravação usa).
#[derive(Default)]
struct KeptTarget {
    images: Vec<vk::Image>,
    extent: vk::Extent2D,
    rest_layout: vk::ImageLayout,
}

#[derive(Default)]
pub struct Effect {
    /// Referência ao cache de pipelines do dispositivo: cai no `destroy` (ou no `Drop` do
    /// efeito) e, sendo a última, grava e destrói o `VkPipelineCache`. Sem isto, quem usa o
    /// postfx fora da layer vazava o cache até o `vkDestroyDevice`.
    pipeline_cache: Option<pipeline_cache::Guard>,
    profile: Option<PassProfile>,
    /// Trabalho gravado por quadro (ver [`FrameCounts`]); igual para todas as imagens do alvo.
    counts: FrameCounts,
    /// Que bundle e técnica este efeito executa (a cadeia reaproveita o efeito que já tem a mesma chave).
    key: (u64, usize),
    copy: BackbufferCopies,
    /// Cópia do frame em formato sRGB, para samplers com `SRGBTexture` (a leitura decodifica sozinha).
    copy_srgb: GpuImage,
    /// Espelho sRGB do frame, onde desenham os passes com `SRGBWriteEnable` (a escrita codifica sozinha).
    frame_srgb: GpuImage,
    /// Paralelo a `manifest.textures`; só as texturas intermediárias (render targets, de armazenamento ou só lidas) têm imagem.
    /// As compartilhadas são apelidos: quem as libera é a cadeia.
    textures: Vec<GpuImage>,
    /// A inicialização das texturas, se a criação não usou fila (ver [`Effect::finish_init`]).
    pending_init: Option<PendingInit>,
    /// Paralelo a `textures`: esta etapa criou a imagem (e a inicializa); falso se veio de outra etapa.
    init_here: Vec<bool>,
    /// Paralelo a `textures`: algum consumidor (esta técnica ou outra etapa da cadeia) pode amostrar
    /// níveis de mipmap acima do 0 desta textura. Sem isso, a cadeia de mips não é gerada.
    mip_wanted: Vec<bool>,
    samplers: Vec<vk::Sampler>,
    /// Views (um nível cada) das imagens de armazenamento dos passes de compute.
    storage_views: Vec<vk::ImageView>,
    /// Um por imagem do alvo; vazio se o efeito não tem uniforms.
    uniform_buffers: Vec<UniformBuffer>,
    set0_layout: vk::DescriptorSetLayout,
    descriptor_pool: vk::DescriptorPool,
    sets0: Vec<vk::DescriptorSet>,
    passes: Vec<PassRes>,
    target_views: Vec<vk::ImageView>,
    /// Imagem UNORM em que os passes trabalham quando o alvo é sRGB; `image` nula nos demais casos. Numa cadeia é um apelido da que as
    /// etapas compartilham.
    work: GpuImage,
    /// Quem traz o quadro para `work` e quem o devolve (ver [`Place`]).
    place: Place,
    depth_barrier: Option<record::DepthBarrier>,
    /// View do aspecto de profundidade da imagem do jogo (nula se nenhum passe a amostra).
    depth_view: vk::ImageView,
    command_pool: vk::CommandPool,
    /// Dois por imagem do alvo, que se revezam: um vai no envio, o outro é gravado para o envio seguinte (ver [`Effect::record_next`]).
    command_buffers: Vec<[vk::CommandBuffer; 2]>,
    /// Qual dos dois de cada imagem vai no próximo envio.
    turn: Vec<usize>,
    /// O da vez já foi enviado e a gravação do outro falhou: não pode ser enviado de novo.
    spent: Vec<bool>,
    /// O que os command buffers processam: fica guardado para gravá-los a cada quadro.
    kept: KeptTarget,
    /// Uniforms alimentados pelo runtime (`source = "timer"` etc.).
    sources: Sources,
    /// Buffers reaproveitados das escritas das fontes (sem alocar por quadro).
    sources_scratch: Vec<(usize, Vec<u8>)>,
}

/// A textura vem de um arquivo de imagem (`source = "..."`)?
fn is_file(t: &Texture) -> bool {
    t.semantic.is_none() && fx_bundle::images::source_of(t).is_some()
}

/// Posição de uma textura no manifesto.
fn tex_position(m: &fx_bundle::Manifest, tex: &Texture) -> usize {
    m.textures.iter().position(|t| t.unique_name == tex.unique_name).unwrap_or(0)
}

/// Uma textura de arquivo só roda se o bundle trouxe a imagem e o formato é de 8 bits.
fn file_texture_supported(bundle: &Bundle, tex: &Texture, index: usize) -> Result<(), Error> {
    let source = fx_bundle::images::source_of(tex).unwrap_or("?");
    if bundle.image(index).is_none() {
        return Err(unsupported(format!("texture {:?}: the bundle has no image for {source:?}", tex.name)));
    }
    if convert::pack_pixels(tex.format, &[0; 4]).is_none() {
        return Err(unsupported(format!("texture {:?}: format {:?} from a file", tex.name, tex.format)));
    }
    Ok(())
}

/// Para cada textura de arquivo, se os samplers que a leem pedem sRGB. Os samplers de uma mesma textura têm de
/// concordar: a imagem tem um formato só.
fn file_texture_srgb(m: &fx_bundle::Manifest) -> Result<HashMap<usize, bool>, Error> {
    let mut out: HashMap<usize, bool> = HashMap::new();
    for s in &m.samplers {
        let Some((index, tex)) = m.textures.iter().enumerate().find(|(_, t)| t.unique_name == s.texture) else { continue };
        if !is_file(tex) {
            continue;
        }
        if let Some(previous) = out.insert(index, s.srgb)
            && previous != s.srgb
        {
            return Err(unsupported(format!("texture {:?}: read with and without sRGB", tex.name)));
        }
    }
    Ok(out)
}

/// Textura que um sampler amostra: o frame (cópia) ou uma textura intermediária.
fn sampled_texture<'a>(bundle: &'a Bundle, sampler: u32) -> Result<(&'a Texture, usize), Error> {
    let m = &bundle.manifest;
    let s = m.samplers.get(sampler as usize).ok_or_else(|| Error::Invalid(format!("sampler {sampler}")))?;
    let (index, tex) = m
        .textures
        .iter()
        .enumerate()
        .find(|(_, t)| t.unique_name == s.texture)
        .ok_or_else(|| Error::Invalid(format!("textura {:?}", s.texture)))?;
    Ok((tex, index))
}

impl Effect {
    /// Cria o efeito para a técnica `technique` do bundle. Em caso de erro, libera o que já criou.
    ///
    /// `queue` só é usada aqui, uma vez, para inicializar as texturas intermediárias.
    ///
    /// # Safety
    /// `device` válido; `memory` do mesmo dispositivo físico; `target.images` válidas e livres de uso;
    /// `queue` da família `target.queue_family`, sem outro uso concorrente durante a chamada.
    pub unsafe fn new(
        device: &ash::Device,
        memory: &vk::PhysicalDeviceMemoryProperties,
        bundle: &Bundle,
        technique: usize,
        target: &Target<'_>,
        queue: vk::Queue,
    ) -> Result<Self, Error> {
        unsafe { Self::new_in_chain(device, memory, bundle, technique, target, Some(queue), None) }
    }

    /// Como [`Effect::new`], com as texturas compartilhadas da cadeia e o lugar da etapa nela (e, com `queue` `None`, sem usar nenhuma fila: a
    /// inicialização das texturas fica pendente para [`Effect::finish_init`], e a criação pode rodar fora da thread do jogo): uma textura que outra etapa já criou com o mesmo
    /// nome e propriedades é a mesma imagem, e as que esta etapa cria ficam à disposição das seguintes.
    ///
    /// # Safety
    /// As mesmas de [`Effect::new`]; as texturas compartilhadas precisam viver mais que o efeito.
    pub(crate) unsafe fn new_in_chain(
        device: &ash::Device,
        memory: &vk::PhysicalDeviceMemoryProperties,
        bundle: &Bundle,
        technique: usize,
        target: &Target<'_>,
        queue: Option<vk::Queue>,
        chain: Option<(&mut Shared, Place)>,
    ) -> Result<Self, Error> {
        let (shared, place) = chain.map_or((None, Place::ALONE), |(shared, place)| (Some(shared), place));
        // Antes de construir: os pipelines criados no `build` usam o cache, e a guarda garante
        // que ele existe durante a criação e é destruído quando o último efeito sai.
        let mut effect = Self { key: (bundle.id, technique), place, pipeline_cache: Some(unsafe { pipeline_cache::acquire(device) }), ..Self::default() };
        if let Err(e) = unsafe { effect.build(device, memory, bundle, technique, target, queue, shared) } {
            unsafe { effect.destroy(device) };
            return Err(e);
        }
        Ok(effect)
    }

    /// O tempo da GPU de cada passe (rótulo, o que é, microssegundos) da última execução já concluída, se o efeito foi criado com
    /// `LINUX_RESHADE_PROFILE_PASSES` no ambiente. `tick_ns` é `timestamp_period` da GPU.
    ///
    /// # Safety
    /// A GPU não pode estar executando o command buffer do efeito.
    pub unsafe fn pass_times(&self, device: &ash::Device, tick_ns: f32) -> Vec<(String, TimeKind, f32)> {
        let Some(profile) = &self.profile else { return Vec::new() };
        let passes = profile.labels.len();
        let mut ticks = vec![0u64; record::profile_stamps(passes) as usize];
        if unsafe { device.get_query_pool_results(profile.pool, 0, &mut ticks, vk::QueryResultFlags::TYPE_64) }.is_err() {
            return Vec::new();
        }
        let us = |from: usize| ticks[from + 1].saturating_sub(ticks[from]) as f32 * tick_ns / 1000.0;
        let mut rows = vec![("entrada".to_string(), TimeKind::Copies, us(0))];
        for (k, label) in profile.labels.iter().enumerate() {
            rows.push((label.clone(), TimeKind::Copies, us(3 * k + 1)));
            rows.push((label.clone(), TimeKind::Draw, us(3 * k + 2)));
            rows.push((label.clone(), TimeKind::After, us(3 * k + 3)));
        }
        rows.push(("saída".to_string(), TimeKind::Copies, us(3 * passes + 1)));
        rows
    }

    /// O trabalho que um quadro deste efeito grava (cópias, barreiras, desenhos): a contagem do
    /// command buffer, para provar estreitamentos sem prometer tempo.
    pub fn frame_counts(&self) -> FrameCounts {
        self.counts
    }

    /// Imagens de tela cheia que o efeito mantém além das texturas dele (cópia do frame, cópia sRGB, espelho sRGB e, fora de cadeia, a
    /// imagem de trabalho): o que não é usado não deve estar aqui.
    pub fn allocated_frame_images(&self) -> u32 {
        self.copy.images.len() as u32 + [&self.copy_srgb, &self.frame_srgb, &self.work].map(|image| u32::from(image.is_owned())).iter().sum::<u32>()
    }

    /// O bundle (`Bundle::id`) e a técnica deste efeito.
    pub fn key(&self) -> (u64, usize) {
        self.key
    }

    /// Command buffer que processa a imagem `index` do alvo.
    ///
    /// Submissão (feita por quem usa): espere o semáforo do renderizador em `ALL_COMMANDS`.
    pub fn command_buffer(&self, index: usize) -> vk::CommandBuffer {
        self.command_buffers[index][self.turn[index]]
    }

    /// Depois de enviar o command buffer da imagem `index`: grava o outro par dela, que passa a ser o do próximo envio. Cada gravação vai
    /// para a GPU uma vez só, e a CPU grava enquanto a GPU já trabalha neste quadro (gravar antes do envio atrasava o quadro pelo tempo
    /// inteiro da gravação).
    ///
    /// Existe por causa do driver da NVIDIA: com os buffers gravados uma vez na criação da cadeia e reenviados por centenas de quadros,
    /// ele derruba a GPU de vez em quando (Xid 69, `c797/2158/9e04c002`) 1 a 2,5 s depois de uma cadeia nova ficar pronta, sempre dentro
    /// de um desses buffers, ao ligar o pipeline de um passe. Medições e o que foi descartado: "Xid 69" em `docs/arquitetura/depth.md`.
    ///
    /// Se falhar, o próximo envio dessa imagem depende de [`Effect::ensure_recorded`].
    ///
    /// # Safety
    /// O penúltimo envio dessa imagem já terminou na GPU (espere a fence dela antes de cada envio); as imagens do alvo continuam válidas.
    pub unsafe fn record_next(&mut self, device: &ash::Device, index: usize) -> Result<(), vk::Result> {
        let next = 1 - self.turn[index];
        self.spent[index] = true;
        unsafe { self.record_image(device, index, next, vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT) }?;
        self.turn[index] = next;
        self.spent[index] = false;
        Ok(())
    }

    /// Antes de enviar a imagem `index`: se a gravação depois do envio anterior falhou, tenta de novo. Com erro, não envie.
    ///
    /// # Safety
    /// As mesmas de [`Effect::record_next`].
    pub unsafe fn ensure_recorded(&mut self, device: &ash::Device, index: usize) -> Result<(), vk::Result> {
        if self.spent[index] { unsafe { self.record_next(device, index) } } else { Ok(()) }
    }

    /// Diz onde a etapa ficou na cadeia (ver [`Place`]), que muda quando uma etapa é pulada, entra ou sai. Se isso muda os comandos, regrava
    /// os do próximo envio de cada imagem; a que falhar fica para [`Effect::ensure_recorded`].
    ///
    /// # Safety
    /// A GPU não pode estar executando os command buffers deste efeito.
    pub(crate) unsafe fn set_place(&mut self, device: &ash::Device, place: Place) {
        if std::mem::replace(&mut self.place, place) == place || self.work.image == vk::Image::null() {
            return;
        }
        for index in 0..self.command_buffers.len() {
            // Sem `ONE_TIME_SUBMIT`, como na criação: serve também a quem reenvia sempre a mesma.
            match unsafe { self.record_image(device, index, self.turn[index], vk::CommandBufferUsageFlags::empty()) } {
                Ok(counts) => (self.counts, self.spent[index]) = (counts, false),
                Err(_) => self.spent[index] = true,
            }
        }
    }

    /// # Safety
    /// As mesmas de [`Effect::record_next`].
    unsafe fn record_image(&self, device: &ash::Device, index: usize, which: usize, usage: vk::CommandBufferUsageFlags) -> Result<FrameCounts, vk::Result> {
        let present = |image: vk::Image| (image != vk::Image::null()).then_some(image);
        let rec = record::Recording {
            device,
            passes: &self.passes,
            copy: self.copy.images.first().map(|c| c.image),
            copy_srgb: present(self.copy_srgb.image),
            shadow: present(self.frame_srgb.image),
            work: present(self.work.image),
            place: self.place,
            depth: self.depth_barrier,
            frame: self.kept.images[index],
            frame_extent: self.kept.extent,
            rest_layout: self.kept.rest_layout,
            set0: self.sets0.get(index).copied(),
            profile: self.profile.as_ref().map(|p| p.pool),
        };
        unsafe { record::record(&rec, self.command_buffers[index][which], index, usage) }
    }

    /// Escreve `bytes` no buffer de uniforms da imagem `index`, a partir de `offset`. Sem efeito se o
    /// efeito não tem uniforms.
    ///
    /// # Safety
    /// A GPU não deve estar executando o command buffer dessa imagem (espere a fence dela).
    pub unsafe fn write_uniforms(&self, index: usize, offset: usize, bytes: &[u8]) {
        if let Some(ub) = self.uniform_buffers.get(index) {
            unsafe { ub.write(offset, bytes) };
        }
    }

    /// Escreve no buffer de uniforms da imagem `index` os valores que o runtime fornece neste frame
    /// (tempo, número do frame, aleatório...). Chame depois de esperar a fence da imagem e antes de
    /// submeter o command buffer.
    ///
    /// # Safety
    /// A GPU não deve estar executando o command buffer dessa imagem.
    pub unsafe fn update_sources(&mut self, index: usize, frame: &FrameInfo) {
        if self.sources.is_empty() {
            return;
        }
        let mut writes = std::mem::take(&mut self.sources_scratch);
        self.sources.evaluate_into(frame, &mut writes);
        for (offset, bytes) in &writes {
            unsafe { self.write_uniforms(index, *offset, bytes) };
        }
        self.sources_scratch = writes;
    }

    /// O controle que a pessoa está editando agora (`overlay_active` dos efeitos que o usam).
    pub fn set_active_control(&mut self, name: Option<&str>) {
        self.sources.set_active_control(name);
    }

    /// Uniforms com `source` que o runtime não alimenta (mouse, teclado, overlay...): ficam com o
    /// valor padrão do manifesto. Útil para a layer registrar no log.
    pub fn ignored_sources(&self) -> &[String] {
        self.sources.ignored()
    }

    /// Libera tudo. Pode ser chamado mais de uma vez.
    ///
    /// # Safety
    /// A GPU não pode estar executando os command buffers deste efeito.
    pub unsafe fn destroy(&mut self, device: &ash::Device) {
        unsafe {
            if let Some(profile) = self.profile.take() {
                device.destroy_query_pool(profile.pool, None);
            }
            if self.command_pool != vk::CommandPool::null() {
                device.destroy_command_pool(std::mem::take(&mut self.command_pool), None); // libera os command buffers
            }
            self.command_buffers.clear();
            if let Some(mut pending) = self.pending_init.take() {
                for mut buffer in pending.staging.drain(..) {
                    buffer.destroy(device);
                }
            }
            for mut pass in self.passes.drain(..) {
                for f in pass.framebuffers.drain(..) {
                    device.destroy_framebuffer(f, None);
                }
                if pass.pipeline != vk::Pipeline::null() {
                    device.destroy_pipeline(pass.pipeline, None);
                }
                if pass.pipeline_layout != vk::PipelineLayout::null() {
                    device.destroy_pipeline_layout(pass.pipeline_layout, None);
                }
                if pass.set1_layout != vk::DescriptorSetLayout::null() {
                    device.destroy_descriptor_set_layout(pass.set1_layout, None);
                }
                if let Some(c) = &pass.compute
                    && c.set2_layout != vk::DescriptorSetLayout::null()
                {
                    device.destroy_descriptor_set_layout(c.set2_layout, None);
                }
                if pass.render_pass != vk::RenderPass::null() {
                    device.destroy_render_pass(pass.render_pass, None);
                }
            }
            if self.descriptor_pool != vk::DescriptorPool::null() {
                device.destroy_descriptor_pool(std::mem::take(&mut self.descriptor_pool), None); // libera os sets
            }
            self.sets0.clear();
            if self.set0_layout != vk::DescriptorSetLayout::null() {
                device.destroy_descriptor_set_layout(std::mem::take(&mut self.set0_layout), None);
            }
            for s in self.samplers.drain(..) {
                device.destroy_sampler(s, None);
            }
            for mut ub in self.uniform_buffers.drain(..) {
                ub.destroy(device);
            }
            // As views de armazenamento referenciam as texturas: saem antes delas (destruir a
            // imagem ainda referenciada por uma view é ordem inválida, mesmo o driver tolerando).
            for v in self.storage_views.drain(..) {
                device.destroy_image_view(v, None);
            }
            for mut t in self.textures.drain(..) {
                t.destroy(device);
            }
            for v in self.target_views.drain(..) {
                device.destroy_image_view(v, None);
            }
            self.copy.destroy(device);
            self.copy_srgb.destroy(device);
            self.work.destroy(device);
            if self.depth_view != vk::ImageView::null() {
                device.destroy_image_view(std::mem::take(&mut self.depth_view), None);
            }
            self.frame_srgb.destroy(device);
            // Por último: os pipelines deste efeito já saíram; se esta era a última guarda do
            // dispositivo, o cache é gravado e destruído aqui.
            drop(self.pipeline_cache.take());
        }
    }

}
