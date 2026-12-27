//! Um "jogo" de mentira para ver o painel sem abrir um jogo: publica o estado que a layer publicaria, com profundidade, Proton detectado e
//! técnicas aplicadas, e o segura pelo tempo pedido. Uso: `fake_game <exe> <segundos> [auto|manual|experimental|semprofundidade] [Técnica@Efeito.fx...]`.
//! Rode com `LINUX_RESHADE_STATE_DIR` próprio, para não aparecer no painel de quem usa a máquina.

use ipc::{DepthClearStatus, DepthDiag, DepthShadow, DepthSignature, DepthStatus, LayerStatus, StatusWriter, TechniqueState, TechniqueStatus};

fn main() {
    if std::env::var_os("LINUX_RESHADE_STATE_DIR").is_none() {
        eprintln!("defina LINUX_RESHADE_STATE_DIR: sem ele o jogo de mentira apareceria no painel de verdade");
        std::process::exit(2);
    }
    let mut args = std::env::args().skip(1);
    let exe = args.next().unwrap_or_else(|| "Jogo".into());
    let seconds: u64 = args.next().and_then(|s| s.parse().ok()).unwrap_or(30);
    let mode = args.next().unwrap_or_else(|| "auto".into());
    let techniques = args.map(|name| TechniqueStatus { name, state: TechniqueState::Applied }).collect();
    let signature = DepthSignature { width: 1920, height: 1080, format: 129, samples: 1, usage: 39, mip_levels: 1, array_layers: 1, occurrence: 1 };
    let scene = DepthStatus {
        width: 1920, height: 1080, format: 129, samples: 1, draws: 425, vertices: 900_000, passes: 12, load: "clear".into(), store: "store".into(),
        reversed: Some(false), last_pass: 12, chosen: true, automatic: true, unusable: None, sampled: true, layout: 3, signature: Some(signature), ..Default::default()
    };
    let shadow_map = DepthStatus { width: 1120, height: 1120, draws: 10, passes: 1, chosen: false, automatic: false, unusable: Some("different aspect ratio than the screen".into()), signature: None, ..scene.clone() };
    let shadow = DepthShadow {
        candidate: Some(signature), candidate_state: "decided".into(), candidate_margin_milli: 4520, segment: "live".into(), segment_state: "decided".into(),
        reversed: Some(false), reversed_state: "decided".into(), upside_state: "abstain".into(), color_path: "fullscreen_opaque".into(), ..Default::default()
    };
    let experimental = mode == "experimental";
    let status = LayerStatus {
        exe,
        techniques,
        depth: if mode == "semprofundidade" { Vec::new() } else { vec![scene, shadow_map] },
        depth_diag: Some(DepthDiag {
            state: if mode == "manual" { "manual" } else { "automatic" }.into(), capture: "clear:2".into(), margin_draws: 425, snapshot_age: Some(0), shadow: Some(shadow), ..Default::default()
        }),
        depth_clears: vec![
            DepthClearStatus { draws_before: 0, splittable: true, counted: true, ..Default::default() },
            DepthClearStatus { draws_before: 425, splittable: true, counted: true, ..Default::default() },
        ],
        proton: Some(ipc::proton::Detection {
            kind: if experimental { ipc::proton::Kind::Experimental } else { ipc::proton::Kind::Ge },
            confidence: ipc::proton::Confidence::High,
            detail: String::new(),
            evidence: vec!["jogo de mentira".into()],
        }),
        ..LayerStatus::default()
    };
    let writer = StatusWriter::create().expect("não consegui criar o estado do jogo de mentira");
    writer.publish(&status).expect("não consegui publicar o estado");
    println!("{}", writer.id());
    std::thread::sleep(std::time::Duration::from_secs(seconds));
}
