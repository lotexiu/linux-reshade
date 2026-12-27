#[test]
fn depth_policy_is_merged_per_key_and_removed_when_empty() {
    use super::*;
    let dir = std::env::temp_dir().join(format!("lr-policy-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    assert!(depth_policy_in(&dir, "layer-1-2").is_empty());
    set_depth_policy_in(&dir, "layer-1-2", "split", Some("off")).unwrap();
    set_depth_policy_in(&dir, "layer-1-2", "copy", Some("on")).unwrap();
    assert_eq!(depth_policy_in(&dir, "layer-1-2"), [("split".to_string(), "off".to_string()), ("copy".to_string(), "on".to_string())]);
    set_depth_policy_in(&dir, "layer-1-2", "split", None).unwrap();
    assert_eq!(depth_policy_in(&dir, "layer-1-2"), [("copy".to_string(), "on".to_string())]);
    assert!(set_depth_policy_in(&dir, "layer-1-2", "bogus", Some("on")).is_err());
    set_depth_policy_in(&dir, "layer-1-2", "copy", None).unwrap();
    assert!(depth_policy_in(&dir, "layer-1-2").is_empty() && !dir.join("depth-policy-layer-1-2").exists());
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn the_depth_pick_text_round_trips_and_rejects_garbage() {
    use super::*;
    for pick in [DepthPick::Candidate(3), DepthPick::Pass(2), DepthPick::Clear(2)] {
        assert_eq!(DepthPick::parse(&pick.text().unwrap()), Some(pick));
    }
    assert_eq!(DepthPick::Auto.text(), None);
    for bad in ["", "pass", "pass:0", "pass:x", "outra:1", "candidate:-1"] {
        assert_eq!(DepthPick::parse(bad), None, "{bad:?}");
    }
}

#[test]
fn the_signature_and_the_full_choice_record_round_trip_and_migrate_the_old_candidate() {
    use super::*;
    let sig = DepthSignature { width: 1920, height: 1080, format: 129, samples: 4, usage: 32, mip_levels: 1, array_layers: 1, occurrence: 2 };
    assert_eq!(sig.text(), "sig1:1920x1080:f129:s4:u32:m1:l1#2");
    assert_eq!(DepthSignature::parse(&sig.text()), Some(sig));
    assert_eq!(DepthSignature::parse("sig1:1920x1080:f129:s4:u32:m1:l1").unwrap().occurrence, 1);
    for bad in ["sig2:1920x1080:f129:s4:u32:m1:l1#1", "sig1:0x1080:f129:s4:u32:m1:l1#1", "sig1:1920x1080:f129:s0:u32:m1:l1#1", "sig1:1920x1080:f129:s4:u32:m1:l1#0", "sig1:1920x1080:f129:s4:u32:m1", "sig1:1920x1080:f129:s4:u32:m1:l1:extra#1"] {
        assert_eq!(DepthSignature::parse(bad), None, "{bad:?}");
    }
    // Registro completo: candidata + ponto de captura + orientação.
    let record = DepthChoiceRecord { signature: Some(sig), capture: DepthCapture::Clear(2), reversed: Some(true), upside_down: Some(false), legacy_candidate: None };
    assert_eq!(record.text().as_deref(), Some("v1;sig=sig1:1920x1080:f129:s4:u32:m1:l1#2;capture=clear:2;reversed=yes;upside=no"));
    assert_eq!(DepthChoiceRecord::parse(&record.text().unwrap()), Some(record));
    // Formato antigo continua legível e migra sem perder ponto/orientação.
    let mut old = DepthChoiceRecord::parse("candidate:2").unwrap();
    assert_eq!(old.legacy_candidate, Some(2));
    assert!(!old.migrate_legacy(&[sig.base()]), "sem a 2ª candidata publicada, não migra nem perde");
    assert_eq!(old.text().as_deref(), Some("candidate:2"));
    assert!(old.migrate_legacy(&[sig.base(), sig]));
    assert_eq!((old.signature, old.legacy_candidate), (Some(sig), None));
    assert_eq!(DepthChoiceRecord::parse("pass:3").unwrap().capture, DepthCapture::Pass(3));
    assert_eq!(DepthChoiceRecord::parse("clear:1").unwrap().text().as_deref(), Some("clear:1"));
    assert_eq!(DepthChoiceRecord::parse("v1;sig=lixo"), None);
    assert_eq!(DepthChoiceRecord::parse("v1;desconhecido=1"), None);
    assert!(DepthChoiceRecord::default().is_auto() && DepthChoiceRecord::default().text().is_none());
}

#[test]
fn the_depth_diagnostic_is_json_and_human_and_survives_the_file() {
    use super::*;
    let dir = std::env::temp_dir().join(format!("lr-diag-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let sig = DepthSignature { width: 1920, height: 1080, format: 129, samples: 1, usage: 32, mip_levels: 1, array_layers: 1, occurrence: 1 };
    let diagnostic = DepthDiagnostic {
        game: "Jogo \"x\"".into(),
        frame: 42,
        capture: "clear:2".into(),
        since_frame: 10,
        state: "automatic".into(),
        margin_draws: 7,
        snapshot_age: Some(1),
        pre_transform: 1,
        submits: 100,
        candidates: vec![DepthStatus { width: 1920, height: 1080, format: 129, signature: Some(sig), chosen: true, ..Default::default() }],
        clears: vec![
            DepthClearStatus { kind: "load_clear".into(), depth: true, ..Default::default() },
            DepthClearStatus { draws_before: 40, splittable: true, kind: "attachments".into(), depth: true, counted: true, ..Default::default() },
        ],
        passes: vec![DepthPassStatus { draws: 40, load: "clear".into(), store: "store".into(), ..Default::default() }],
        transfers: vec!["blit flip_y=true".into()],
        shadow: Some(DepthShadow { candidate: Some(sig), candidate_state: "abstain".into(), candidate_margin_milli: 300, candidate_reason: "margin_below_adoption".into(), segment: "none".into(), segment_state: "abstain".into(), segment_reason: "candidate_abstain".into(), reversed_state: "abstain".into(), reversed_reason: "candidate_abstain".into(), upside_state: "abstain".into(), upside_reason: "candidate_abstain".into(), color_path: "fullscreen_opaque".into(), ..Default::default() }),
        shadow_scores: vec!["sig1:1920x1080:f129:s1:u32:m1:l1#1 score_milli=3200".into()],
    };
    let json = diagnostic.to_json();
    assert!(json.contains("\"version\":1") && json.contains("sig1:1920x1080:f129:s1:u32:m1:l1#1") && json.contains("\"snapshot_age\":1"), "{json}");
    assert!(diagnostic.to_human().contains("margin_draws=7"));
    // O número da lista é o que `depth pick clear N` aceita: a limpeza que a layer não conta fica sem.
    assert!(diagnostic.to_human().contains("clear -: load_clear") && diagnostic.to_human().contains("clear 1: attachments draws_before=40"), "{}", diagnostic.to_human());
    assert!(json.contains("{\"number\":null,\"draws_before\":0") && json.contains("{\"number\":1,\"draws_before\":40"), "{json}");
    assert!(json.contains("\"shadow\":{") && json.contains("margin_below_adoption") && json.contains("candidate_scores"), "{json}");
    assert!(diagnostic.to_human().contains("shadow: candidate=") && diagnostic.to_human().contains("shadow-score:"));
    write_depth_diagnostic_in(&dir, "layer-1", &diagnostic).unwrap();
    assert_eq!(read_depth_diagnostic_in(&dir, "layer-1").as_deref(), Some(json.as_str()));
    assert_eq!(read_depth_diagnostic_in(&dir, "../x"), None);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_depth_request_file_carries_signature_and_capture_together() {
    use super::*;
    let dir = std::env::temp_dir().join(format!("lr-request-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let sig = DepthSignature { width: 1280, height: 720, format: 126, samples: 1, usage: 32, mip_levels: 1, array_layers: 1, occurrence: 1 };
    let request = DepthRequest { signature: Some(sig), legacy_candidate: None, capture: DepthCapture::Clear(2) };
    set_depth_request_in(&dir, "layer-1", request).unwrap();
    assert_eq!(depth_request_in(&dir, "layer-1"), request);
    assert_eq!(depth_pick_in(&dir, "layer-1"), DepthPick::Signature(sig), "a visão antiga enxerga a assinatura");
    set_depth_request_in(&dir, "layer-1", DepthRequest::default()).unwrap();
    assert!(depth_request_in(&dir, "layer-1").is_auto());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_depth_pick_round_trips_through_its_file() {
    use super::*;
    let dir = std::env::temp_dir().join(format!("lr-pick-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    assert_eq!(depth_pick_in(&dir, "layer-1"), DepthPick::Auto);
    set_depth_pick_in(&dir, "layer-1", DepthPick::Candidate(2)).unwrap();
    assert_eq!(depth_pick_in(&dir, "layer-1"), DepthPick::Candidate(2));
    set_depth_pick_in(&dir, "layer-1", DepthPick::Pass(5)).unwrap();
    assert_eq!(depth_pick_in(&dir, "layer-1"), DepthPick::Pass(5));
    set_depth_pick_in(&dir, "layer-1", DepthPick::Auto).unwrap();
    assert_eq!(depth_pick_in(&dir, "layer-1"), DepthPick::Auto);
    assert_eq!(depth_pick_in(&dir, "../x"), DepthPick::Auto);
    let _ = fs::remove_dir_all(&dir);
}

use super::*;

fn temp_path(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("linux-reshade-test-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    dir.join("state")
}

#[test]
fn reader_sees_nothing_before_writer_exists() {
    let path = temp_path("absent");
    assert!(Reader::open_at(&path).unwrap().is_none());
}

#[test]
fn reader_follows_writer() {
    let path = temp_path("follow");
    let writer = Writer::create_at(&path).unwrap();
    let reader = Reader::open_at(&path).unwrap().expect("arquivo existe");
    assert!(reader.effects_enabled(), "o estado nasce com os efeitos ligados");
    writer.set_effects_enabled(false);
    assert!(!reader.effects_enabled());
    writer.set_effects_enabled(true);
    assert!(reader.effects_enabled());
    assert!(!writer.toggle_effects());
    assert!(!reader.effects_enabled());
    assert!(writer.toggle_effects());
    assert!(reader.effects_enabled());
}

#[test]
fn restarting_writer_keeps_state_and_existing_reader() {
    let path = temp_path("restart");
    let first = Writer::create_at(&path).unwrap();
    first.set_effects_enabled(true);
    let reader = Reader::open_at(&path).unwrap().unwrap();
    drop(first);
    let second = Writer::create_at(&path).unwrap();
    assert!(second.effects_enabled(), "estado preservado");
    second.set_effects_enabled(false);
    assert!(!reader.effects_enabled(), "o leitor antigo continua válido");
}

#[test]
fn params_travel_from_writer_to_reader_through_the_file() {
    let path = temp_path("params");
    let writer = Writer::create_at(&path).unwrap();
    let reader = Reader::open_at(&path).unwrap().unwrap();
    let mut out = [0u8; 8];
    assert_eq!(reader.read_params(9, &mut out), None, "nada publicado ainda");

    writer.publish_params(9, &[1, 2, 3, 4, 5, 6, 7, 8]).unwrap();
    assert_eq!(reader.read_params(9, &mut out), Some(8));
    assert_eq!(out, [1, 2, 3, 4, 5, 6, 7, 8]);
    assert_eq!(reader.read_params(10, &mut out), None, "outro efeito");
    assert_eq!(writer.published_bundle(), 9);

    // O escritor também lê o que publicou (é como o `lrctl set` altera só um valor).
    let mut again = [0u8; 8];
    assert_eq!(writer.read_params(9, &mut again), Some(8));
    assert_eq!(again, out);
}

#[test]
fn params_survive_a_writer_restart() {
    let path = temp_path("params-restart");
    let first = Writer::create_at(&path).unwrap();
    first.publish_params(3, &[7; 4]).unwrap();
    drop(first);
    let second = Writer::create_at(&path).unwrap();
    let mut out = [0u8; 4];
    assert_eq!(second.read_params(3, &mut out), Some(4));
    assert_eq!(out, [7; 4]);
}

#[test]
fn an_old_smaller_state_file_is_upgraded() {
    // Um arquivo de uma versão anterior (menor, só com o estado) deixado em /dev/shm.
    let path = temp_path("old");
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let mut old = Vec::new();
    for word in [MAGIC, 1u32, 0] {
        old.extend_from_slice(&word.to_ne_bytes());
    }
    fs::write(&path, &old).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    assert!(Reader::open_at(&path).unwrap().is_none(), "ainda pequeno demais para o layout novo");

    let writer = Writer::create_at(&path).unwrap();
    writer.publish_params(1, &[5; 4]).unwrap();
    let reader = Reader::open_at(&path).unwrap().expect("agora é do tamanho certo");
    assert!(reader.effects_enabled(), "o arquivo antigo é reinicializado");
    assert_eq!(reader.read_params(1, &mut [0u8; 4]), Some(4));
}

#[test]
fn the_selected_effect_travels_to_the_reader_and_can_be_cleared() {
    let path = temp_path("selection");
    let writer = Writer::create_at(&path).unwrap();
    let reader = Reader::open_at(&path).unwrap().unwrap();
    assert_eq!(reader.read_selection(), SelectionRead::Cleared, "nada escolhido ainda");

    let g0 = reader.selection_generation();
    writer.publish_selection("/jogos/efeitos/Sepia-1920x1080").unwrap();
    assert_eq!(reader.read_selection(), SelectionRead::Path("/jogos/efeitos/Sepia-1920x1080".into()));
    assert_eq!(writer.selection(), reader.read_selection());
    let g1 = reader.selection_generation();
    assert_ne!(g0, g1, "a geração muda ao publicar");
    assert_eq!(reader.selection_generation(), g1, "e não muda sozinha");

    writer.clear_selection();
    assert_eq!(reader.read_selection(), SelectionRead::Cleared);
    assert_ne!(reader.selection_generation(), g1, "limpar também é uma mudança");
}

#[test]
fn a_path_with_non_ascii_characters_and_the_size_limit() {
    let path = temp_path("selection-utf8");
    let writer = Writer::create_at(&path).unwrap();
    let reader = Reader::open_at(&path).unwrap().unwrap();
    writer.publish_selection("/home/são josé/efeitos/Sépia-1920x1080").unwrap();
    assert_eq!(reader.read_selection(), SelectionRead::Path("/home/são josé/efeitos/Sépia-1920x1080".into()));
    let huge = "a".repeat(MAX_SELECTION_BYTES + 1);
    assert!(writer.publish_selection(&huge).is_err());
    assert_eq!(
        reader.read_selection(),
        SelectionRead::Path("/home/são josé/efeitos/Sépia-1920x1080".into()),
        "a recusa não estraga a seleção anterior"
    );
}

#[test]
fn selection_and_params_are_independent() {
    let path = temp_path("independent");
    let writer = Writer::create_at(&path).unwrap();
    let reader = Reader::open_at(&path).unwrap().unwrap();
    writer.publish_params(7, &[1, 2, 3, 4]).unwrap();
    writer.publish_selection("/a").unwrap();
    writer.publish_params(7, &[5, 6, 7, 8]).unwrap();
    assert_eq!(reader.read_selection(), SelectionRead::Path("/a".into()));
    let mut out = [0u8; 4];
    assert_eq!(reader.read_params(7, &mut out), Some(4));
    assert_eq!(out, [5, 6, 7, 8]);
}

#[test]
fn rejects_uninitialized_file() {
    let path = temp_path("uninit");
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, vec![0u8; SIZE]).unwrap(); // tamanho certo, magic zerado
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    assert!(Reader::open_at(&path).unwrap().is_none());
}

#[test]
fn a_symlinked_state_file_is_refused_and_the_target_untouched() {
    let path = temp_path("symlink-state");
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let victim = path.parent().unwrap().join("victim");
    fs::write(&victim, [7u8; 17]).unwrap();
    std::os::unix::fs::symlink(&victim, &path).unwrap();
    assert!(Writer::create_at(&path).is_err(), "escritor não segue symlink");
    assert!(Reader::open_at(&path).is_err(), "leitor não segue symlink");
    assert_eq!(fs::read(&victim).unwrap(), [7u8; 17], "a vítima não foi estendida nem escrita");
}

#[test]
fn a_symlinked_state_dir_is_refused_and_the_target_untouched() {
    let base = temp_path("symlink-dir");
    let root = base.parent().unwrap().parent().unwrap().to_path_buf();
    let victim = root.join(format!("linux-reshade-test-{}-victim-dir", std::process::id()));
    let _ = fs::remove_dir_all(&victim);
    fs::create_dir_all(&victim).unwrap();
    fs::set_permissions(&victim, fs::Permissions::from_mode(0o755)).unwrap();
    std::os::unix::fs::symlink(&victim, base.parent().unwrap()).unwrap();
    assert!(Writer::create_at(&base).is_err(), "diretório symlink não é adotado");
    assert_eq!(fs::metadata(&victim).unwrap().mode() & 0o777, 0o755, "o alvo não virou 0700");
    assert_eq!(fs::read_dir(&victim).unwrap().count(), 0, "nada foi criado dentro do alvo");
}

#[test]
fn wide_permissions_are_tightened_by_the_writer_and_refused_by_the_reader() {
    let path = temp_path("perms");
    let writer = Writer::create_at(&path).unwrap();
    writer.publish_selection("/a").unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o666)).unwrap();
    assert!(Reader::open_at(&path).is_err(), "gravável por outros: o leitor não confia");
    let _writer = Writer::create_at(&path).unwrap();
    assert_eq!(fs::metadata(&path).unwrap().mode() & 0o777, 0o600, "o escritor aperta para 0600");
    assert!(Reader::open_at(&path).unwrap().is_some());
}

#[test]
fn a_non_regular_state_file_is_refused_without_blocking() {
    // /dev/null é o caso simples; um FIFO plantado cai na mesma conferência (e o O_NONBLOCK
    // impede o open de bloquear antes dela).
    assert!(Reader::open_at(std::path::Path::new("/dev/null")).is_err());
}

#[test]
fn marker_symlinks_do_not_truncate_the_target_and_control_reads_are_bounded() {
    let dir = std::env::temp_dir().join(format!("lr-markers-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let victim = dir.join("victim");
    fs::write(&victim, [7u8; 17]).unwrap();
    std::os::unix::fs::symlink(&victim, dir.join("overlay-Jogo")).unwrap();
    assert!(set_overlay_in(&dir, "Jogo", "Efeito", "uniform").is_err());
    std::os::unix::fs::symlink(&victim, dir.join("depth-pick-layer-1")).unwrap();
    assert!(set_depth_pick_in(&dir, "layer-1", DepthPick::Candidate(1)).is_err());
    assert_eq!(depth_pick_in(&dir, "layer-1"), DepthPick::Auto, "symlink não é lido");
    assert_eq!(fs::read(&victim).unwrap(), [7u8; 17], "a vítima não foi truncada");

    // Arquivo de controle enorme (ou infinito) não entra na leitura dentro do jogo.
    fs::remove_file(dir.join("depth-pick-layer-1")).unwrap();
    fs::write(dir.join("depth-pick-layer-1"), format!("candidate=1\n{}", "x".repeat(100_000))).unwrap();
    fs::set_permissions(dir.join("depth-pick-layer-1"), fs::Permissions::from_mode(0o600)).unwrap();
    assert_eq!(depth_pick_in(&dir, "layer-1"), DepthPick::Auto, "acima do limite: ignorado");
    assert_eq!(read_control_file(std::path::Path::new("/dev/zero"), 1024), None, "fonte infinita recusada sem travar");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn depth_policy_values_cannot_inject_other_keys() {
    let dir = std::env::temp_dir().join(format!("lr-policy-inject-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    assert!(set_depth_policy_in(&dir, "layer-1", "split", Some("on\ncopy=off")).is_err());
    assert!(set_depth_policy_in(&dir, "layer-1", "split", Some("talvez")).is_err());
    assert!(depth_policy_in(&dir, "layer-1").is_empty());
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn the_safe_pending_marker_names_the_layer_and_clears() {
    use super::*;
    let dir = std::env::temp_dir().join(format!("lr-safe-pending-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    assert_eq!(safe_pending_in(&dir, "Jogo"), None);
    set_safe_pending_in(&dir, "Jogo", Some("layer-123-4")).unwrap();
    assert_eq!(safe_pending_in(&dir, "Jogo").as_deref(), Some("layer-123-4"));
    set_safe_pending_in(&dir, "Jogo", None).unwrap();
    assert_eq!(safe_pending_in(&dir, "Jogo"), None);
    // Id de jogo que sairia da pasta de estado não cria arquivo nenhum.
    set_safe_pending_in(&dir, "../x", Some("layer-1")).unwrap();
    assert_eq!(safe_pending_in(&dir, "../x"), None);
    let _ = fs::remove_dir_all(&dir);
}
