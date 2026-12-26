//! `lrctl doctor` (fase 7, parte barata): checks nomeados ok/aviso/falha com o que fazer, e
//! exportação de diagnóstico com prévia e redação — um arquivo comparável entre versões para
//! colar num relato, sem vazar caminho de casa, usuário, pid ou id longo.
//!
//! Só lê: nenhum check instala, compila, liga daemon ou muda configuração. Xid recentes vêm
//! do `journalctl -k` quando legível; sem leitura, o check diz isso em vez de fingir ausência.

use i18n::{fmt, tr};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Ok,
    Warn,
    Fail,
}

impl Status {
    pub fn text(self) -> &'static str {
        match self {
            Status::Ok => "ok",
            Status::Warn => "warn",
            Status::Fail => "fail",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Check {
    pub name: String,
    pub status: Status,
    pub detail: String,
    /// O que fazer (vazio quando está tudo bem).
    pub action: String,
}

impl Check {
    fn new(name: &str, status: Status, detail: String, action: &str) -> Self {
        Self {
            name: name.to_string(),
            status,
            detail,
            action: action.to_string(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Report {
    pub version: String,
    pub checks: Vec<Check>,
    /// Seções extras do export (config, layers, depth, Xid), já formatadas.
    pub sections: Vec<(String, String)>,
}

impl Report {
    pub fn counts(&self) -> (usize, usize, usize) {
        let count = |s: Status| self.checks.iter().filter(|c| c.status == s).count();
        (count(Status::Ok), count(Status::Warn), count(Status::Fail))
    }

    pub fn to_human(&self) -> String {
        let mut out = fmt("linux-reshade doctor (version {})\n", &[&self.version]);
        for check in &self.checks {
            out.push_str(&format!("[{}] {}: {}\n", check.status.text(), check.name, check.detail));
            if !check.action.is_empty() {
                out.push_str(&fmt("       do: {}\n", &[&check.action]));
            }
        }
        let (ok, warn, fail) = self.counts();
        out.push_str(&fmt("summary: {} ok, {} warning(s), {} failure(s)\n", &[&ok, &warn, &fail]));
        out
    }

    pub fn to_json(&self) -> String {
        let escape = |text: &str| {
            let mut out = String::new();
            for c in text.chars() {
                match c {
                    '"' => out.push_str("\\\""),
                    '\\' => out.push_str("\\\\"),
                    '\n' => out.push_str("\\n"),
                    c if c.is_control() => out.push_str(&format!("\\u{:04x}", c as u32)),
                    c => out.push(c),
                }
            }
            out
        };
        let (ok, warn, fail) = self.counts();
        let mut out = format!(
            "{{\"version\":1,\"program_version\":\"{}\",\"summary\":{{\"ok\":{},\"warn\":{},\"fail\":{}}},\"checks\":[",
            escape(&self.version),
            ok,
            warn,
            fail
        );
        for (i, check) in self.checks.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            out.push_str(&format!(
                "{{\"name\":\"{}\",\"status\":\"{}\",\"detail\":\"{}\",\"action\":\"{}\"}}",
                escape(&check.name),
                check.status.text(),
                escape(&check.detail),
                escape(&check.action)
            ));
        }
        out.push_str("]}\n");
        out
    }

    /// O texto completo do export (doctor + seções), ainda sem redação.
    pub fn export_text(&self) -> String {
        let mut out = self.to_human();
        for (title, body) in &self.sections {
            out.push_str(&format!("\n== {title} ==\n{body}"));
            if !body.ends_with('\n') {
                out.push('\n');
            }
        }
        out
    }
}

/// Redige o que não deve ir num relato público: caminho de casa vira `~`, o nome do usuário
/// some dos caminhos, pid de layer e sequências longas de dígitos (id de conta) viram
/// marcadores. Devolve o texto e os tipos de redação aplicados (para a prévia dizer o quê).
pub fn redact(text: &str, home: Option<&Path>, user: Option<&str>) -> (String, Vec<&'static str>) {
    let mut out = text.to_string();
    let mut applied: Vec<&'static str> = Vec::new();
    if let Some(home) = home.map(|h| h.display().to_string()).filter(|h| h.len() > 1) {
        if out.contains(&home) {
            out = out.replace(&home, "~");
            applied.push("home path");
        }
    }
    if let Some(user) = user.filter(|u| u.len() >= 2) {
        let needle = format!("/{user}/");
        if out.contains(&needle) {
            out = out.replace(&needle, "/<user>/");
            applied.push("user name");
        }
    }
    // pid na coluna PID da tabela de `lrctl layers`, dentro de id de layer (`layer-4321-998`), em `(pid 4321)` e em `pid=4321` (linhas de Xid
    // do kernel). Sai pela posição, e não trocando todo número igual: dentro de um contêiner (Flatpak, Steam) o pid pode ser 2 ou 42, e o
    // resto do relato ficaria ilegível.
    let table = redact_pid_column(&out);
    let mut pid_redacted = table != out;
    out = table;
    let mut redacted = String::with_capacity(out.len());
    let mut rest = out.as_str();
    // O que vier primeiro no texto: procurando `layer-` antes, um `(pid N)` anterior a ele passava sem redação.
    while let Some((at, prefix_len)) = ["layer-", "(pid ", "pid="].iter().filter_map(|p| rest.find(p).map(|at| (at, p.len()))).min() {
        let (head, tail) = rest.split_at(at);
        redacted.push_str(head);
        let digits: usize = tail[prefix_len..]
            .chars()
            .take_while(|c| c.is_ascii_digit())
            .map(|c| c.len_utf8())
            .sum();
        if digits > 0 {
            redacted.push_str(&tail[..prefix_len]);
            redacted.push_str("<pid>");
            rest = &tail[prefix_len + digits..];
            pid_redacted = true;
        } else {
            redacted.push_str(&tail[..prefix_len]);
            rest = &tail[prefix_len..];
        }
    }
    redacted.push_str(rest);
    if pid_redacted {
        applied.push("process id");
    }
    // Sequências de 10+ dígitos (id de conta Steam e afins) fora de números de versão curtos.
    let mut out = String::with_capacity(redacted.len());
    let mut chars = redacted.chars().peekable();
    let mut long_redacted = false;
    while let Some(c) = chars.next() {
        if c.is_ascii_digit() {
            let mut run = String::new();
            run.push(c);
            while chars.peek().is_some_and(|n| n.is_ascii_digit()) {
                run.push(chars.next().expect("espiado"));
            }
            if run.len() >= 10 {
                out.push_str("<id>");
                long_redacted = true;
            } else {
                out.push_str(&run);
            }
        } else {
            out.push(c);
        }
    }
    if long_redacted {
        applied.push("long numeric id");
    }
    (out, applied)
}

/// Troca por `<pid>` o número que vem logo antes da resolução numa linha da tabela de jogos (`nome  4321  1920x1080  formato  estado`).
fn redact_pid_column(text: &str) -> String {
    let digits = |s: &str| !s.is_empty() && s.chars().all(|c| c.is_ascii_digit());
    let mut result = String::with_capacity(text.len());
    for line in text.split_inclusive('\n') {
        let mut words = line.split_whitespace();
        let mut pid = None;
        let mut previous = words.next();
        // O nome do jogo é a primeira coluna e pode ter espaços e números: vale o último número antes da primeira resolução.
        for word in words {
            if word.split_once('x').is_some_and(|(w, h)| digits(w) && digits(h)) {
                pid = previous.filter(|w| digits(w));
                break;
            }
            previous = Some(word);
        }
        match pid {
            Some(pid) => {
                let at = pid.as_ptr() as usize - line.as_ptr() as usize;
                result.push_str(&line[..at]);
                result.push_str("<pid>");
                result.push_str(&line[at + pid.len()..]);
            }
            None => result.push_str(line),
        }
    }
    result
}

fn count_icds() -> usize {
    if let Ok(files) = std::env::var("VK_ICD_FILENAMES").or_else(|_| std::env::var("VK_DRIVER_FILES")) {
        return files.split(':').filter(|f| !f.is_empty()).count();
    }
    let mut count = 0;
    for dir in ["/usr/share/vulkan/icd.d", "/etc/vulkan/icd.d"] {
        if let Ok(entries) = std::fs::read_dir(dir) {
            count += entries
                .flatten()
                .filter(|e| e.path().extension().is_some_and(|x| x == "json"))
                .count();
        }
    }
    if let Some(data) = paths::data_home() {
        if let Ok(entries) = std::fs::read_dir(data.join("vulkan/icd.d")) {
            count += entries
                .flatten()
                .filter(|e| e.path().extension().is_some_and(|x| x == "json"))
                .count();
        }
    }
    count
}

fn loader_present() -> bool {
    [
        "/usr/lib/libvulkan.so.1",
        "/usr/lib64/libvulkan.so.1",
        "/usr/lib/x86_64-linux-gnu/libvulkan.so.1",
        "/lib/x86_64-linux-gnu/libvulkan.so.1",
    ]
    .iter()
    .any(|p| Path::new(p).exists())
        || std::env::var_os("LD_LIBRARY_PATH").is_some_and(|paths| std::env::split_paths(&paths).any(|d| d.join("libvulkan.so.1").exists()))
}

/// Xid recentes do kernel, se o journal for legível: `(linhas, legível)`. Sem o nome do computador, que costuma levar o nome da pessoa.
fn recent_xid() -> (Vec<String>, bool) {
    let output = std::process::Command::new("journalctl")
        .args(["-k", "--since", "-60min", "--no-pager", "-q", "--no-hostname"])
        .output();
    match output {
        Ok(out) if out.status.success() => {
            let lines: Vec<String> = String::from_utf8_lossy(&out.stdout)
                .lines()
                .filter(|l| l.contains("NVRM: Xid"))
                .map(|l| l.chars().take(220).collect())
                .collect();
            let total = lines.len();
            (
                lines
                    .into_iter()
                    .rev()
                    .take(20)
                    .rev()
                    .collect::<Vec<_>>()
                    .into_iter()
                    .chain(
                        total
                            .gt(&20)
                            .then(|| fmt("... and {} older Xid line(s) in the last hour", &[&(total - 20)])),
                    )
                    .collect(),
                true,
            )
        }
        _ => (Vec::new(), false),
    }
}

/// Coleta o relatório inteiro (só leitura). `version` é a do programa que chama.
pub fn collect(version: &str) -> Report {
    let mut checks: Vec<Check> = Vec::new();
    let arch = std::env::consts::ARCH;
    checks.push(if arch == "x86_64" {
        Check::new("architecture", Status::Ok, arch.to_string(), "")
    } else {
        Check::new(
            "architecture",
            Status::Fail,
            fmt(
                "{} (the layer is x86_64/glibc only; a game of another architecture runs without effects and without an error)",
                &[&arch],
            ),
            tr("run the game on x86_64, or expect no effects"),
        )
    });
    let session = format!(
        "{} ({})",
        std::env::var("XDG_SESSION_TYPE").unwrap_or_else(|_| "?".into()),
        std::env::var("XDG_CURRENT_DESKTOP").unwrap_or_else(|_| "?".into())
    );
    checks.push(Check::new(
        "session",
        if session.starts_with('?') { Status::Warn } else { Status::Ok },
        session,
        "",
    ));

    let icds = count_icds();
    checks.push(match (loader_present(), icds) {
        (true, n) if n > 0 => Check::new("vulkan loader", Status::Ok, fmt("libvulkan present, {} ICD(s)", &[&n]), ""),
        (true, _) => Check::new(
            "vulkan loader",
            Status::Fail,
            tr("libvulkan present but no ICD (driver)").into(),
            tr("install the GPU Vulkan driver (or mesa-vulkan-drivers)"),
        ),
        (false, _) => Check::new(
            "vulkan loader",
            Status::Fail,
            tr("libvulkan.so.1 not found").into(),
            tr("install the vulkan-loader package"),
        ),
    });

    let manifest = crate::install::manifest_path();
    let library = crate::install::installed_library();
    checks.push(if crate::install::layer_installed() {
        Check::new(
            "layer installed",
            Status::Ok,
            fmt("manifest {} -> {}", &[&manifest.display(), &library.display()]),
            "",
        )
    } else if manifest.is_file() && library.is_file() {
        Check::new(
            "layer installed",
            Status::Warn,
            tr("manifest and library exist but are not the current copy").into(),
            tr("run 'lrctl setup' to update the installed layer"),
        )
    } else if manifest.is_file() {
        Check::new(
            "layer installed",
            Status::Fail,
            fmt("manifest exists but the library is missing: {}", &[&library.display()]),
            tr("run 'lrctl setup'"),
        )
    } else {
        Check::new(
            "layer installed",
            Status::Fail,
            tr("no layer manifest for this user").into(),
            tr("run 'lrctl setup' (or install from the panel/AppImage)"),
        )
    });

    let config = config::Config::load();
    checks.push(match &config.data_dir {
        Some(dir) if dir.is_dir() => Check::new("data folder", Status::Ok, dir.display().to_string(), ""),
        Some(dir) => Check::new(
            "data folder",
            Status::Fail,
            fmt("{} does not exist", &[&dir.display()]),
            tr("run 'lrctl config init'"),
        ),
        None => Check::new(
            "data folder",
            Status::Warn,
            tr("none chosen (repository defaults apply)").into(),
            tr("run 'lrctl config init' to create ~/.local/share/linux-reshade"),
        ),
    });
    match crate::compiler::Compiler::from_config(&config) {
        Ok(compiler) => {
            let effects = compiler.available().len();
            checks.push(if effects > 0 {
                Check::new("effect compiler", Status::Ok, fmt("{} effect(s) found", &[&effects]), "")
            } else {
                Check::new(
                    "effect compiler",
                    Status::Warn,
                    tr("compiler ready but no .fx effect found").into(),
                    tr("check 'lrctl config' effect folders"),
                )
            });
        }
        Err(why) => checks.push(Check::new(
            "effect compiler",
            Status::Fail,
            why,
            tr("reinstall, or check LINUX_RESHADE_RESOURCES"),
        )),
    }
    checks.push(if ipc::daemon_lock::is_running() {
        if crate::install::daemon_outdated() {
            Check::new(
                "daemon",
                Status::Warn,
                tr("running, but from an older build").into(),
                tr("run 'lrctl daemon-ensure'"),
            )
        } else {
            Check::new("daemon", Status::Ok, tr("running").into(), "")
        }
    } else {
        Check::new(
            "daemon",
            Status::Warn,
            tr("not running (effects are not compiled for new games/resolutions)").into(),
            tr("run 'lrctl daemon-ensure'"),
        )
    });

    let layers = ipc::live_layers().unwrap_or_default();
    if layers.is_empty() {
        checks.push(Check::new(
            "open games",
            Status::Warn,
            tr("no game with the layer active").into(),
            tr("open a game with LINUX_RESHADE=1 in its launch options"),
        ));
    } else {
        for layer in &layers {
            let game = if layer.status.app.is_empty() {
                layer.id.clone()
            } else {
                layer.status.app.clone()
            };
            let states: Vec<String> = layer
                .status
                .swapchains
                .iter()
                .map(|s| crate::layers::effect_text(&s.effect))
                .collect();
            let failed = layer
                .status
                .swapchains
                .iter()
                .any(|s| matches!(s.effect, ipc::EffectState::Failed(_) | ipc::EffectState::Unavailable(_)));
            let waiting = layer
                .status
                .swapchains
                .iter()
                .any(|s| matches!(s.effect, ipc::EffectState::Waiting));
            let skipped = layer
                .status
                .techniques
                .iter()
                .filter(|t| matches!(t.state, ipc::TechniqueState::Skipped(_)))
                .count();
            let depth = match layer.status.depth_diag.as_ref().and_then(|d| d.shadow.as_ref()) {
                Some(shadow) => fmt(
                    "; depth shadow {} margin {}",
                    &[&shadow.candidate_state, &(shadow.candidate_margin_milli as f32 / 1000.0)],
                ),
                None if layer.status.depth.is_empty() => String::new(),
                None => tr("; depth observed (old layer, no shadow)").into(),
            };
            checks.push(Check::new(
                &fmt("game {}", &[&game]),
                if failed {
                    Status::Fail
                } else if waiting || skipped > 0 {
                    Status::Warn
                } else {
                    Status::Ok
                },
                format!("{}{}", states.join(", "), depth),
                if failed {
                    tr("see 'lrctl layers' for the reason")
                } else if waiting {
                    tr("the daemon compiles the bundle for this resolution; if it stays waiting, check the daemon")
                } else if skipped > 0 {
                    tr("some techniques were skipped; see 'lrctl layers'")
                } else {
                    ""
                },
            ));
            if let Some(proton) = &layer.status.proton {
                if matches!(proton.kind, ipc::proton::Kind::Experimental) {
                    // Só avisa que as mudanças ficam para a próxima abertura quando o modo seguro está mesmo valendo.
                    let deferred = config.presets_dir.as_deref().is_some_and(|dir| crate::proton::assess_layer(dir, layer, proton).active);
                    checks.push(Check::new(
                        &fmt("proton {}", &[&game]),
                        if deferred { Status::Warn } else { Status::Ok },
                        fmt("detected as Proton Experimental ({})", &[&proton.detail]),
                        if deferred { tr("safe mode applies chain changes on the next opening; see 'lrctl proton'") } else { "" },
                    ));
                }
            }
        }
    }

    let (xid, xid_readable) = recent_xid();
    checks.push(if !xid_readable {
        Check::new(
            "recent Xid",
            Status::Warn,
            tr("kernel journal not readable here").into(),
            tr("check 'journalctl -k | grep \"NVRM: Xid\"' yourself"),
        )
    } else if xid.is_empty() {
        Check::new("recent Xid", Status::Ok, tr("none in the last hour").into(), "")
    } else {
        Check::new(
            "recent Xid",
            Status::Warn,
            fmt("{} Xid line(s) in the last hour (see export)", &[&xid.len()]),
            tr("attach 'lrctl doctor export' to the report"),
        )
    });

    let mut sections: Vec<(String, String)> = Vec::new();
    sections.push((
        "config".into(),
        crate::location::describe(&config, config::location_file(&|name| std::env::var_os(name)).as_deref()),
    ));
    sections.push(("layers".into(), crate::layers::render(&layers)));
    for layer in &layers {
        let diagnostic = ipc::DepthDiagnostic::from_status(layer.status.game_id(), &layer.status);
        let body = match ipc::read_depth_diagnostic(&layer.id) {
            Some(json) => format!("{}{json}", diagnostic.to_human()),
            None => diagnostic.to_human(),
        };
        sections.push((fmt("depth diagnostic {}", &[&layer.status.game_id()]), body));
    }
    if xid_readable {
        sections.push((
            "recent Xid (last hour)".into(),
            if xid.is_empty() {
                tr("none\n").into()
            } else {
                xid.join("\n") + "\n"
            },
        ));
    }
    Report {
        version: version.to_string(),
        checks,
        sections,
    }
}

/// Onde o export seria gravado por padrão (só para a prévia dizer; nada é gravado sem `--yes`).
pub fn default_export_path() -> PathBuf {
    std::env::current_dir()
        .unwrap_or_else(|_| PathBuf::from("."))
        .join("linux-reshade-diagnostic.txt")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn report() -> Report {
        Report {
            version: "1.2.3".into(),
            checks: vec![
                Check::new("architecture", Status::Ok, "x86_64".into(), ""),
                Check::new("daemon", Status::Warn, "not running".into(), "run 'lrctl daemon-ensure'"),
                Check::new("layer installed", Status::Fail, "missing".into(), "run 'lrctl setup'"),
            ],
            sections: vec![("config".into(), "data folder /home/aleph/.local/share/linux-reshade\n".into())],
        }
    }

    #[test]
    fn human_and_json_name_every_check_with_its_action() {
        let human = report().to_human();
        assert!(human.contains("[ok] architecture: x86_64"), "{human}");
        assert!(
            human.contains("[warn] daemon: not running") && human.contains("do: run 'lrctl daemon-ensure'"),
            "{human}"
        );
        assert!(human.contains("summary: 1 ok, 1 warning(s), 1 failure(s)"), "{human}");
        let json = report().to_json();
        assert!(
            json.contains("\"version\":1") && json.contains("\"name\":\"daemon\",\"status\":\"warn\""),
            "{json}"
        );
        assert!(json.contains("\"summary\":{\"ok\":1,\"warn\":1,\"fail\":1}"), "{json}");
    }

    #[test]
    fn redaction_removes_home_user_pid_and_long_ids() {
        let text = "data /home/aleph/.local/share/x layer-4321-998 (pid 4321) steam 76561198000000000 version 1.2.3 frame 123456";
        let (out, applied) = redact(text, Some(Path::new("/home/aleph")), Some("aleph"));
        assert!(
            !out.contains("aleph") && !out.contains("4321") && !out.contains("76561198000000000"),
            "{out}"
        );
        assert!(
            out.contains("~/.local/share/x") && out.contains("layer-<pid>-998") && out.contains("(pid <pid>)"),
            "{out}"
        );
        assert!(
            out.contains("version 1.2.3") && out.contains("frame 123456"),
            "número curto fica: {out}"
        );
        assert_eq!(applied, ["home path", "process id", "long numeric id"]);
        // A coluna PID da tabela de jogos, e um `(pid N)` que vem antes de um `layer-N`.
        let table = "JOGO  PID  RESOLUÇÃO\nJogo 2.exe  42  1920x1080  B8G8R8A8_UNORM  pronto\n\nchain of Jogo 2.exe (pid 42):\n  42. Efeito 1920x1080 aplicada\nlayer-42-7\n";
        let (out, applied) = redact(table, None, None);
        assert_eq!(out, "JOGO  PID  RESOLUÇÃO\nJogo 2.exe  <pid>  1920x1080  B8G8R8A8_UNORM  pronto\n\nchain of Jogo 2.exe (pid <pid>):\n  42. Efeito 1920x1080 aplicada\nlayer-<pid>-7\n");
        assert_eq!(applied, ["process id"]);
        // A linha de Xid do driver traz o pid do jogo; `pid=` sem número fica como está.
        let (out, applied) = redact("NVRM: Xid (PCI:0000:03:00): 69, pid=4321, name=Jogo.exe, Class Error\npid=? pid=42.", None, None);
        assert_eq!(out, "NVRM: Xid (PCI:0000:03:00): 69, pid=<pid>, name=Jogo.exe, Class Error\npid=? pid=<pid>.");
        assert_eq!(applied, ["process id"]);
        // Usuário fora do caminho de casa também some.
        let (out, applied) = redact("cache /mnt/dados/aleph/cache", None, Some("aleph"));
        assert_eq!(out, "cache /mnt/dados/<user>/cache");
        assert_eq!(applied, ["user name"]);
    }

    #[test]
    fn export_text_carries_the_sections() {
        let text = report().export_text();
        assert!(text.contains("== config ==") && text.contains("data folder"), "{text}");
    }
}
