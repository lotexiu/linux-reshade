//! A cadeia: dois efeitos em ordem trocada dão imagens diferentes, e cada uma bate com o cálculo na CPU.

mod common;

use ash::vk;
use common::*;
use fx_bundle::Bundle;
use postfx::effect::Target;
use postfx::{build_missing, Chain, Error, Step};
use std::path::Path;

fn bundle(name: &str) -> Bundle {
    Bundle::load(&Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data").join(name)).expect("carregar o bundle de teste")
}

fn target(images: &[vk::Image], gpu: &Gpu) -> Target<'static> {
    let images: &'static [vk::Image] = Box::leak(images.to_vec().into_boxed_slice());
    Target { images, format: FORMAT, extent: vk::Extent2D { width: W, height: H }, rest_layout: REST, queue_family: gpu.family, init_command_buffer: None, depth: None }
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

fn sepia(c: [u8; 4]) -> [u8; 4] {
    let (r, g, b) = (c[0] as f32 / 255.0, c[1] as f32 / 255.0, c[2] as f32 / 255.0);
    let gray = 0.299 * r + 0.587 * g + 0.114 * b;
    let to8 = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
    [to8(gray * 1.2), to8(gray), to8(gray * 0.8), c[3]]
}

fn invert(c: [u8; 4]) -> [u8; 4] {
    [255 - c[0], 255 - c[1], 255 - c[2], c[3]]
}

/// Roda a cadeia sobre a imagem 0 e devolve os pixels.
unsafe fn run(gpu: &Gpu, steps: &[Step<'_>]) -> Vec<[u8; 4]> {
    unsafe {
        let targets = gpu.targets(1, input);
        let mut chain = Chain::new(&gpu.device, &gpu.memory, steps, &target(&targets.images, gpu), gpu.queue).expect("criar a cadeia");
        assert_eq!(chain.len(), steps.len());
        gpu.submit_all(&chain.command_buffers(0));
        let pixels = gpu.read(targets.images[0]);
        chain.destroy(&gpu.device);
        chain.destroy(&gpu.device); // idempotente
        gpu.destroy_targets(targets);
        pixels
    }
}

#[test]
fn swapping_the_order_changes_the_image() {
    let gpu = gpu_or_skip!();
    let (sepia_fx, invert_fx) = (bundle("Sepia"), bundle("Invert"));
    unsafe {
        let a = run(&gpu, &[Step::named(&sepia_fx, "Sepia").unwrap(), Step::named(&invert_fx, "Invert").unwrap()]);
        let b = run(&gpu, &[Step::named(&invert_fx, "Invert").unwrap(), Step::named(&sepia_fx, "Sepia").unwrap()]);
        assert_ne!(a, b, "a ordem tem de importar");
        for (n, (got_a, got_b)) in a.iter().zip(&b).enumerate() {
            let s = input(n as u32 % W, n as u32 / W);
            assert_pixel(*got_a, invert(sepia(s)), 3, &format!("sépia e depois inverter, pixel {n}"));
            assert_pixel(*got_b, sepia(invert(s)), 3, &format!("inverter e depois sépia, pixel {n}"));
        }
    }
}

#[test]
fn the_same_effect_twice_composes() {
    let gpu = gpu_or_skip!();
    let invert_fx = bundle("Invert");
    unsafe {
        let step = Step::named(&invert_fx, "Invert").unwrap();
        let twice = run(&gpu, &[step, step]);
        for (n, got) in twice.iter().enumerate() {
            assert_pixel(*got, input(n as u32 % W, n as u32 / W), 1, &format!("inverter duas vezes devolve o original, pixel {n}"));
        }
        let once = run(&gpu, &[step]);
        assert_ne!(once, twice);
    }
}

/// Gravar os comandos de cada quadro depois do envio anterior (o que a layer faz: ver `Effect::record_next`) dá a mesma imagem que reenviar
/// os da criação, quadro após quadro, em todos os caminhos de gravação: um passe, textura intermediária, uniforms, mipmaps, compute, textura
/// que guarda o quadro anterior e alvo sRGB. Com a validation layer ligada também confere o reuso do pool e que nenhum buffer de um envio só
/// é enviado duas vezes.
#[test]
fn recording_again_every_frame_gives_the_same_images_as_the_first_recording() {
    let gpu = gpu_or_skip!();
    for format in [FORMAT, vk::Format::R8G8B8A8_SRGB] {
        for name in ["Invert", "Sepia", "TwoPass", "Mip", "Compute", "Volume", "Ipc", "Ipc2", "Discard"] {
            let (fx, invert_fx) = (bundle(name), bundle("Invert"));
            let steps = [Step { bundle: &fx, technique: 0 }, Step::named(&invert_fx, "Invert").unwrap()];
            let frames = |again: bool| unsafe {
                let targets = gpu.targets_in(format, 2, input);
                let mut chain = Chain::new(&gpu.device, &gpu.memory, &steps, &Target { format, ..target(&targets.images, &gpu) }, gpu.queue).expect("criar a cadeia");
                let mut out = Vec::new();
                for frame in 0..6 {
                    let index = frame % 2;
                    chain.ensure_recorded(&gpu.device, index).expect("a gravação de antes valeu");
                    let sent = chain.command_buffers(index);
                    gpu.submit_all(&sent);
                    if again {
                        chain.record_next(&gpu.device, index).expect("gravar o próximo quadro");
                        assert!(chain.command_buffers(index).iter().zip(&sent).all(|(next, sent)| next != sent), "o buffer enviado não volta no envio seguinte");
                    }
                    out.push(gpu.read(targets.images[index]));
                }
                chain.destroy(&gpu.device);
                gpu.destroy_targets(targets);
                out
            };
            assert_eq!(frames(false), frames(true), "{name} em {format:?}");
        }
    }
}

#[test]
fn an_empty_chain_leaves_the_image_alone() {
    let gpu = gpu_or_skip!();
    unsafe {
        let pixels = run(&gpu, &[]);
        for (n, got) in pixels.iter().enumerate() {
            assert_pixel(*got, input(n as u32 % W, n as u32 / W), 0, &format!("pixel {n}"));
        }
    }
}

#[test]
fn a_failing_step_is_named_and_nothing_leaks() {
    let gpu = gpu_or_skip!();
    let invert_fx = bundle("Invert");
    unsafe {
        let targets = gpu.targets(1, input);
        let steps = [Step { bundle: &invert_fx, technique: 0 }, Step { bundle: &invert_fx, technique: 9 }];
        match Chain::new(&gpu.device, &gpu.memory, &steps, &target(&targets.images, &gpu), gpu.queue) {
            Err(Error::Invalid(why)) => assert!(why.starts_with("step 1:"), "{why}"),
            other => panic!("esperava Invalid na etapa 1, veio {:?}", other.map(|_| ())),
        }
        gpu.destroy_targets(targets);
    }
}

#[test]
fn techniques_are_found_by_name() {
    let invert_fx = bundle("Invert");
    assert_eq!(postfx::chain::technique_index(&invert_fx, "Invert"), Some(0));
    assert!(Step::named(&invert_fx, "Nao existe").is_none());
}

/// Um bundle de teste que pede mipmaps na textura do frame, o que o runtime ainda não faz.
fn mipmap_bundle() -> Bundle {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/Invert");
    // Dois testes montam este bundle, e o cargo os roda ao mesmo tempo: cada chamada precisa da sua pasta.
    static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let dst = std::env::temp_dir().join(format!("chain-mip-{}-{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dst);
    std::fs::create_dir_all(&dst).unwrap();
    for entry in std::fs::read_dir(&src).unwrap().flatten() {
        std::fs::copy(entry.path(), dst.join(entry.file_name())).unwrap();
    }
    let manifest = std::fs::read_to_string(dst.join("manifest.json")).unwrap().replace("\"levels\":1", "\"levels\":4");
    std::fs::write(dst.join("manifest.json"), manifest).unwrap();
    let bundle = Bundle::load(&dst).unwrap();
    let _ = std::fs::remove_dir_all(&dst);
    bundle
}

#[test]
fn a_lenient_chain_skips_what_the_runtime_cannot_do_and_keeps_the_rest() {
    let gpu = gpu_or_skip!();
    let (sepia_fx, invert_fx, mip_fx) = (bundle("Sepia"), bundle("Invert"), mipmap_bundle());
    unsafe {
        let targets = gpu.targets(1, input);
        let steps = [
            Step::named(&invert_fx, "Invert").unwrap(),
            Step { bundle: &mip_fx, technique: 0 },
            Step::named(&sepia_fx, "Sepia").unwrap(),
        ];
        // A cadeia estrita recusa o conjunto; a leniente pula só a etapa 1.
        assert!(matches!(Chain::new(&gpu.device, &gpu.memory, &steps, &target(&targets.images, &gpu), gpu.queue), Err(Error::Unsupported(_))));
        let (mut chain, skipped) = Chain::new_lenient(&gpu.device, &gpu.memory, &steps, &target(&targets.images, &gpu), gpu.queue).unwrap();
        assert_eq!(skipped.len(), 1);
        assert_eq!(skipped[0].step, 1);
        assert!(skipped[0].why.contains("mipmaps"), "{}", skipped[0].why);
        assert_eq!((chain.len(), chain.origin(0), chain.origin(1)), (2, Some(0), Some(2)));

        gpu.submit_all(&chain.command_buffers(0));
        for (n, got) in gpu.read(targets.images[0]).into_iter().enumerate() {
            let s = input(n as u32 % W, n as u32 / W);
            assert_pixel(got, sepia(invert(s)), 3, &format!("inverter e depois sépia, pixel {n}"));
        }
        chain.destroy(&gpu.device);
        gpu.destroy_targets(targets);
    }
}

#[test]
fn two_effects_share_a_texture_with_the_same_name_and_properties() {
    let gpu = gpu_or_skip!();
    let (producer, consumer) = (bundle("ShareProducer"), bundle("ShareConsumer"));
    unsafe {
        let targets = gpu.targets(1, input);
        let steps = [Step { bundle: &producer, technique: 0 }, Step { bundle: &consumer, technique: 0 }];
        // `new_lenient` é o que a layer usa: também compartilha.
        let (mut chain, skipped) = Chain::new_lenient(&gpu.device, &gpu.memory, &steps, &target(&targets.images, &gpu), gpu.queue).expect("criar a cadeia");
        assert!(skipped.is_empty());
        gpu.submit_all(&chain.command_buffers(0));
        // O produtor escreve (0,25; 0,5; 0,75) na textura e o consumidor, que só a declara, a desenha no frame.
        for (n, got) in gpu.read(targets.images[0]).into_iter().enumerate() {
            assert_pixel(got, [64, 128, 191, 255], 1, &format!("pixel {n}"));
        }
        chain.destroy(&gpu.device);
        gpu.destroy_targets(targets);
    }
}

#[test]
fn a_chain_built_without_a_queue_finishes_its_texture_setup_later() {
    let gpu = gpu_or_skip!();
    let (producer, consumer) = (bundle("ShareProducer"), bundle("ShareConsumer"));
    unsafe {
        let targets = gpu.targets(1, input);
        let steps = [Step { bundle: &producer, technique: 0 }, Step { bundle: &consumer, technique: 0 }];
        // Criada "noutra thread": sem fila. A inicialização das texturas fica pendente e termina na thread da fila.
        let (mut chain, skipped) = Chain::new_lenient_with(&gpu.device, &gpu.memory, &steps, &target(&targets.images, &gpu), None).expect("criar a cadeia");
        assert!(skipped.is_empty());
        chain.finish_init(&gpu.device, gpu.queue).expect("terminar a inicialização");
        chain.finish_init(&gpu.device, gpu.queue).expect("idempotente");
        gpu.submit_all(&chain.command_buffers(0));
        for (n, got) in gpu.read(targets.images[0]).into_iter().enumerate() {
            assert_pixel(got, [64, 128, 191, 255], 1, &format!("pixel {n}"));
        }
        chain.destroy(&gpu.device);
        gpu.destroy_targets(targets);
    }
}

/// Num alvo sRGB as etapas trabalham todas na mesma imagem UNORM, que só a primeira enche e só a última devolve. Os bytes que saem têm de
/// ser os mesmos da cadeia num alvo UNORM, com qualquer caminho de gravação nas pontas e no meio: um passe, textura intermediária, mipmaps,
/// compute, textura que guarda o quadro anterior, `discard` com escrita sRGB e efeito que não lê o quadro.
#[test]
fn an_srgb_chain_gives_the_same_bytes_as_a_unorm_one() {
    let gpu = gpu_or_skip!();
    let names = ["Invert", "Sepia", "TwoPass", "Mip", "Compute", "Volume", "Ipc", "Discard", "Timer"];
    let bundles: Vec<Bundle> = names.iter().map(|n| bundle(n)).collect();
    let frames = |steps: &[Step<'_>], format: vk::Format| unsafe {
        let targets = gpu.targets_in(format, 2, input);
        let mut chain = Chain::new(&gpu.device, &gpu.memory, steps, &Target { format, ..target(&targets.images, &gpu) }, gpu.queue).expect("criar a cadeia");
        let out: Vec<_> = (0..4)
            .map(|frame| {
                gpu.submit_all(&chain.command_buffers(frame % 2));
                chain.record_next(&gpu.device, frame % 2).expect("gravar o próximo quadro");
                gpu.read(targets.images[frame % 2])
            })
            .collect();
        chain.destroy(&gpu.device);
        gpu.destroy_targets(targets);
        out
    };
    for shift in 0..bundles.len() {
        // Cada efeito passa uma vez pela primeira posição, pelo meio e pela última.
        let steps: Vec<Step<'_>> = (0..3).map(|n| Step { bundle: &bundles[(shift + n) % bundles.len()], technique: 0 }).collect();
        let who: Vec<&str> = (0..3).map(|n| names[(shift + n) % names.len()]).collect();
        assert_eq!(frames(&steps, FORMAT), frames(&steps, vk::Format::R8G8B8A8_SRGB), "{who:?}");
    }
}

/// Uma etapa que o runtime pula não pode levar com ela a entrada ou a saída do quadro: a vizinha assume.
#[test]
fn a_skipped_first_or_last_step_leaves_the_srgb_frame_right() {
    let gpu = gpu_or_skip!();
    let (sepia_fx, invert_fx, mip_fx) = (bundle("Sepia"), bundle("Invert"), mipmap_bundle());
    let format = vk::Format::R8G8B8A8_SRGB;
    let (unsupported, inv, sep) = (Step { bundle: &mip_fx, technique: 0 }, Step::named(&invert_fx, "Invert").unwrap(), Step::named(&sepia_fx, "Sepia").unwrap());
    unsafe {
        for steps in [vec![unsupported, inv, sep], vec![inv, sep, unsupported], vec![unsupported, inv, sep, unsupported]] {
            let targets = gpu.targets_in(format, 1, input);
            let (mut chain, skipped) = Chain::new_lenient(&gpu.device, &gpu.memory, &steps, &Target { format, ..target(&targets.images, &gpu) }, gpu.queue).unwrap();
            assert_eq!((chain.len(), skipped.len()), (2, steps.len() - 2));
            assert_eq!(chain.frame_counts().copies, 4, "uma por etapa, a entrada e a saída");
            assert_eq!(chain.allocated_frame_images(), 3, "uma cópia por etapa e uma imagem de trabalho");
            gpu.submit_all(&chain.command_buffers(0));
            for (n, got) in gpu.read(targets.images[0]).into_iter().enumerate() {
                let s = input(n as u32 % W, n as u32 / W);
                assert_pixel(got, sepia(invert(s)), 3, &format!("inverter e depois sépia, pixel {n}"));
            }
            chain.destroy(&gpu.device);
            gpu.destroy_targets(targets);
        }
    }
}

/// Ligar, desligar e reordenar efeitos reaproveita os que já existem (`assemble_partial` na layer). Quem passa a ser a primeira ou a última
/// etapa, ou deixa de ser, assume o papel novo: a imagem sai igual à de uma cadeia criada do zero, e as cópias são as mesmas.
#[test]
fn reused_effects_take_their_new_place_in_the_chain() {
    let gpu = gpu_or_skip!();
    let (sepia_fx, invert_fx, two_fx) = (bundle("Sepia"), bundle("Invert"), bundle("TwoPass"));
    let (sep, inv, two) = (Step::named(&sepia_fx, "Sepia").unwrap(), Step::named(&invert_fx, "Invert").unwrap(), Step { bundle: &two_fx, technique: 0 });
    // As etapas novas e de que posição da cadeia antiga (sépia, inverter, sépia) vem cada uma (`None`: criada agora).
    type Case<'a> = (Vec<Step<'a>>, Vec<Option<usize>>);
    let cases: [Case<'_>; 6] = [
        (vec![inv, sep], vec![Some(1), Some(0)]),
        (vec![inv], vec![Some(1)]),
        (vec![sep, sep], vec![Some(0), Some(2)]),
        (vec![two, sep, inv, sep], vec![None, Some(0), Some(1), Some(2)]),
        (vec![sep, inv, sep, two], vec![Some(0), Some(1), Some(2), None]),
        (vec![two, inv, two], vec![None, Some(1), None]),
    ];
    for format in [FORMAT, vk::Format::R8G8B8A8_SRGB] {
        for (n, (steps, reuse)) in cases.iter().enumerate() {
            unsafe {
                let targets = gpu.targets_in(format, 2, input);
                let view = Target { format, ..target(&targets.images, &gpu) };
                let mut old = Chain::new(&gpu.device, &gpu.memory, &[sep, inv, sep], &view, gpu.queue).unwrap();
                for index in 0..2 {
                    gpu.submit_all(&old.command_buffers(index));
                    old.record_next(&gpu.device, index).unwrap();
                }
                let before = gpu.read(targets.images[0]);

                let mut parts = old.into_parts();
                assert!(parts.shared.merge_scan(steps));
                let flags: Vec<bool> = reuse.iter().map(Option::is_some).collect();
                let (mut built, skipped) = build_missing(&gpu.device, &gpu.memory, steps, &flags, &view, &mut parts.shared).unwrap();
                assert!(skipped.is_empty());
                let effects = reuse.iter().enumerate().map(|(k, from)| from.map_or_else(|| built[k].take(), |i| parts.effects[i].take()).unwrap()).collect();
                for effect in parts.effects.iter_mut().flatten() {
                    effect.destroy(&gpu.device);
                }
                let mut chain = Chain::from_parts(&gpu.device, effects, parts.shared, (0..steps.len()).collect());
                chain.finish_init(&gpu.device, gpu.queue).unwrap();

                // Do zero, partindo da imagem que a cadeia antiga deixou.
                let again = gpu.targets_in(format, 2, |x, y| before[(y * W + x) as usize]);
                let mut fresh = Chain::new(&gpu.device, &gpu.memory, steps, &Target { format, ..target(&again.images, &gpu) }, gpu.queue).unwrap();
                assert_eq!(chain.frame_counts(), fresh.frame_counts(), "caso {n} em {format:?}");
                assert_eq!(chain.allocated_frame_images(), fresh.allocated_frame_images(), "caso {n} em {format:?}");
                for frame in 0..4 {
                    let index = frame % 2;
                    chain.ensure_recorded(&gpu.device, index).unwrap();
                    for chain in [&mut chain, &mut fresh] {
                        gpu.submit_all(&chain.command_buffers(index));
                        chain.record_next(&gpu.device, index).unwrap();
                    }
                    assert_eq!(gpu.read(targets.images[index]), gpu.read(again.images[index]), "caso {n}, quadro {frame}, em {format:?}");
                }
                chain.destroy(&gpu.device);
                fresh.destroy(&gpu.device);
                gpu.destroy_targets(targets);
                gpu.destroy_targets(again);
            }
        }
    }
}
