//! Testes com o bundle real gerado pelo fx2spv (`tests/data/Sepia`, de `effects/Sepia.fx`) e com
//! variações inválidas dele. Para regenerar o golden: `scripts/dev.sh fx-golden`.

use fx_bundle::manifest::{Scalar, Stage, Value};
use fx_bundle::{Bundle, Error, Manifest};
use serde_json::{Value as Json, json};
use std::fs;
use std::path::{Path, PathBuf};

fn golden() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/Sepia")
}

fn golden_json() -> Json {
    serde_json::from_str(&fs::read_to_string(golden().join("manifest.json")).unwrap()).unwrap()
}

/// Aplica `edit` ao manifesto do golden e devolve o resultado de parse + validação.
fn mutated(edit: impl FnOnce(&mut Json)) -> Result<Manifest, Error> {
    let mut v = golden_json();
    edit(&mut v);
    let m = Manifest::parse(&v.to_string())?;
    m.validate()?;
    Ok(m)
}

#[test]
fn loads_the_golden_bundle() {
    let bundle = Bundle::load(&golden()).expect("carregar");
    let m = &bundle.manifest;
    assert_eq!((m.target.width, m.target.height), (500, 500));
    assert_eq!(m.spirv_version, "1.0");

    assert_eq!(m.techniques.len(), 1);
    assert_eq!(m.techniques[0].name, "Sepia");
    let pass = &m.techniques[0].passes[0];
    assert_eq!(pass.vertex_entry, "E__VS_Fullscreen");
    assert_eq!(pass.pixel_entry, "E__PS_Sepia");
    assert_eq!((pass.samplers[0].sampler, pass.samplers[0].binding), (0, 0));
    assert!(pass.render_targets.is_empty(), "escreve direto no frame do jogo");

    // O uniform da interface: nome, deslocamento e as anotações que a UI usa.
    let strength = &m.uniforms[0];
    assert_eq!(strength.name, "Strength");
    assert_eq!((strength.offset, strength.size), (0, 4));
    assert_eq!(strength.default, Some(Value::Scalar(Scalar::Number(1.0))));
    assert_eq!(strength.annotations["ui_type"], Value::Scalar(Scalar::Text("slider".into())));
    assert_eq!(strength.annotations["ui_max"], Value::Scalar(Scalar::Number(1.0)));

    // Textura com a semântica COLOR e o sampler que a lê.
    assert_eq!(m.textures[0].semantic.as_deref(), Some("COLOR"));
    assert_eq!(m.samplers[0].texture, m.textures[0].unique_name);

    for e in &m.entry_points {
        assert!(bundle.shader(&e.name).is_some_and(|w| w[0] == 0x0723_0203), "SPIR-V de {}", e.name);
    }
    assert_eq!(m.entry_points.iter().filter(|e| e.stage == Stage::Pixel).count(), 1);
}

#[test]
fn bundle_id_is_stable_and_tracks_the_manifest() {
    let a = Bundle::load(&golden()).unwrap().id;
    assert_eq!(a, Bundle::load(&golden()).unwrap().id, "o id é determinístico");

    // Qualquer mudança no manifesto (aqui, a resolução) muda o id.
    let copy = scratch("id");
    let mut manifest = golden_json();
    manifest["target"]["width"] = json!(1234);
    fs::write(copy.join("manifest.json"), manifest.to_string()).unwrap();
    assert_ne!(a, Bundle::load(&copy).unwrap().id);
}

#[test]
fn bundle_id_notices_a_change_that_only_touches_a_shader() {
    // Recompilar um efeito com o corpo de um shader diferente deixa o manifesto igual; o id tem de mudar.
    let a = Bundle::load(&golden()).unwrap().id;
    let copy = scratch("shader-id");
    let spv = copy.join("E__PS_Sepia.spv");
    let mut bytes = fs::read(&spv).unwrap();
    let last = bytes.len() - 1;
    bytes[last] ^= 0x01; // altera o conteúdo sem estragar o cabeçalho (o magic number continua válido)
    fs::write(&spv, &bytes).unwrap();
    assert_ne!(a, Bundle::load(&copy).unwrap().id);
}

#[test]
fn ignores_unknown_fields() {
    assert!(mutated(|v| {
        v["campo_novo"] = json!({"a": 1});
        v["techniques"][0]["passes"][0]["outro_campo"] = json!(true);
    })
    .is_ok());
}

#[test]
fn accepts_a_declared_but_unused_depth_texture() {
    // É o caso do ReShade.fxh: declara DepthBufferTex : DEPTH, mas o efeito não a amostra.
    let m = mutated(|v| {
        let mut depth = v["textures"][0].clone();
        depth["name"] = json!("DepthBufferTex");
        depth["unique_name"] = json!("V__DepthBufferTex");
        depth["semantic"] = json!("DEPTH");
        v["textures"].as_array_mut().unwrap().push(depth);
    });
    assert!(m.is_ok(), "{m:?}");
}

#[test]
fn rejects_unknown_enum_values() {
    let r = mutated(|v| v["samplers"][0]["min_filter"] = json!("cubic"));
    assert!(matches!(r, Err(Error::Parse(_))), "{r:?}");
}

#[test]
fn rejects_what_v1_does_not_run() {
    // Amostrar DEPTH é válido no bundle (o runtime decide se há profundidade).
    assert!(mutated(|v| v["textures"][0]["semantic"] = json!("DEPTH")).is_ok());

    // Compute só existe a partir da versão 2 do formato.
    let compute = mutated(|v| v["techniques"][0]["passes"][0]["compute_entry"] = json!("CS"));
    assert!(matches!(compute, Err(Error::Invalid(_))), "{compute:?}");

    let texture_3d = mutated(|v| v["textures"][0]["type"] = json!("3d"));
    assert!(matches!(texture_3d, Err(Error::Unsupported(_))), "{texture_3d:?}");

    let future = mutated(|v| v["version"] = json!(3));
    assert!(matches!(future, Err(Error::Unsupported(_))), "{future:?}");

    let huge = mutated(|v| v["total_uniform_size"] = json!(1_000_000));
    assert!(matches!(huge, Err(Error::Unsupported(_))), "{huge:?}");
}

#[test]
fn rejects_inconsistent_references() {
    let cases: Vec<(&str, Box<dyn FnOnce(&mut Json)>)> = vec![
        ("formato errado", Box::new(|v| v["format"] = json!("outra-coisa"))),
        ("entry point inexistente", Box::new(|v| v["techniques"][0]["passes"][0]["pixel_entry"] = json!("nada"))),
        ("estágio trocado", Box::new(|v| v["techniques"][0]["passes"][0]["pixel_entry"] = json!("E__VS_Fullscreen"))),
        ("sampler inexistente no passe", Box::new(|v| v["techniques"][0]["passes"][0]["samplers"][0]["sampler"] = json!(7))),
        ("textura inexistente no sampler", Box::new(|v| v["samplers"][0]["texture"] = json!("nada"))),
        ("uniform fora do buffer", Box::new(|v| v["uniforms"][0]["offset"] = json!(4096))),
        ("anexo que não é textura", Box::new(|v| v["techniques"][0]["passes"][0]["render_targets"] = json!(["nada"]))),
        ("anexo que não é alvo", Box::new(|v| v["techniques"][0]["passes"][0]["render_targets"] = json!([v["textures"][0]["unique_name"].clone()]))),
        ("sem técnicas", Box::new(|v| v["techniques"] = json!([]))),
        ("resolução zero", Box::new(|v| v["target"]["width"] = json!(0))),
    ];
    for (what, edit) in cases {
        let r = mutated(edit);
        assert!(matches!(r, Err(Error::Invalid(_)) | Err(Error::Parse(_))), "{what}: {r:?}");
    }
}

#[test]
fn rejects_file_names_that_escape_the_directory() {
    for bad in ["../x.spv", "/etc/passwd.spv", "a/b.spv", "..", "sem-extensao", ".oculto.spv", ""] {
        let r = mutated(|v| v["entry_points"][0]["file"] = json!(bad));
        assert!(matches!(r, Err(Error::Invalid(_))), "{bad:?}: {r:?}");
    }
}

/// Copia o golden para um diretório temporário para poder estragá-lo.
fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("fx-bundle-test-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    for entry in fs::read_dir(golden()).unwrap() {
        let entry = entry.unwrap();
        fs::copy(entry.path(), dir.join(entry.file_name())).unwrap();
    }
    dir
}

#[test]
fn rejects_broken_files_on_disk() {
    let missing = scratch("missing");
    fs::remove_file(missing.join("E__PS_Sepia.spv")).unwrap();
    assert!(matches!(Bundle::load(&missing), Err(Error::Io { .. })));

    let truncated = scratch("truncated");
    let spv = truncated.join("E__PS_Sepia.spv");
    let bytes = fs::read(&spv).unwrap();
    fs::write(&spv, &bytes[..bytes.len() - 3]).unwrap();
    assert!(matches!(Bundle::load(&truncated), Err(Error::Invalid(_))));

    let bad_magic = scratch("magic");
    let spv = bad_magic.join("E__VS_Fullscreen.spv");
    let mut bytes = fs::read(&spv).unwrap();
    bytes[0] ^= 0xFF;
    fs::write(&spv, &bytes).unwrap();
    assert!(matches!(Bundle::load(&bad_magic), Err(Error::Invalid(_))));

    let not_json = scratch("json");
    fs::write(not_json.join("manifest.json"), "isto não é json").unwrap();
    assert!(matches!(Bundle::load(&not_json), Err(Error::Parse(_))));

    assert!(matches!(Bundle::load(Path::new("/nao/existe")), Err(Error::Io { .. })));
}

/// Carrega todos os bundles que `scripts/dev.sh fx-test` gerou em `build/bundles` (efeitos próprios e
/// da comunidade). O leitor nunca pode falhar com `Parse` ou `Invalid` num bundle que o fx2spv gerou;
/// `Unsupported` é aceitável (por exemplo, efeitos que usam depth). Se não houver bundles, avisa e passa.
#[test]
fn reads_every_bundle_the_compiler_produced() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../build/bundles");
    let Ok(entries) = fs::read_dir(&dir) else {
        eprintln!("sem {}; rode scripts/dev.sh fx-test para exercitar este teste", dir.display());
        return;
    };
    let (mut loaded, mut unsupported) = (0, Vec::new());
    for entry in entries.flatten().filter(|e| e.path().join("manifest.json").is_file()) {
        let name = entry.file_name().to_string_lossy().into_owned();
        match Bundle::load(&entry.path()) {
            Ok(_) => loaded += 1,
            Err(Error::Unsupported(why)) => unsupported.push(format!("{name}: {why}")),
            Err(e) => panic!("{name}: o leitor recusou um bundle do próprio compilador: {e}"),
        }
    }
    eprintln!("{loaded} bundles carregados; {} não suportados na v1:", unsupported.len());
    for u in &unsupported {
        eprintln!("  {u}");
    }
}

#[test]
fn a_pass_with_zero_vertices_is_valid_and_draws_nothing() {
    // CShade e outros usam `VertexCount = 0` em técnicas que só existem para outras lerem seus uniforms.
    assert!(mutated(|v| v["techniques"][0]["passes"][0]["num_vertices"] = json!(0)).is_ok());
}

#[test]
fn rejects_counts_beyond_the_limits() {
    // Milhares de entry points/técnicas/passes/uniforms num manifesto pequeno: abuso, não efeito.
    let entries = mutated(|v| {
        let one = v["entry_points"][0].clone();
        v["entry_points"] = Json::Array((0..257).map(|i| { let mut e = one.clone(); e["name"] = json!(format!("E{i}")); e }).collect());
    });
    assert!(matches!(entries, Err(Error::Invalid(_))), "{entries:?}");
    let techniques = mutated(|v| {
        let one = v["techniques"][0].clone();
        v["techniques"] = Json::Array(vec![one; 65]);
    });
    assert!(matches!(techniques, Err(Error::Invalid(_))), "{techniques:?}");
    let passes = mutated(|v| {
        let one = v["techniques"][0]["passes"][0].clone();
        v["techniques"][0]["passes"] = Json::Array(vec![one; 257]);
    });
    assert!(matches!(passes, Err(Error::Invalid(_))), "{passes:?}");
    let uniforms = mutated(|v| {
        let one = v["uniforms"][0].clone();
        v["uniforms"] = Json::Array((0..1025).map(|i| { let mut u = one.clone(); u["unique_name"] = json!(format!("U{i}")); u }).collect());
    });
    assert!(matches!(uniforms, Err(Error::Invalid(_))), "{uniforms:?}");
    let samplers = mutated(|v| {
        let one = v["samplers"][0].clone();
        v["samplers"] = Json::Array(vec![one; 513]);
    });
    assert!(matches!(samplers, Err(Error::Invalid(_))), "{samplers:?}");
}

#[test]
fn rejects_a_duplicated_render_target_in_the_same_pass() {
    let r = mutated(|v| {
        let mut rt = v["textures"][0].clone();
        rt["name"] = json!("Alvo");
        rt["unique_name"] = json!("V__Alvo");
        rt["semantic"] = Json::Null;
        rt["render_target"] = json!(true);
        v["textures"].as_array_mut().unwrap().push(rt);
        v["techniques"][0]["passes"][0]["render_targets"] = json!(["V__Alvo", "V__Alvo"]);
        let blend = v["techniques"][0]["passes"][0]["blend"][0].clone();
        v["techniques"][0]["passes"][0]["blend"] = json!([blend.clone(), blend]);
    });
    assert!(matches!(r, Err(Error::Invalid(_))), "{r:?}");
}

#[test]
fn rejects_non_finite_sampler_lod() {
    // 1e300 cabe no f64 do JSON e vira inf no f32 do manifesto.
    for field in ["lod_bias", "min_lod", "max_lod"] {
        let r = mutated(|v| v["samplers"][0][field] = json!(1e300));
        assert!(matches!(r, Err(Error::Invalid(_))), "{field}: {r:?}");
    }
    // Os valores reais do ReShade (±FLT_MAX como "sem limite") continuam válidos.
    assert!(mutated(|v| {
        v["samplers"][0]["min_lod"] = json!(-3.4028235e38);
        v["samplers"][0]["max_lod"] = json!(3.4028235e38);
        v["samplers"][0]["lod_bias"] = json!(-0.5);
    }).is_ok());
}

#[test]
fn color_space_is_checked_instead_of_ignored() {
    assert!(mutated(|v| v["target"]["color_space"] = json!("srgb")).is_ok());
    assert!(mutated(|v| { v["target"].as_object_mut().unwrap().remove("color_space"); }).is_ok(), "bundle antigo sem o campo");
    let hdr = mutated(|v| v["target"]["color_space"] = json!("hdr10"));
    assert!(matches!(hdr, Err(Error::Unsupported(_))), "{hdr:?}");
}

#[test]
fn many_entry_points_sharing_one_spirv_file_load_once_and_still_work() {
    let copy = scratch("shared-spv");
    let mut manifest = golden_json();
    let pixel = manifest["entry_points"][1].clone();
    for i in 0..100 {
        let mut e = pixel.clone();
        e["name"] = json!(format!("E__Extra{i}"));
        manifest["entry_points"].as_array_mut().unwrap().push(e);
    }
    fs::write(copy.join("manifest.json"), manifest.to_string()).unwrap();
    let bundle = Bundle::load(&copy).unwrap();
    assert!(bundle.shader("E__Extra99").is_some_and(|w| w[0] == 0x0723_0203));
    assert_eq!(bundle.id, Bundle::load(&copy).unwrap().id, "id determinístico com arquivo compartilhado");
}

#[test]
fn total_spirv_beyond_the_limit_is_refused() {
    // Cinco arquivos distintos de 8 MiB (magic válido, resto zeros) passam do teto somado.
    let copy = scratch("total-spv");
    let mut manifest = golden_json();
    for i in 0..5 {
        let name = format!("big{i}.spv");
        let mut bytes = vec![0u8; 8 << 20];
        bytes[..4].copy_from_slice(&0x0723_0203u32.to_le_bytes());
        fs::write(copy.join(&name), &bytes).unwrap();
        manifest["entry_points"].as_array_mut().unwrap().push(json!({"name": format!("E__Big{i}"), "stage": "pixel", "file": name}));
    }
    fs::write(copy.join("manifest.json"), manifest.to_string()).unwrap();
    assert!(matches!(Bundle::load(&copy), Err(Error::Invalid(_))));
}
