//! Contagem do trabalho gravado por quadro (cópias/barreiras de tela cheia), numa cadeia sintética de
//! 9 etapas de um passe que amostra `COLOR` e escreve no frame: a prova dos estreitamentos da fase 6
//! sem prometer tempo (lavapipe não mede tempo de GPU real).

mod common;

use ash::vk;
use common::*;
use fx_bundle::Bundle;
use postfx::effect::{DepthInput, Target};
use postfx::{Chain, FrameCounts, Step};
use std::path::Path;

fn bundle(name: &str) -> Bundle {
    Bundle::load(&Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data").join(name)).expect("carregar o bundle de teste")
}

macro_rules! gpu_or_skip {
    () => {
        match Gpu::software() {
            Some(g) => g,
            None => {
                eprintln!("sem dispositivo Vulkan de software (lavapipe); teste ignorado");
                return;
            }
        }
    };
}

unsafe fn counts_of(gpu: &Gpu, steps: &[Step<'_>], format: vk::Format, depth: Option<DepthInput>) -> (FrameCounts, u32) {
    // Só conta (e executa uma vez, para a validation ver o caminho): a variante da foto abaixo não
    // executa, porque a imagem de teste está de fato no layout de anexo.
    let submit = depth.is_none_or(|d| d.layout != vk::ImageLayout::DEPTH_STENCIL_READ_ONLY_OPTIMAL);
    unsafe {
        let targets = gpu.targets_in(format, 1, input);
        let images: &'static [vk::Image] = Box::leak(targets.images.clone().into_boxed_slice());
        let target = Target { images, format, extent: vk::Extent2D { width: W, height: H }, rest_layout: REST, queue_family: gpu.family, init_command_buffer: None, depth };
        let mut chain = Chain::new(&gpu.device, &gpu.memory, steps, &target, gpu.queue).expect("criar a cadeia");
        let counts = chain.frame_counts();
        let allocated = chain.allocated_frame_images();
        if submit {
            gpu.submit_all(&chain.command_buffers(0));
        }
        chain.destroy(&gpu.device);
        gpu.destroy_targets(targets);
        (counts, allocated)
    }
}

#[test]
fn nine_steps_count_copies_and_barriers_in_unorm_and_srgb() {
    let gpu = gpu_or_skip!();
    let invert = bundle("Invert");
    let step = Step::named(&invert, "Invert").unwrap();
    let nine = [step; 9];
    unsafe {
        // UNORM: uma cópia do frame por etapa.
        let (unorm, allocated) = counts_of(&gpu, &nine, FORMAT, None);
        assert_eq!(unorm.copies, 9, "{unorm:?}");
        assert_eq!(unorm.copy_bytes, 9 * u64::from(W) * u64::from(H) * 4);
        assert_eq!(unorm.draws, 9);
        assert_eq!(unorm.barrier_calls, 45, "{unorm:?}"); // era 54: a transição do frame já em TRANSFER_SRC saiu
        assert_eq!(unorm.image_barriers, 36, "{unorm:?}");
        assert_eq!(unorm.global_barriers, 0, "{unorm:?}"); // era 9: nenhuma barreira ALL/ALL sobrou na cadeia
        assert_eq!(allocated, 9, "uma cópia por etapa");

        // sRGB: a primeira etapa traz o quadro para a imagem de trabalho e a última o devolve; no meio, uma cópia por etapa como em UNORM.
        let (srgb, allocated) = counts_of(&gpu, &nine, vk::Format::R8G8B8A8_SRGB, None);
        assert_eq!(srgb.copies, 11, "{srgb:?}"); // era 27: cada etapa trazia e devolvia o quadro
        assert_eq!(srgb.barrier_calls, 49, "{srgb:?}"); // era 81: o mesmo que UNORM mais 2 na entrada e 2 na saída (no swapchain real o repouso é PRESENT_SRC e entra mais uma)
        assert_eq!(srgb.image_barriers, 40, "{srgb:?}");
        assert_eq!(srgb.global_barriers, 0, "{srgb:?}");
        assert_eq!(allocated, 10, "uma cópia por etapa e uma imagem de trabalho para todas");
        // Sozinho, o efeito traz e devolve.
        let (alone, allocated) = counts_of(&gpu, &[step], vk::Format::R8G8B8A8_SRGB, None);
        assert_eq!((alone.copies, alone.barrier_calls, allocated), (3, 9, 2), "{alone:?}");

        // Ligar o perfil por passe só acrescenta carimbos: cópias e barreiras não mudam (o custo de
        // medir é o carimbo, não trabalho novo sobre o frame).
        std::env::set_var("LINUX_RESHADE_PROFILE_PASSES", "1");
        let (profiled, _) = counts_of(&gpu, &nine, FORMAT, None);
        std::env::remove_var("LINUX_RESHADE_PROFILE_PASSES");
        assert_eq!(profiled.copies, unorm.copies);
        assert_eq!(profiled.barrier_calls, unorm.barrier_calls);
        assert_eq!(profiled.image_barriers, unorm.image_barriers);
        assert!(profiled.timestamps > 0, "{profiled:?}");
    }
}

#[test]
fn a_depth_step_counts_its_layout_transitions() {
    let gpu = gpu_or_skip!();
    let depth_fx = bundle("Depth");
    let step = Step::named(&depth_fx, "Depth").unwrap();
    unsafe {
        let depth = depth_image(&gpu, W, H, 0.5);
        // A imagem do jogo, no layout de anexo: entra em leitura e volta (2 transições largas).
        let live = DepthInput { image: depth.image, format: DEPTH_FORMAT, layout: vk::ImageLayout::DEPTH_STENCIL_ATTACHMENT_OPTIMAL, extent: vk::Extent2D { width: W, height: H }, linear_filter: false };
        let (counts, _) = counts_of(&gpu, &[step], FORMAT, Some(live));
        assert_eq!(counts.copies, 0, "{counts:?}");
        assert_eq!(counts.barrier_calls, 5, "{counts:?}"); // global + depth entra/sai + frame entra/sai
        assert_eq!(counts.global_barriers, 0, "{counts:?}");
        // A foto da layer já está no layout de leitura: as transições de depth são do layout para ele mesmo.
        let foto = DepthInput { layout: vk::ImageLayout::DEPTH_STENCIL_READ_ONLY_OPTIMAL, ..live };
        let (counts, _) = counts_of(&gpu, &[step], FORMAT, Some(foto));
        assert_eq!(counts.barrier_calls, 3, "{counts:?}"); // era 5: as duas transições same-layout da foto saíram
        assert_eq!(counts.global_barriers, 0, "{counts:?}");
        gpu.device.destroy_image(depth.image, None);
        gpu.device.free_memory(depth.memory, None);
    }
}

/// Custo de CPU das peças do present que o postfx controla (não roda na suíte):
/// `cargo test -p postfx --test counts -- --ignored --nocapture cpu_do_present`.
/// Número desta VM, para antes/depois da mesma máquina — não é o custo no jogo.
#[test]
#[ignore = "benchmark manual de CPU do present"]
fn cpu_do_present_benchmark() {
    let gpu = gpu_or_skip!();
    let timer = bundle("Timer");
    let step = Step::named(&timer, "Timer").unwrap();
    unsafe {
        let targets = gpu.targets(1, input);
        let images: &'static [vk::Image] = Box::leak(targets.images.clone().into_boxed_slice());
        let target = Target { images, format: FORMAT, extent: vk::Extent2D { width: W, height: H }, rest_layout: REST, queue_family: gpu.family, init_command_buffer: None, depth: None };
        let mut chain = Chain::new(&gpu.device, &gpu.memory, &[step; 9], &target, gpu.queue).expect("criar a cadeia");
        let plan = [7u8; 256];
        let frame = postfx::effect::FrameInfo { time_ms: 1000.0, frame_time_ms: 16.7, frame_count: 60, ..Default::default() };
        let n = 100_000u32;
        let started = std::time::Instant::now();
        let mut sink = 0usize;
        for i in 0..n {
            for s in 0..9 {
                chain.write_uniforms(s, 0, 0, &plan);
            }
            chain.update_sources(0, &postfx::effect::FrameInfo { frame_count: i, ..frame });
            sink += chain.command_buffers(0).len();
        }
        let ns = started.elapsed().as_nanos() / u128::from(n);
        println!("cpu_do_present: {ns} ns/quadro (9 etapas Timer, uniforms do plano + sources + command_buffers; sink={sink})");
        // Regravar os command buffers, que a layer faz a cada quadro (o driver de software não diz quanto custa no da NVIDIA).
        let started = std::time::Instant::now();
        for _ in 0..n {
            chain.record_next(&gpu.device, 0).expect("gravar o próximo quadro");
        }
        println!("cpu_do_present: {} ns/quadro para regravar as 9 etapas", started.elapsed().as_nanos() / u128::from(n));
        chain.destroy(&gpu.device);
        gpu.destroy_targets(targets);
    }
}

/// Só a variante lida é copiada e alocada: leitura sRGB não copia a UNORM, e efeito que não amostra
/// `COLOR` não mantém cópia nenhuma.
#[test]
fn only_the_copy_variant_a_pass_reads_is_made() {
    let gpu = gpu_or_skip!();
    unsafe {
        // Invert com o sampler sRGB: antes copiava UNORM+sRGB (2 cópias, 2 imagens); agora só a sRGB.
        let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/Invert");
        let dst = std::env::temp_dir().join(format!("counts-srgb-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dst);
        std::fs::create_dir_all(&dst).unwrap();
        for entry in std::fs::read_dir(&src).unwrap().flatten() {
            std::fs::copy(entry.path(), dst.join(entry.file_name())).unwrap();
        }
        let manifest = std::fs::read_to_string(dst.join("manifest.json")).unwrap().replace("\"srgb\":false", "\"srgb\":true");
        std::fs::write(dst.join("manifest.json"), manifest).unwrap();
        let srgb_read = Bundle::load(&dst).unwrap();
        let _ = std::fs::remove_dir_all(&dst);
        let (counts, allocated) = counts_of(&gpu, &[Step::named(&srgb_read, "Invert").unwrap()], FORMAT, None);
        assert_eq!(counts.copies, 1, "{counts:?}");
        assert_eq!(allocated, 1, "só a cópia sRGB");

        let timer = bundle("Timer");
        let (counts, allocated) = counts_of(&gpu, &[Step::named(&timer, "Timer").unwrap()], FORMAT, None);
        assert_eq!(counts.copies, 0, "{counts:?}");
        assert_eq!(allocated, 0, "sem amostrar COLOR, sem cópia alocada");
    }
}

/// Mipmaps: 4 níveis = 3 blits e barreiras agrupadas/estreitas (nenhuma global além da do efeito).
#[test]
fn mip_generation_counts_blits_without_global_barriers() {
    let gpu = gpu_or_skip!();
    let mip = bundle("Mip");
    unsafe {
        let (counts, _) = counts_of(&gpu, &[Step::named(&mip, "Mip").unwrap()], FORMAT, None);
        assert_eq!(counts.blits, 3, "{counts:?}");
        assert_eq!(counts.global_barriers, 0, "{counts:?}");
    }
}

/// Sem consumidor de mipmap (`max_lod = 0` no sampler da textura), a cadeia de mips não é gerada.
#[test]
fn mips_are_not_generated_without_a_consumer() {
    let gpu = gpu_or_skip!();
    unsafe {
        let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/Mip");
        let dst = std::env::temp_dir().join(format!("counts-mip-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dst);
        std::fs::create_dir_all(&dst).unwrap();
        for entry in std::fs::read_dir(&src).unwrap().flatten() {
            std::fs::copy(entry.path(), dst.join(entry.file_name())).unwrap();
        }
        // O segundo sampler é o da textura com mipmaps: max_lod 0 = só o nível 0 é lido.
        let manifest = std::fs::read_to_string(dst.join("manifest.json")).unwrap();
        let at = manifest.rfind("\"max_lod\":3.40282347e+38").unwrap();
        let manifest = format!("{}\"max_lod\":0{}", &manifest[..at], &manifest[at + "\"max_lod\":3.40282347e+38".len()..]);
        std::fs::write(dst.join("manifest.json"), manifest).unwrap();
        let bundle = Bundle::load(&dst).unwrap();
        let _ = std::fs::remove_dir_all(&dst);
        let (counts, _) = counts_of(&gpu, &[Step::named(&bundle, "Mip").unwrap()], FORMAT, None);
        assert_eq!(counts.blits, 0, "{counts:?}");
    }
}
