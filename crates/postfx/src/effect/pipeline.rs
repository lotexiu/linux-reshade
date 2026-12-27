//! Render pass e pipeline de um passe do efeito.

use super::convert;
use ash::vk;
use fx_bundle::manifest::Pass;

/// Cache de pipelines do driver (`VkPipelineCache`), um por dispositivo, guardado em arquivo entre execuções.
///
/// Criar os pipelines de uma cadeia custa segundos (o driver compila o SPIR-V para a GPU); com o cache em disco, a
/// segunda vez que o mesmo efeito aparece (outra sessão do jogo, trocar de preset, mudar a resolução) é quase de graça.
/// O driver confere o cabeçalho (GPU, versão do driver) e ignora dados que não são dele, então um arquivo velho ou de
/// outra placa é inofensivo.
pub mod cache {
    use ash::vk::{self, Handle};
    use std::collections::HashMap;
    use std::io::{Read, Write};
    use std::os::unix::fs::OpenOptionsExt;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::sync::{Mutex, OnceLock};

    /// Teto de leitura do arquivo de cache: cache real tem poucos MiB; arquivo enorme/symlink para
    /// fonte infinita não pode estourar a memória dentro do jogo (o cache é só uma otimização).
    const MAX_CACHE_BYTES: u64 = 128 << 20;
    // Flags do Linux (o projeto é Linux): não seguir symlink, não bloquear em FIFO.
    const O_NOFOLLOW: i32 = 0o400000;
    const O_NONBLOCK: i32 = 0o4000;

    static PATH: OnceLock<PathBuf> = OnceLock::new();
    static CACHES: Mutex<Option<HashMap<u64, Entry>>> = Mutex::new(None);
    /// Geração da próxima entrada: uma guarda velha (de um cache já liberado à força) não pode
    /// decrementar nem destruir a entrada nova de um dispositivo que reusou o mesmo handle.
    static NEXT_GENERATION: Mutex<u64> = Mutex::new(1);

    struct Entry {
        /// Nulo até o primeiro uso: a guarda pode existir pela vida do dispositivo (na layer)
        /// sem ler o arquivo nem criar `VkPipelineCache` para um jogo que nunca liga efeito.
        cache: vk::PipelineCache,
        created: bool,
        /// Guardas vivas (`Effect`s e, na layer, o próprio dispositivo). Ao zerar, o cache é
        /// gravado e destruído: ninguém precisa lembrar de chamar `release`.
        refs: usize,
        generation: u64,
        /// Um pipeline novo entrou desde a última gravação em arquivo.
        dirty: bool,
    }

    /// Onde o cache fica no disco (a primeira chamada vale). Sem isto, `LINUX_RESHADE_PIPELINE_CACHE` decide; sem nenhum
    /// dos dois, não há cache em disco (o `VkPipelineCache` ainda existe, só na memória do processo).
    pub fn set_path(path: PathBuf) {
        let _ = PATH.set(path);
    }

    fn path() -> Option<PathBuf> {
        PATH.get().cloned().or_else(|| std::env::var_os("LINUX_RESHADE_PIPELINE_CACHE").map(PathBuf::from))
    }

    fn lock_caches() -> std::sync::MutexGuard<'static, Option<HashMap<u64, Entry>>> {
        CACHES.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Uma referência ao cache de pipelines de um dispositivo. Enquanto alguma guarda viver, o
    /// `VkPipelineCache` existe; quando a última cai, ele é gravado em arquivo (se mudou) e
    /// destruído — antes de o dispositivo poder ser destruído, sem o consumidor precisar chamar
    /// nada. É o que faltava para quem usa o postfx fora da layer (testes, outro consumidor):
    /// o cache vazava e a validação acusava `vkDestroyDevice` com filho vivo.
    ///
    /// A guarda guarda uma cópia da tabela de funções do dispositivo; soltá-la depois de
    /// `vkDestroyDevice` é erro do consumidor, como usar qualquer outro objeto do dispositivo.
    pub struct Guard {
        device: ash::Device,
        generation: u64,
    }

    impl Guard {
        /// O `VkPipelineCache`, criado agora se ainda não foi (nulo se a criação falhou: o
        /// driver aceita e não guarda nada, e se esta guarda já foi liberada à força).
        pub fn handle(&self) -> vk::PipelineCache {
            let mut caches = lock_caches();
            let Some(entry) = caches.as_mut().and_then(|m| m.get_mut(&self.device.handle().as_raw())).filter(|e| e.generation == self.generation) else {
                return vk::PipelineCache::null();
            };
            ensure_created(&self.device, entry)
        }
    }

    /// Cria o `VkPipelineCache` da entrada na primeira vez, com os dados do arquivo.
    fn ensure_created(device: &ash::Device, entry: &mut Entry) -> vk::PipelineCache {
        if entry.created {
            return entry.cache;
        }
        entry.created = true;
        let data = path().map(|p| read_limited(&p)).unwrap_or_default();
        let info = vk::PipelineCacheCreateInfo::default().initial_data(&data);
        // SAFETY: `device` é o dono da entrada e está vivo (há guarda); `data` vive até o fim.
        entry.cache = unsafe { device.create_pipeline_cache(&info, None) }
            .or_else(|_| unsafe { device.create_pipeline_cache(&vk::PipelineCacheCreateInfo::default(), None) })
            .unwrap_or(vk::PipelineCache::null());
        entry.cache
    }

    impl Drop for Guard {
        fn drop(&mut self) {
            let raw = self.device.handle().as_raw();
            let last = {
                let mut caches = lock_caches();
                let Some(map) = caches.as_mut() else { return };
                let Some(entry) = map.get_mut(&raw).filter(|e| e.generation == self.generation) else {
                    return; // já liberado à força por `release`: esta guarda não manda mais em nada
                };
                entry.refs = entry.refs.saturating_sub(1);
                if entry.refs > 0 {
                    return;
                }
                map.remove(&raw)
            };
            if let Some(entry) = last {
                // SAFETY: a guarda só cai com o dispositivo vivo (contrato acima) e nenhuma
                // criação de pipeline pode estar em andamento sem uma guarda viva segurando o cache.
                unsafe { save_and_destroy(&self.device, entry) };
            }
        }
    }

    /// Pega uma referência ao cache do dispositivo. O `VkPipelineCache` em si só é criado no
    /// primeiro uso (`Guard::handle` ou criação de pipeline). Soltar a última guarda grava e
    /// destrói o cache, se ele chegou a existir.
    ///
    /// # Safety
    /// `device` válido, e vivo enquanto a guarda viver.
    pub unsafe fn acquire(device: &ash::Device) -> Guard {
        let raw = device.handle().as_raw();
        let mut caches = lock_caches();
        let map = caches.get_or_insert_with(HashMap::new);
        if let Some(entry) = map.get_mut(&raw) {
            entry.refs += 1;
            return Guard { device: device.clone(), generation: entry.generation };
        }
        let generation = {
            let mut next = NEXT_GENERATION.lock().unwrap_or_else(|e| e.into_inner());
            let generation = *next;
            *next = next.wrapping_add(1).max(1);
            generation
        };
        map.insert(raw, Entry { cache: vk::PipelineCache::null(), created: false, refs: 1, generation, dirty: false });
        Guard { device: device.clone(), generation }
    }

    /// O cache do dispositivo, se alguma guarda o mantém vivo; nulo caso contrário (criar
    /// pipelines sem cache é válido; criar um cache sem dono é o vazamento que isto evita).
    pub(crate) fn get(device: &ash::Device) -> vk::PipelineCache {
        let mut caches = lock_caches();
        let Some(entry) = caches.as_mut().and_then(|m| m.get_mut(&device.handle().as_raw())) else {
            return vk::PipelineCache::null();
        };
        ensure_created(device, entry)
    }

    /// Avisa que um pipeline novo entrou no cache do dispositivo (o arquivo precisa ser regravado).
    pub(crate) fn touched(device: &ash::Device) {
        let mut caches = lock_caches();
        if let Some(entry) = caches.as_mut().and_then(|m| m.get_mut(&device.handle().as_raw())) {
            entry.dirty = true;
        }
    }

    /// Lê o cache com limite; qualquer problema (grande demais, não regular, ilegível) vira cache
    /// vazio, que o driver aceita e só custa recompilar.
    fn read_limited(path: &Path) -> Vec<u8> {
        let Ok(file) = std::fs::OpenOptions::new().read(true).custom_flags(O_NOFOLLOW | O_NONBLOCK).open(path) else {
            return Vec::new();
        };
        match file.metadata() {
            Ok(meta) if meta.is_file() && meta.len() <= MAX_CACHE_BYTES => {}
            _ => return Vec::new(),
        }
        let mut data = Vec::new();
        if file.take(MAX_CACHE_BYTES + 1).read_to_end(&mut data).is_err() || data.len() as u64 > MAX_CACHE_BYTES {
            return Vec::new();
        }
        data
    }

    fn write(path: &Path, data: &[u8]) {
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        // Tmp único com create_new + O_NOFOLLOW + 0600: symlink plantado no nome previsível de
        // antes não recebe o cache, e o rename substitui o destino sem seguir link dele.
        static COUNTER: AtomicU32 = AtomicU32::new(0);
        for _ in 0..8 {
            let tmp = path.with_extension(format!("tmp{}-{}", std::process::id(), COUNTER.fetch_add(1, Ordering::Relaxed)));
            let Ok(mut file) = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).custom_flags(O_NOFOLLOW).open(&tmp) else {
                continue;
            };
            let ok = file.write_all(data).and_then(|()| file.sync_all()).is_ok();
            drop(file);
            if ok && std::fs::rename(&tmp, path).is_ok() {
                return;
            }
            let _ = std::fs::remove_file(&tmp);
            return;
        }
    }


    /// Grava os dados do cache no arquivo, se há caminho e algo mudou. Não cria cache nenhum:
    /// salvar um dispositivo que nunca criou pipeline não pode inventar um `VkPipelineCache`
    /// (nem regravar o arquivo com dados vazios por cima do cache de outra sessão).
    fn save_entry(device: &ash::Device, entry: &mut Entry) {
        let Some(path) = path() else { return };
        if !entry.dirty || entry.cache == vk::PipelineCache::null() {
            return;
        }
        entry.dirty = false;
        // SAFETY: `entry.cache` é deste `device`.
        if let Ok(data) = unsafe { device.get_pipeline_cache_data(entry.cache) }
            && !data.is_empty()
        {
            write(&path, &data);
        }
    }

    /// Grava o cache do dispositivo no arquivo, se ele existe e algo mudou desde a última gravação.
    pub fn save(device: &ash::Device) {
        let mut caches = lock_caches();
        if let Some(entry) = caches.as_mut().and_then(|m| m.get_mut(&device.handle().as_raw())) {
            save_entry(device, entry);
        }
    }

    /// # Safety
    /// `entry.cache` é deste `device`, vivo, e nenhum pipeline está sendo criado com ele agora.
    unsafe fn save_and_destroy(device: &ash::Device, mut entry: Entry) {
        // Grava mesmo sem pipeline novo nesta sessão? Não: sem mudança, o arquivo já tem estes
        // dados (ou dados de outra GPU, que não devem ser sobrescritos à toa).
        save_entry(device, &mut entry);
        if entry.cache != vk::PipelineCache::null() {
            unsafe { device.destroy_pipeline_cache(entry.cache, None) };
        }
    }

    /// Grava e destrói o cache do dispositivo agora, mesmo com guardas vivas (elas viram
    /// inofensivas: a geração não casa mais). É a rede de segurança de quem vai destruir o
    /// dispositivo já; o caminho normal é soltar as guardas.
    ///
    /// # Safety
    /// Nenhum pipeline está sendo criado neste dispositivo agora.
    pub unsafe fn release(device: &ash::Device) {
        let entry = {
            let mut caches = lock_caches();
            caches.as_mut().and_then(|m| m.remove(&device.handle().as_raw()))
        };
        if let Some(entry) = entry {
            unsafe { save_and_destroy(device, entry) };
        }
    }
    #[cfg(test)]
    mod tests {
        use super::*;
        use std::os::unix::fs::MetadataExt;

        fn dir(name: &str) -> PathBuf {
            let d = std::env::temp_dir().join(format!("lr-pipeline-cache-{}-{name}", std::process::id()));
            let _ = std::fs::remove_dir_all(&d);
            std::fs::create_dir_all(&d).unwrap();
            d
        }

        #[test]
        fn oversized_or_non_regular_cache_is_ignored() {
            let d = dir("big");
            let path = d.join("cache.bin");
            let file = std::fs::File::create(&path).unwrap();
            file.set_len(MAX_CACHE_BYTES + 1).unwrap();
            drop(file);
            assert!(read_limited(&path).is_empty(), "acima do teto: cache vazio, sem ler tudo");
            let link = d.join("link.bin");
            std::os::unix::fs::symlink("/dev/zero", &link).unwrap();
            assert!(read_limited(&link).is_empty(), "symlink para fonte infinita não é seguido");
        }

        #[test]
        fn write_replaces_a_planted_symlink_without_touching_the_target() {
            let d = dir("write");
            let victim = d.join("victim");
            std::fs::write(&victim, [7u8; 17]).unwrap();
            let path = d.join("cache.bin");
            std::os::unix::fs::symlink(&victim, &path).unwrap();
            write(&path, b"cache-novo");
            assert_eq!(std::fs::read(&victim).unwrap(), [7u8; 17], "a vítima não foi escrita");
            assert_eq!(read_limited(&path), b"cache-novo");
            assert_eq!(std::fs::metadata(&path).unwrap().mode() & 0o777, 0o600);
            write(&path, b"outro");
            assert_eq!(read_limited(&path), b"outro", "regravar por cima funciona");
        }
    }

}
/// Para onde um passe escreve.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Output {
    /// O frame do jogo (a imagem do swapchain).
    #[default]
    Frame,
    /// Texturas intermediárias do efeito.
    Textures,
}

/// Cria o render pass. Os anexos de textura ficam sempre em `SHADER_READ_ONLY_OPTIMAL` entre
/// passes; o frame fica em `COLOR_ATTACHMENT_OPTIMAL` (as transições de/para o layout de repouso e
/// para a cópia são barreiras explícitas na gravação).
///
/// # Safety
/// `device` válido.
pub unsafe fn create_render_pass(
    device: &ash::Device,
    pass: &Pass,
    output: Output,
    formats: &[vk::Format],
) -> Result<vk::RenderPass, vk::Result> {
    let attachment_layout = match output {
        Output::Frame => vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL,
        Output::Textures => vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
    };
    // O passe só pode descartar o conteúdo se limpa. Cobrir a tela com um triângulo sem blend NÃO basta: o shader pode dar
    // `discard` nos pixels que não quer mudar (o SMAA do iMMERSE só escreve onde há borda e conta com o quadro do jogo por baixo),
    // e com DONT_CARE o resto virava preto.
    let load_op = if pass.clear { vk::AttachmentLoadOp::CLEAR } else { vk::AttachmentLoadOp::LOAD };
    // Com DONT_CARE o layout inicial pode ser UNDEFINED; com LOAD precisa ser o real.
    let initial = if load_op == vk::AttachmentLoadOp::DONT_CARE { vk::ImageLayout::UNDEFINED } else { attachment_layout };

    let attachments: Vec<_> = formats
        .iter()
        .map(|&format| {
            vk::AttachmentDescription::default()
                .format(format)
                .samples(vk::SampleCountFlags::TYPE_1)
                .load_op(load_op)
                .store_op(vk::AttachmentStoreOp::STORE)
                .stencil_load_op(vk::AttachmentLoadOp::DONT_CARE)
                .stencil_store_op(vk::AttachmentStoreOp::DONT_CARE)
                .initial_layout(initial)
                .final_layout(attachment_layout)
        })
        .collect();
    let refs: Vec<_> = (0..formats.len() as u32)
        .map(|attachment| vk::AttachmentReference::default().attachment(attachment).layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL))
        .collect();
    let subpass = vk::SubpassDescription::default().pipeline_bind_point(vk::PipelineBindPoint::GRAPHICS).color_attachments(&refs);

    // Entrada: o que veio antes (leituras do passe anterior, escritas no anexo) termina antes de
    // escrevermos. Saída: nossa escrita fica visível para quem amostrar a textura depois.
    let dependencies = [
        vk::SubpassDependency::default()
            .src_subpass(vk::SUBPASS_EXTERNAL)
            .dst_subpass(0)
            .src_stage_mask(vk::PipelineStageFlags::FRAGMENT_SHADER | vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT)
            .src_access_mask(vk::AccessFlags::SHADER_READ | vk::AccessFlags::COLOR_ATTACHMENT_WRITE)
            .dst_stage_mask(vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT)
            .dst_access_mask(vk::AccessFlags::COLOR_ATTACHMENT_READ | vk::AccessFlags::COLOR_ATTACHMENT_WRITE),
        vk::SubpassDependency::default()
            .src_subpass(0)
            .dst_subpass(vk::SUBPASS_EXTERNAL)
            .src_stage_mask(vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT)
            .src_access_mask(vk::AccessFlags::COLOR_ATTACHMENT_WRITE)
            .dst_stage_mask(vk::PipelineStageFlags::VERTEX_SHADER | vk::PipelineStageFlags::FRAGMENT_SHADER | vk::PipelineStageFlags::TRANSFER)
            .dst_access_mask(vk::AccessFlags::SHADER_READ | vk::AccessFlags::TRANSFER_READ),
    ];
    let subpasses = [subpass];
    unsafe {
        device.create_render_pass(
            &vk::RenderPassCreateInfo::default().attachments(&attachments).subpasses(&subpasses).dependencies(&dependencies),
            None,
        )
    }
}

/// Cria o pipeline gráfico do passe com os módulos SPIR-V já carregados.
///
/// # Safety
/// `device` válido; `vertex`/`pixel` são SPIR-V válido com os entry points `vertex_name`/`pixel_name`.
pub unsafe fn create_pipeline(
    device: &ash::Device,
    pass: &Pass,
    render_pass: vk::RenderPass,
    layout: vk::PipelineLayout,
    vertex: &[u32],
    pixel: &[u32],
    attachment_count: usize,
) -> Result<vk::Pipeline, vk::Result> {
    unsafe {
        // Os nomes vêm do manifesto; o `CString` precisa viver até a criação do pipeline. Criados
        // antes dos módulos para um nome inválido não vazar shader module já criado.
        let vert_name = std::ffi::CString::new(pass.vertex_entry.as_str()).map_err(|_| vk::Result::ERROR_INITIALIZATION_FAILED)?;
        let frag_name = std::ffi::CString::new(pass.pixel_entry.as_str()).map_err(|_| vk::Result::ERROR_INITIALIZATION_FAILED)?;
        let vert = device.create_shader_module(&vk::ShaderModuleCreateInfo::default().code(vertex), None)?;
        let frag = match device.create_shader_module(&vk::ShaderModuleCreateInfo::default().code(pixel), None) {
            Ok(m) => m,
            Err(e) => {
                device.destroy_shader_module(vert, None);
                return Err(e);
            }
        };
        let stages = [
            vk::PipelineShaderStageCreateInfo::default().stage(vk::ShaderStageFlags::VERTEX).module(vert).name(&vert_name),
            vk::PipelineShaderStageCreateInfo::default().stage(vk::ShaderStageFlags::FRAGMENT).module(frag).name(&frag_name),
        ];

        let blend_attachments: Vec<_> = (0..attachment_count)
            .map(|k| {
                let b = pass.blend.get(k).or(pass.blend.first());
                match b {
                    Some(b) => vk::PipelineColorBlendAttachmentState::default()
                        .blend_enable(b.enable)
                        .src_color_blend_factor(convert::blend_factor(b.src_color))
                        .dst_color_blend_factor(convert::blend_factor(b.dst_color))
                        .color_blend_op(convert::blend_op(b.color_op))
                        .src_alpha_blend_factor(convert::blend_factor(b.src_alpha))
                        .dst_alpha_blend_factor(convert::blend_factor(b.dst_alpha))
                        .alpha_blend_op(convert::blend_op(b.alpha_op))
                        .color_write_mask(vk::ColorComponentFlags::from_raw(b.write_mask & 0xF)),
                    None => vk::PipelineColorBlendAttachmentState::default().color_write_mask(vk::ColorComponentFlags::RGBA),
                }
            })
            .collect();

        let vertex_input = vk::PipelineVertexInputStateCreateInfo::default();
        let input_assembly = vk::PipelineInputAssemblyStateCreateInfo::default().topology(convert::topology(pass.topology));
        let viewport = vk::PipelineViewportStateCreateInfo::default().viewport_count(1).scissor_count(1);
        let raster = vk::PipelineRasterizationStateCreateInfo::default()
            .polygon_mode(vk::PolygonMode::FILL)
            .cull_mode(vk::CullModeFlags::NONE)
            .front_face(vk::FrontFace::COUNTER_CLOCKWISE)
            .line_width(1.0);
        let multisample = vk::PipelineMultisampleStateCreateInfo::default().rasterization_samples(vk::SampleCountFlags::TYPE_1);
        let blend = vk::PipelineColorBlendStateCreateInfo::default().attachments(&blend_attachments);
        let dynamic_states = [vk::DynamicState::VIEWPORT, vk::DynamicState::SCISSOR];
        let dynamic = vk::PipelineDynamicStateCreateInfo::default().dynamic_states(&dynamic_states);
        let info = vk::GraphicsPipelineCreateInfo::default()
            .stages(&stages)
            .vertex_input_state(&vertex_input)
            .input_assembly_state(&input_assembly)
            .viewport_state(&viewport)
            .rasterization_state(&raster)
            .multisample_state(&multisample)
            .color_blend_state(&blend)
            .dynamic_state(&dynamic)
            .layout(layout)
            .render_pass(render_pass)
            .subpass(0);
        let result = device.create_graphics_pipelines(cache::get(device), &[info], None);
        if result.is_ok() {
            cache::touched(device);
        }
        device.destroy_shader_module(vert, None);
        device.destroy_shader_module(frag, None);
        result.map(|p| p[0]).map_err(|(_, e)| e)
    }
}

/// Cria o pipeline de compute de um passe.
///
/// # Safety
/// `device` válido; `code` é SPIR-V válido com o entry point `entry`.
pub unsafe fn create_compute_pipeline(device: &ash::Device, layout: vk::PipelineLayout, code: &[u32], entry: &str) -> Result<vk::Pipeline, vk::Result> {
    unsafe {
        let name = std::ffi::CString::new(entry).map_err(|_| vk::Result::ERROR_INITIALIZATION_FAILED)?;
        let module = device.create_shader_module(&vk::ShaderModuleCreateInfo::default().code(code), None)?;
        let stage = vk::PipelineShaderStageCreateInfo::default().stage(vk::ShaderStageFlags::COMPUTE).module(module).name(&name);
        let info = vk::ComputePipelineCreateInfo::default().stage(stage).layout(layout);
        let result = device.create_compute_pipelines(cache::get(device), &[info], None);
        if result.is_ok() {
            cache::touched(device);
        }
        device.destroy_shader_module(module, None);
        result.map(|p| p[0]).map_err(|(_, e)| e)
    }
}
