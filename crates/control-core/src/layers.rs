//! A lista de jogos com a layer ativa, como `lrctl layers` a mostra.

use ipc::{EffectState, LiveLayer, TechniqueState};
use i18n::{fmt, tr};

/// O nome do `VkFormat` mais comum em swapchains; o número, se for outro.
pub fn format_name(format: i32) -> String {
    match format {
        37 => "R8G8B8A8_UNORM".into(),
        43 => "R8G8B8A8_SRGB".into(),
        44 => "B8G8R8A8_UNORM".into(),
        50 => "B8G8R8A8_SRGB".into(),
        58 => "A2R10G10B10_UNORM".into(),
        64 => "A2B10G10R10_UNORM".into(),
        97 => "R16G16B16A16_SFLOAT".into(),
        other => fmt("format {}", &[&other]),
    }
}

pub fn effect_text(state: &EffectState) -> String {
    match state {
        EffectState::Idle => tr("no effect chosen").into(),
        EffectState::Waiting => tr("waiting for this resolution's bundle").into(),
        EffectState::Ready => tr("ready").into(),
        EffectState::Unavailable(why) => fmt("unavailable: {}", &[&i18n::tr_dyn(why)]),
        EffectState::Failed(why) => fmt("failed: {}", &[&i18n::tr_dyn(why)]),
    }
}

/// O número do processo dentro do id de uma layer (`layer-4321-998` → `4321`): o que o usuário digita em `--layer`.
pub fn pid_of(id: &str) -> Option<&str> {
    id.strip_prefix("layer-")?.split('-').next().filter(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()))
}

/// Acha a layer que o usuário quis dizer: o id inteiro, o número do processo, ou o nome do jogo (sem
/// diferenciar maiúsculas; precisa ser único).
pub fn find<'a>(layers: &'a [LiveLayer], query: &str) -> Result<&'a LiveLayer, String> {
    let query = query.trim();
    let describe = |l: &LiveLayer| format!("{} (pid {})", if l.status.app.is_empty() { &l.id } else { &l.status.app }, pid_of(&l.id).unwrap_or("?"));
    if let Some(l) = layers.iter().find(|l| l.id == query) {
        return Ok(l);
    }
    let by_pid: Vec<_> = layers.iter().filter(|l| pid_of(&l.id) == Some(query)).collect();
    let matches = if by_pid.is_empty() { layers.iter().filter(|l| l.status.app.eq_ignore_ascii_case(query) || l.status.exe.eq_ignore_ascii_case(query)).collect() } else { by_pid };
    match matches.as_slice() {
        [one] => Ok(one),
        [] if layers.is_empty() => Err(fmt("no game with the layer active (searched for {})", &[&format!("{:?}", query)])),
        [] => Err(fmt("no game with the layer named {}; open: {}", &[&format!("{:?}", query), &layers.iter().map(describe).collect::<Vec<_>>().join(", ")])),
        many => Err(fmt("{} matches more than one game ({}); use the process number", &[&format!("{:?}", query), &many.iter().map(|l| describe(l)).collect::<Vec<_>>().join(", ")])),
    }
}

type Row = (String, String, String, String, String);

/// A tabela de jogos e swapchains. Vazia, explica como ligar a layer.
pub fn render(layers: &[LiveLayer]) -> String {
    let rows: Vec<Row> = layers
        .iter()
        .flat_map(|l| {
            let app = if l.status.app.is_empty() { l.id.clone() } else { l.status.app.clone() };
            let pid = pid_of(&l.id).unwrap_or("?").to_string();
            l.status.swapchains.iter().map(move |s| (app.clone(), pid.clone(), format!("{}x{}", s.width, s.height), format_name(s.format), effect_text(&s.effect)))
        })
        .collect();
    if rows.is_empty() {
        let mut text = String::from(tr("no game with the layer active\n"));
        text.push_str(tr("(open a game with LINUX_RESHADE=1 in its launch options; the layer only reports after creating the swapchain)\n"));
        return text;
    }
    let width = |f: fn(&Row) -> usize| rows.iter().map(f).max().unwrap_or(0);
    let heads = (tr("GAME"), "PID", tr("RESOLUTION"), tr("FORMAT"), tr("EFFECT"));
    let chars = |s: &str| s.chars().count();
    let (w1, w2, w3, w4) = (width(|r| r.0.chars().count()).max(chars(heads.0)), width(|r| r.1.len()).max(chars(heads.1)), width(|r| r.2.len()).max(chars(heads.2)), width(|r| r.3.chars().count()).max(chars(heads.3)));
    let mut text = format!("{:<w1$}  {:<w2$}  {:<w3$}  {:<w4$}  {}\n", heads.0, heads.1, heads.2, heads.3, heads.4);
    for (app, pid, size, format, effect) in &rows {
        text.push_str(&format!("{app:<w1$}  {pid:<w2$}  {size:<w3$}  {format:<w4$}  {effect}\n"));
    }
    // O que a layer fez com cada técnica da cadeia (só dos jogos que construíram uma).
    for l in layers.iter().filter(|l| !l.status.techniques.is_empty()) {
        let app = if l.status.app.is_empty() { l.id.clone() } else { l.status.app.clone() };
        text.push_str(&fmt("\nchain of {} (pid {}):\n", &[&app, &pid_of(&l.id).unwrap_or("?")]));
        for (n, t) in l.status.techniques.iter().enumerate() {
            match &t.state {
                TechniqueState::Applied => text.push_str(&fmt("  {}. {}  applied\n", &[&(n + 1), &t.name])),
                TechniqueState::Skipped(why) => text.push_str(&fmt("  {}. {}  skipped: {}\n", &[&(n + 1), &t.name, &i18n::tr_dyn(why)])),
            }
        }
    }
    // Em qual Proton cada jogo foi detectado (a layer lê o próprio processo; ver `ipc::proton`).
    for l in layers.iter().filter(|l| l.status.proton.is_some()) {
        let app = if l.status.app.is_empty() { l.id.clone() } else { l.status.app.clone() };
        let d = l.status.proton.as_ref().expect("filtrado acima");
        text.push_str(&fmt(
            "\nproton of {} (pid {}): detected as {}{}, {}\n",
            &[&app, &pid_of(&l.id).unwrap_or("?"), &i18n::tr_dyn(d.kind.label()), &if d.detail.is_empty() { String::new() } else { format!(" ({})", d.detail) }, &i18n::tr_dyn(d.confidence.label())],
        ));
    }
    // O desempenho medido (só com a medição ligada: `lrctl stats on`).
    for l in layers.iter().filter(|l| l.status.perf.is_some()) {
        let app = if l.status.app.is_empty() { l.id.clone() } else { l.status.app.clone() };
        text.push_str(&fmt("\nperformance of {} (pid {}):\n", &[&app, &pid_of(&l.id).unwrap_or("?")]));
        text.push_str(&perf_text(l.status.perf.as_ref().expect("filtrado acima")));
    }
    // As candidatas a profundidade da cena (só com a observação ligada na layer).
    for l in layers.iter().filter(|l| !l.status.depth.is_empty()) {
        let app = if l.status.app.is_empty() { l.id.clone() } else { l.status.app.clone() };
        text.push_str(&fmt("\ndepth of {} (pid {}):\n", &[&app, &pid_of(&l.id).unwrap_or("?")]));
        if !l.status.depth_passes.is_empty() {
            text.push_str(&fmt("  passes of the chosen one (position:draws/indirect size starts->ends): {}\n", &[&l.status.depth_passes]));
        }
        for (n, d) in l.status.depth.iter().enumerate() {
            let reversed = match d.reversed {
                Some(true) => tr("reversed"),
                Some(false) => tr("normal"),
                None => "?",
            };
            let why = d.unusable.as_deref().map(|u| fmt("  [unusable: {}]", &[&u])).unwrap_or_default();
            let sampling = if d.sampled { tr("sampleable") } else { tr("without SAMPLED") };
            text.push_str(&fmt(
                "  {} [{}] {}x{} {}  {} draws, {} vertices, {} pass(es)  {} -> {}  {}  {}, layout {}{}\n",
                &[
                    &if d.chosen { "*" } else { " " },
                    &(n + 1),
                    &d.width,
                    &d.height,
                    &depth_format_name(d.format),
                    &d.draws,
                    &d.vertices,
                    &d.passes,
                    &d.load,
                    &d.store,
                    &reversed,
                    &sampling,
                    &layout_name(d.layout),
                    &why,
                ],
            ));
        }
    }
    text
}

/// O desempenho de um jogo em linhas (usado pelo `lrctl layers` e pelo painel).
pub fn perf_text(p: &ipc::PerfStats) -> String {
    let ms = |us: u32| format!("{:.2} ms", f64::from(us) / 1000.0);
    let mut text = fmt(
        "  {} frames/s ({} per frame)\n  CPU, per frame: layer {} (effects {}, depth {}); draw hooks on the game threads ~{}\n  GPU of the effects: {}\n",
        &[&format!("{:.1}", f64::from(p.fps_centi) / 100.0), &ms(p.frame_us), &ms(p.layer_us), &ms(p.effects_us), &ms(p.depth_us), &ms(p.hooks_us), &ms(p.gpu_us)],
    );
    if let Some(us) = p.gpu_depth_us {
        text.push_str(&fmt("    depth copy (at present): {}\n", &[&ms(us)]));
    }
    for (name, us) in &p.gpu_steps {
        text.push_str(&format!("    {name}: {}\n", ms(*us)));
    }
    text
}

fn layout_name(layout: i32) -> String {
    match layout {
        0 => "?".into(),
        1 => "GENERAL".into(),
        3 => "DEPTH_STENCIL_ATTACHMENT".into(),
        4 => "DEPTH_STENCIL_READ_ONLY".into(),
        5 => "SHADER_READ_ONLY".into(),
        6 => "TRANSFER_SRC".into(),
        7 => "TRANSFER_DST".into(),
        1_000_241_000 => "DEPTH_ATTACHMENT".into(),
        1_000_241_001 => "DEPTH_READ_ONLY".into(),
        other => format!("{other}"),
    }
}

pub fn depth_format_name(format: i32) -> String {
    match format {
        124 => "D16_UNORM".into(),
        125 => "X8_D24_UNORM".into(),
        126 => "D32_SFLOAT".into(),
        128 => "D16_UNORM_S8".into(),
        129 => "D24_UNORM_S8".into(),
        130 => "D32_SFLOAT_S8".into(),
        other => fmt("format {}", &[&other]),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ipc::{LayerStatus, SwapchainStatus};

    #[test]
    fn the_chain_of_a_game_is_listed_below_the_table() {
        let mut game = live("Haste", vec![sc(1920, 1080, 44, EffectState::Ready)]);
        game.status.techniques = vec![
            ipc::TechniqueStatus { name: "Sepia".into(), state: TechniqueState::Applied },
            ipc::TechniqueStatus { name: "CAS".into(), state: TechniqueState::Skipped("sRGB write to a texture".into()) },
        ];
        let text = render(&[game]);
        assert!(text.contains("chain of Haste (pid 1):"), "{text}");
        assert!(text.contains("1. Sepia  applied") && text.contains("2. CAS  skipped: sRGB write to a texture"), "{text}");
        assert!(!render(&[live("Outro", vec![sc(10, 10, 44, EffectState::Idle)])]).contains("chain of"));
    }

    fn live(app: &str, swapchains: Vec<SwapchainStatus>) -> LiveLayer {
        live_with(app, "layer-1-2", swapchains)
    }

    fn live_with(app: &str, id: &str, swapchains: Vec<SwapchainStatus>) -> LiveLayer {
        LiveLayer { id: id.into(), status: LayerStatus { perf: None, depth: Vec::new(), depth_passes: String::new(), depth_diag: None, depth_clears: Vec::new(), depth_pass_list: Vec::new(), techniques: Vec::new(), exe: String::new(), proton: None, app: app.into(), swapchains } }
    }

    fn sc(w: u32, h: u32, format: i32, effect: EffectState) -> SwapchainStatus {
        SwapchainStatus { width: w, height: h, format, images: 3, effect }
    }

    #[test]
    fn known_formats_have_names_and_unknown_ones_show_the_number() {
        assert_eq!(format_name(44), "B8G8R8A8_UNORM");
        assert_eq!(format_name(50), "B8G8R8A8_SRGB");
        assert_eq!(format_name(999), "format 999");
    }

    #[test]
    fn the_table_lines_up_and_names_each_state() {
        let text = render(&[
            live("Idols of Ash", vec![sc(1920, 1080, 44, EffectState::Ready), sc(1920, 1011, 44, EffectState::Waiting)]),
            live("RocketLeague.exe", vec![sc(1914, 1048, 50, EffectState::Unavailable("swapchain em formato sRGB".into()))]),
        ]);
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 4, "{text}");
        assert!(lines[0].starts_with("GAME") && lines[0].ends_with("EFFECT"));
        assert!(lines[1].contains("Idols of Ash") && lines[1].contains("1920x1080") && lines[1].ends_with(tr("ready")));
        assert!(lines[2].contains("1920x1011") && lines[2].ends_with(tr("waiting for this resolution's bundle")));
        assert!(lines[3].contains("B8G8R8A8_SRGB") && lines[3].ends_with("unavailable: swapchain em formato sRGB"));
        // As colunas começam no mesmo ponto (em caracteres, não bytes: o cabeçalho tem acentos) em todas as linhas.
        let col = |l: &str| {
            ["EFFECT", tr("ready"), "waiting", "unavailable"].iter().find_map(|w| l.find(w)).map(|byte| l[..byte].chars().count())
        };
        assert!(lines[1].contains("  1  "), "mostra o pid: {text}");
        assert_eq!(col(lines[0]), col(lines[1]));
        assert_eq!(col(lines[0]), col(lines[3]));
    }

    #[test]
    fn an_empty_list_explains_how_to_turn_the_layer_on() {
        let text = render(&[]);
        assert!(text.contains("no game") && text.contains("LINUX_RESHADE=1"), "{text}");
    }

    #[test]
    fn a_layer_without_a_name_falls_back_to_its_id() {
        assert!(render(&[live("", vec![sc(10, 10, 44, EffectState::Idle)])]).contains("layer-1-2"));
    }

    #[test]
    fn the_pid_is_read_from_the_id() {
        assert_eq!(pid_of("layer-4321-998"), Some("4321"));
        assert_eq!(pid_of("layer-x-1"), None);
        assert_eq!(pid_of("ctl-1-2"), None);
    }

    #[test]
    fn find_accepts_id_pid_or_name_and_explains_failures() {
        let layers = [
            live_with("Idols of Ash", "layer-100-1", vec![]),
            live_with("RocketLeague", "layer-200-2", vec![]),
            live_with("vkcube", "layer-300-3", vec![]),
            live_with("vkcube", "layer-400-4", vec![]),
        ];
        assert_eq!(find(&layers, "layer-100-1").unwrap().id, "layer-100-1");
        assert_eq!(find(&layers, "200").unwrap().id, "layer-200-2");
        assert_eq!(find(&layers, "rocketleague").unwrap().id, "layer-200-2", "nome sem diferenciar maiúsculas");
        assert_eq!(find(&layers, " 300 ").unwrap().id, "layer-300-3");
        let ambiguous = find(&layers, "vkcube").unwrap_err();
        assert!(ambiguous.contains("pid 300") && ambiguous.contains("pid 400"), "{ambiguous}");
        let missing = find(&layers, "nada").unwrap_err();
        assert!(missing.contains("Idols of Ash") && missing.contains("RocketLeague"), "{missing}");
        assert!(find(&[], "1").unwrap_err().contains("no game"));
    }
}

/// Uma amostra da série de desempenho exportável: quando (ms desde o começo da coleta), de qual jogo
/// e o que a layer publicou (médias do último segundo). A série é a do status publicado, uma amostra
/// por segundo — não é medição por quadro.
pub struct PerfSample {
    pub elapsed_ms: u64,
    pub app: String,
    pub perf: ipc::PerfStats,
}

fn csv_cell(text: &str) -> String {
    if text.contains([',', '"', '\n']) { format!("\"{}\"", text.replace('"', "\"\"")) } else { text.to_string() }
}

fn json_text(text: &str) -> String {
    let mut out = String::from("\"");
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            c if c.is_control() => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// A série em CSV: uma linha por amostra, uma coluna por etapa (as da primeira amostra; etapa que
/// some ou aparece no meio fica em branco/fora — a coleta é de uma cadeia fixa).
pub fn perf_csv(samples: &[PerfSample]) -> String {
    let steps: Vec<&str> = samples.first().map(|s| s.perf.gpu_steps.iter().map(|(n, _)| n.as_str()).collect()).unwrap_or_default();
    let mut out = String::from("elapsed_ms,app,fps,frame_us,layer_cpu_us,effects_cpu_us,depth_cpu_us,hooks_cpu_us,gpu_total_us,gpu_depth_present_us");
    for name in &steps {
        out.push_str(&format!(",gpu_step_{}_us", name.chars().map(|c| if c.is_alphanumeric() { c } else { '_' }).collect::<String>()));
    }
    out.push('\n');
    for s in samples {
        let p = &s.perf;
        out.push_str(&format!(
            "{},{},{:.2},{},{},{},{},{},{},{}",
            s.elapsed_ms,
            csv_cell(&s.app),
            f64::from(p.fps_centi) / 100.0,
            p.frame_us,
            p.layer_us,
            p.effects_us,
            p.depth_us,
            p.hooks_us,
            p.gpu_us,
            p.gpu_depth_us.map_or_else(String::new, |v| v.to_string())
        ));
        for name in &steps {
            out.push(',');
            if let Some((_, us)) = p.gpu_steps.iter().find(|(n, _)| n == name) {
                out.push_str(&us.to_string());
            }
        }
        out.push('\n');
    }
    out
}

/// A série em JSON (uma lista de amostras, etapas como lista de `{name, us}`).
pub fn perf_json(samples: &[PerfSample]) -> String {
    let mut out = String::from("[\n");
    for (i, s) in samples.iter().enumerate() {
        let p = &s.perf;
        let steps: Vec<String> = p.gpu_steps.iter().map(|(n, us)| format!("{{\"name\":{},\"us\":{us}}}", json_text(n))).collect();
        out.push_str(&format!(
            "  {{\"elapsed_ms\":{},\"app\":{},\"fps\":{:.2},\"frame_us\":{},\"layer_cpu_us\":{},\"effects_cpu_us\":{},\"depth_cpu_us\":{},\"hooks_cpu_us\":{},\"gpu_total_us\":{},\"gpu_depth_present_us\":{},\"gpu_steps\":[{}]}}{}\n",
            s.elapsed_ms,
            json_text(&s.app),
            f64::from(p.fps_centi) / 100.0,
            p.frame_us,
            p.layer_us,
            p.effects_us,
            p.depth_us,
            p.hooks_us,
            p.gpu_us,
            p.gpu_depth_us.map_or_else(|| "null".to_string(), |v| v.to_string()),
            steps.join(","),
            if i + 1 < samples.len() { "," } else { "" }
        ));
    }
    out.push_str("]\n");
    out
}

#[cfg(test)]
mod perf_export_tests {
    use super::*;

    fn sample(elapsed_ms: u64, depth: Option<u32>) -> PerfSample {
        PerfSample {
            elapsed_ms,
            app: "Jogo, \"x\"".into(),
            perf: ipc::PerfStats { fps_centi: 6000, frame_us: 16667, layer_us: 100, effects_us: 80, depth_us: 20, hooks_us: 5, gpu_us: 500, gpu_depth_us: depth, gpu_steps: vec![("Sepia".into(), 420), ("CAS 2".into(), 50)] },
        }
    }

    #[test]
    fn the_series_exports_as_csv_and_json_with_the_depth_copy() {
        let samples = [sample(0, Some(30)), sample(1000, None)];
        let csv = perf_csv(&samples);
        assert!(csv.starts_with("elapsed_ms,app,fps,"), "{csv}");
        assert!(csv.contains("gpu_depth_present_us,gpu_step_Sepia_us,gpu_step_CAS_2_us"), "{csv}");
        assert!(csv.contains("0,\"Jogo, \"\"x\"\"\",60.00,16667,100,80,20,5,500,30,420,50"), "{csv}");
        assert!(csv.contains("1000,"), "{csv}");
        let json = perf_json(&samples);
        assert!(json.contains("\"gpu_depth_present_us\":30"), "{json}");
        assert!(json.contains("\"gpu_depth_present_us\":null"), "{json}");
        assert!(json.contains("{\"name\":\"Sepia\",\"us\":420}"), "{json}");
    }
}
