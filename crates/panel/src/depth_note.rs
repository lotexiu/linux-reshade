//! O que dizer à pessoa sobre a profundidade do jogo escolhido: está sendo usada, o jogo precisa ser reaberto, ou ainda
//! não apareceu uma imagem de profundidade.

use control_core::layers::depth_format_name;
use ipc::LiveLayer;
use control_core::i18n::{fmt, tr};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DepthNote {
    pub text: String,
    /// Algo que a pessoa precisa fazer (reabrir o jogo, abrir uma cena 3D).
    pub attention: bool,
}

/// `uses_depth`: algum efeito ligado no preset lê a profundidade. `layer`: o jogo aberto, se está aberto.
pub fn note(uses_depth: bool, layer: Option<&LiveLayer>) -> Option<DepthNote> {
    let say = |text: String, attention: bool| Some(DepthNote { text, attention });
    let Some(layer) = layer else {
        return uses_depth.then(|| DepthNote { text: tr("This preset has depth effects: they apply from the next time the game opens.").into(), attention: false });
    };
    let chosen = layer.status.depth.iter().find(|d| d.chosen);
    match (chosen, uses_depth) {
        (Some(d), true) if d.sampled && d.layout != 0 => say(in_use(layer, d), false),
        // A imagem original não pode ser amostrada (ou o layout ainda não se sabe), mas os efeitos já estão rodando: a layer entrega uma cópia da
        // profundidade (modo cópia), que não depende disso. Avisar para reabrir o jogo seria falso.
        (Some(d), true) if layer.status.techniques.iter().any(|t| t.state == ipc::TechniqueState::Applied) => say(in_use(layer, d), false),
        (Some(_), true) => say(tr("The game needs to be reopened for the effects to use depth (open it with the daemon running, or use LINUX_RESHADE_DEPTH=1).").into(), true),
        (None, true) => say(tr("Depth of the game not found yet: open a 3D scene and wait a moment.").into(), true),
        (Some(d), false) => say(fmt("Depth available ({}x{}), but no effect in the preset uses it.", &[&d.width, &d.height]), false),
        (None, false) => None,
    }
}

/// A linha curta da página principal: o tamanho da imagem em uso e quem a escolheu. O resto está em [`details`].
fn in_use(layer: &LiveLayer, depth: &ipc::DepthStatus) -> String {
    let size: [&dyn std::fmt::Display; 2] = [&depth.width, &depth.height];
    match layer.status.depth_diag.as_ref().map(|d| d.state.as_str()) {
        Some("manual") => fmt("Depth: {}x{}, chosen by hand.", &size),
        Some("sticky" | "automatic") => fmt("Depth: {}x{}, automatic choice.", &size),
        _ => fmt("Depth: {}x{}.", &size),
    }
}

/// O que só interessa a quem investiga um problema (a página "Depth Buffer" mostra em "Technical details"), uma linha por assunto: a
/// imagem em uso com o formato e a orientação, a regra que a escolheu e o que o decisor shadow faria.
pub fn details(layer: &LiveLayer) -> Vec<String> {
    let image = layer.status.depth.iter().find(|d| d.chosen).map(|d| {
        let orientation = match d.reversed {
            Some(true) => tr("reversed"),
            Some(false) => tr("normal"),
            None => tr("unknown orientation"),
        };
        fmt("Depth in use: {}x{} {}, {}.", &[&d.width, &d.height, &depth_format_name(d.format), &orientation])
    });
    [image, rule_line(layer), shadow_line(layer)].into_iter().flatten().collect()
}

/// Uma candidata de profundidade que a pessoa pode escolher.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DepthChoice {
    /// A posição na lista da layer (de 1).
    pub number: u32,
    /// A assinatura da candidata (o pedido novo é por ela, não pelo número).
    pub signature: Option<ipc::DepthSignature>,
    pub label: String,
    /// A layer escolheu esta sozinha.
    pub automatic: bool,
    /// Por que não serve (proporção, sem desenhos...), se não serve: ainda dá para escolher, mas avisa.
    pub unusable: Option<String>,
    /// Não dá para usar de jeito nenhum (não só "a heurística não a escolheria"): o painel não deixa escolher.
    pub blocking: bool,
}

/// Uma limpeza da profundidade no quadro do jogo: quantos desenhos vieram antes dela (desde a anterior) e se a layer consegue copiar ali.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DepthClear {
    pub draws_before: u32,
    pub splittable: bool,
}

/// As limpezas do último quadro, lidas do resumo que a layer publica (`desenhos antes de cada uma: 0 276!`; o `!` marca a que não dá para
/// partir). Vazio se o resumo ainda não as traz.
pub fn clears(layer: &LiveLayer) -> Vec<DepthClear> {
    // Estruturado primeiro (só as que a regra conta, na ordem dos ordinais); o texto de 700
    // caracteres é só para layer antiga.
    if !layer.status.depth_clears.is_empty() {
        return layer.status.depth_clears.iter().filter(|c| c.counted).map(|c| DepthClear { draws_before: c.draws_before, splittable: c.splittable }).collect();
    }
    parse_clears(&layer.status.depth_passes)
}

pub fn parse_clears(summary: &str) -> Vec<DepthClear> {
    const KEY: &str = "desenhos antes de cada uma:";
    let Some(start) = summary.find(KEY) else { return Vec::new() };
    let rest = &summary[start + KEY.len()..];
    let list = rest.split(']').next().unwrap_or("");
    list.split_whitespace()
        .filter_map(|token| {
            let splittable = !token.ends_with('!');
            Some(DepthClear { draws_before: token.trim_end_matches('!').parse().ok()?, splittable })
        })
        .collect()
}

/// Um passe de renderização que desenha na profundidade em uso: quantos desenhos faz e o que faz com ela ao começar e ao terminar.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DepthPass {
    pub draws: u32,
    pub load: String,
    pub store: String,
}

/// Os passes do último quadro, lidos do fim do resumo da layer (`1:311d/0i Clear->Store 2:233d/0i Load->Store`). O resumo é cortado em 700
/// caracteres: um jogo com muitos passes fica com a lista incompleta, e quem usa deve tratar isso (a quantidade certa vem da candidata).
pub fn passes(layer: &LiveLayer) -> Vec<DepthPass> {
    if !layer.status.depth_pass_list.is_empty() {
        return layer
            .status
            .depth_pass_list
            .iter()
            .map(|p| DepthPass { draws: p.draws, load: capitalize(&p.load), store: capitalize(&p.store) })
            .collect();
    }
    parse_passes(&layer.status.depth_passes)
}

fn capitalize(text: &str) -> String {
    // `dont_care` estruturado vira o `DontCare` que a página já mostrava.
    match text {
        "load" => "Load".into(),
        "clear" => "Clear".into(),
        "dont_care" => "DontCare".into(),
        "store" => "Store".into(),
        "none" => "None".into(),
        other => other.to_string(),
    }
}

/// A linha de estado da regra (margem, ponto em uso, idade da foto), do estruturado.
pub fn rule_line(layer: &LiveLayer) -> Option<String> {
    let diag = layer.status.depth_diag.as_ref()?;
    let state = match diag.state.as_str() {
        "manual" => tr("manual choice"),
        "sticky" => tr("holding the current image (challenger has not won long enough)"),
        "automatic" => tr("automatic"),
        _ => tr("no depth chosen"),
    };
    let age = diag.snapshot_age.map_or_else(|| tr("no snapshot yet").to_string(), |a| fmt("snapshot age {} frame(s)", &[&a]));
    Some(fmt("Rule: {}; capture {}; margin {} draws; {}.", &[&state, &diag.capture, &diag.margin_draws, &age]))
}

/// A linha do decisor shadow (fase 5): o que ele decidiria/absteria, sem mandar em nada.
/// Margem em log-odds com duas casas; abstendo diz o motivo em vez de fingir escolha.
pub fn shadow_line(layer: &LiveLayer) -> Option<String> {
    let shadow = layer.status.depth_diag.as_ref()?.shadow.as_ref()?;
    let margin = |milli: i32| format!("{:.2}", milli as f32 / 1000.0);
    let candidate = match (&shadow.candidate, shadow.candidate_state.as_str()) {
        (Some(sig), "decided" | "holding" | "switching") => fmt("shadow: {} margin {}", &[&sig.text(), &margin(shadow.candidate_margin_milli)]),
        (Some(sig), "adopting") => fmt("shadow: adopting {} margin {}", &[&sig.text(), &margin(shadow.candidate_margin_milli)]),
        _ => fmt("shadow: abstaining ({}) margin {}", &[&shadow.candidate_reason, &margin(shadow.candidate_margin_milli)]),
    };
    let boolean = |value: Option<bool>, state: &str| match (value, state) {
        (Some(true), "decided" | "holding" | "switching") => tr("yes").to_string(),
        (Some(false), "decided" | "holding" | "switching") => tr("no").to_string(),
        _ => tr("abstaining").to_string(),
    };
    Some(fmt(
        "{}; segment {} ({}); reversed {}; upside-down {}; color path {}.",
        &[
            &candidate,
            &shadow.segment,
            &shadow.segment_state,
            &boolean(shadow.reversed, &shadow.reversed_state),
            &boolean(shadow.upside, &shadow.upside_state),
            &shadow.color_path,
        ],
    ))
}

pub fn parse_passes(summary: &str) -> Vec<DepthPass> {
    let Some(tail) = summary.rsplit(" | ").next() else { return Vec::new() };
    let mut out = Vec::new();
    let mut tokens = tail.split_whitespace();
    while let (Some(head), Some(ops)) = (tokens.next(), tokens.next()) {
        let Some((index, rest)) = head.split_once(':') else { break };
        let Ok(index) = index.parse::<usize>() else { break };
        let Some(draws) = rest.split_once('d').and_then(|(d, _)| d.parse::<u32>().ok()) else { break };
        let Some((load, store)) = ops.split_once("->") else { break };
        if index != out.len() + 1 {
            break;
        }
        out.push(DepthPass { draws, load: load.to_string(), store: store.to_string() });
    }
    out
}

/// As candidatas do jogo aberto, na ordem da layer.
pub fn choices(layer: &LiveLayer) -> Vec<DepthChoice> {
    layer
        .status
        .depth
        .iter()
        .enumerate()
        .map(|(i, d)| {
            let orientation = match d.reversed {
                Some(true) => tr(", reversed"),
                Some(false) => tr(", normal"),
                None => "",
            };
            let sample = if d.sampled { "" } else { tr(" (the game needs to be reopened)") };
            DepthChoice {
                number: i as u32 + 1,
                signature: d.signature,
                label: format!("{}{orientation}{sample}", fmt("{}x{} {} · {} draws, {} passes", &[&d.width, &d.height, &depth_format_name(d.format), &d.draws, &d.passes])),
                automatic: d.automatic,
                blocking: d.unusable.as_deref().is_some_and(|u| u.starts_with("MSAA without SAMPLED")),
                unusable: d.unusable.as_deref().map(control_core::i18n::tr_dyn),
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_reopen_warning_is_not_shown_while_the_effects_already_run() {
        let depth = DepthStatus { width: 1920, height: 1080, format: 129, samples: 1, draws: 400, vertices: 1, passes: 2, load: "load".into(), store: "store".into(), reversed: Some(false), last_pass: 2, chosen: true, automatic: true, unusable: None, sampled: false, layout: 0, ..Default::default() };
        let mut status = LayerStatus { depth: vec![depth], exe: "Jogo".into(), ..LayerStatus::default() };
        let waiting = LiveLayer { id: "l".into(), status: status.clone() };
        assert!(note(true, Some(&waiting)).is_some_and(|n| n.attention), "sem efeito rodando e sem amostragem: reabrir");
        status.techniques = vec![ipc::TechniqueStatus { name: "T".into(), state: ipc::TechniqueState::Applied }];
        let running = LiveLayer { id: "l".into(), status };
        assert!(note(true, Some(&running)).is_some_and(|n| !n.attention), "com a cadeia aplicada o aviso some");
    }

    #[test]
    fn the_passes_come_from_the_end_of_the_summary() {
        let summary = "limpeza escolhida: 0 de 0 [desenhos antes de cada uma: ]; x | tela: 1:pass 99d DontCare 2:barreira->1000001002 | 1:311d/0i Clear->Store 2:233d/0i Load->Store";
        let passes = parse_passes(summary);
        assert_eq!(passes.len(), 2);
        assert_eq!((passes[0].draws, passes[0].load.as_str(), passes[0].store.as_str()), (311, "Clear", "Store"));
        assert_eq!(passes[1].draws, 233);
        assert!(parse_passes("sem passes").is_empty());
    }

    #[test]
    fn the_clears_come_from_the_layers_summary() {
        let summary = "trocas da imagem: 3; limpeza escolhida: 2 de 3 [desenhos antes de cada uma: 0 322 2]; última mudança";
        assert_eq!(parse_clears(summary).iter().map(|c| (c.draws_before, c.splittable)).collect::<Vec<_>>(), vec![(0, true), (322, true), (2, true)]);
        let in_pass = "limpeza escolhida: 1 de 2 [desenhos antes de cada uma: 0 276!]; x";
        assert_eq!(parse_clears(in_pass).iter().map(|c| (c.draws_before, c.splittable)).collect::<Vec<_>>(), vec![(0, true), (276, false)]);
        assert!(parse_clears("").is_empty());
    }

    use ipc::{DepthStatus, LayerStatus};

    fn layer(depth: Vec<DepthStatus>) -> LiveLayer {
        LiveLayer { id: "l".into(), status: LayerStatus { perf: None, depth, depth_passes: String::new(), depth_diag: None, depth_clears: Vec::new(), depth_pass_list: Vec::new(), techniques: Vec::new(), exe: "Jogo".into(), proton: None, app: String::new(), swapchains: Vec::new() } }
    }

    fn candidate(sampled: bool, layout: i32) -> DepthStatus {
        DepthStatus { width: 1920, height: 1080, format: 130, samples: 1, draws: 10, vertices: 0, passes: 3, load: "clear".into(), store: "store".into(), reversed: Some(true), last_pass: 3, chosen: true, automatic: true, unusable: None, sampled, layout, ..Default::default() }
    }

    #[test]
    fn choices_follow_the_layers_list_and_mark_the_automatic_one() {
        let mut second = candidate(false, 0);
        second.chosen = false;
        second.automatic = false;
        second.unusable = Some("different aspect ratio than the screen".into());
        let list = choices(&layer(vec![candidate(true, 3), second]));
        assert_eq!(list.len(), 2);
        assert_eq!((list[0].number, list[0].automatic), (1, true));
        assert_eq!((list[1].number, list[1].automatic), (2, false));
        assert!(list[0].label.contains("1920x1080") && list[1].label.contains("reopened"), "{list:?}");
        assert_eq!(list[1].unusable.as_deref(), Some("different aspect ratio than the screen"));
    }

    #[test]
    fn the_automatic_mark_stays_on_what_the_heuristic_picked_when_the_person_chose_another() {
        // A pessoa escolheu a 2ª (em uso: `chosen`); a regra automática continua sendo a 1ª.
        let mut first = candidate(true, 3);
        first.chosen = false;
        let mut second = candidate(true, 3);
        second.automatic = false;
        let list = choices(&layer(vec![first, second]));
        assert_eq!((list[0].automatic, list[1].automatic), (true, false));
    }

    #[test]
    fn only_what_cannot_be_sampled_at_all_blocks_a_choice() {
        let mut ratio = candidate(true, 3);
        ratio.unusable = Some("different aspect ratio than the screen".into());
        let mut msaa = candidate(false, 0);
        msaa.unusable = Some("MSAA without SAMPLED usage (reopen the game with the observation armed)".into());
        let list = choices(&layer(vec![ratio, msaa]));
        assert_eq!((list[0].unusable.is_some(), list[0].blocking), (true, false), "proporção diferente: dá para escolher, com aviso");
        assert_eq!((list[1].unusable.is_some(), list[1].blocking), (true, true), "MSAA sem SAMPLED: não dá");
    }

    #[test]
    fn the_shadow_line_shows_decision_margin_or_abstention() {
        let sig = ipc::DepthSignature { width: 1920, height: 1080, format: 129, samples: 1, usage: 32, mip_levels: 1, array_layers: 1, occurrence: 1 };
        let mut status = LayerStatus::default();
        status.depth_diag = Some(ipc::DepthDiag {
            shadow: Some(ipc::DepthShadow {
                candidate: Some(sig),
                candidate_state: "decided".into(),
                candidate_margin_milli: 1500,
                segment: "clear:2".into(),
                segment_state: "decided".into(),
                reversed: Some(true),
                reversed_state: "decided".into(),
                upside_state: "abstain".into(),
                color_path: "fullscreen_opaque".into(),
                ..Default::default()
            }),
            ..Default::default()
        });
        let line = shadow_line(&LiveLayer { id: "l".into(), status: status.clone() }).unwrap();
        assert!(line.contains("shadow: sig1:1920x1080") && line.contains("margin 1.50") && line.contains("segment clear:2"), "{line}");
        status.depth_diag.as_mut().unwrap().shadow.as_mut().unwrap().candidate_state = "abstain".into();
        status.depth_diag.as_mut().unwrap().shadow.as_mut().unwrap().candidate_reason = "margin_below_adoption".into();
        let line = shadow_line(&LiveLayer { id: "l".into(), status }).unwrap();
        assert!(line.contains("shadow: abstaining (margin_below_adoption)"), "{line}");
        assert_eq!(shadow_line(&layer(Vec::new())), None, "layer antiga sem shadow: nada");
    }

    #[test]
    fn says_nothing_when_nothing_involves_depth() {
        assert_eq!(note(false, None), None);
        assert_eq!(note(false, Some(&layer(Vec::new()))), None);
    }

    #[test]
    fn closed_game_with_depth_effects_waits_for_the_next_launch() {
        let n = note(true, None).unwrap();
        assert!(!n.attention && n.text.contains("next time the game opens"));
    }

    #[test]
    fn usable_depth_is_reported_with_its_orientation() {
        let n = note(true, Some(&layer(vec![candidate(true, 3)]))).unwrap();
        assert!(!n.attention);
        assert_eq!(n.text, fmt("Depth: {}x{}.", &[&1920, &1080]));
        let details = details(&layer(vec![candidate(true, 3)]));
        assert!(details.len() == 1 && details[0].contains("1920x1080") && details[0].contains("D32_SFLOAT_S8") && details[0].contains(tr("reversed")), "{details:?}");
    }

    #[test]
    fn the_main_page_line_is_short_and_the_technical_text_goes_to_the_details() {
        let mut game = layer(vec![candidate(true, 3)]);
        let state = |text: &str| Some(ipc::DepthDiag { state: text.into(), capture: "clear:2".into(), shadow: Some(ipc::DepthShadow::default()), ..Default::default() });
        for (name, expected) in [("automatic", "Depth: {}x{}, automatic choice."), ("sticky", "Depth: {}x{}, automatic choice."), ("manual", "Depth: {}x{}, chosen by hand.")] {
            game.status.depth_diag = state(name);
            assert_eq!(note(true, Some(&game)).unwrap().text, fmt(expected, &[&1920, &1080]), "{name}");
        }
        let details = details(&game);
        assert!(details.len() == 3 && details[1].contains("clear:2") && details[2].contains("shadow"), "{details:?}");
        assert!(super::details(&layer(Vec::new())).is_empty(), "sem profundidade não há o que detalhar");
    }

    #[test]
    fn not_sampleable_means_reopen_and_missing_means_open_a_3d_scene() {
        assert!(note(true, Some(&layer(vec![candidate(false, 3)]))).unwrap().text.contains("reopened"));
        assert!(note(true, Some(&layer(Vec::new()))).unwrap().text.contains("3D scene"));
        assert!(note(true, Some(&layer(Vec::new()))).unwrap().attention);
    }
}
