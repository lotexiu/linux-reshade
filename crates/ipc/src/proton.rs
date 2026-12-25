//! Em qual Proton (se algum) um jogo está rodando, lido de `/proc` com confiança declarada.
//!
//! Quem lê é, de preferência, a própria layer (`/proc/self`): o pid que ela publica no id do
//! status pode ser o do contêiner da Steam (pressure-vessel), não o do host, então o daemon
//! ler `/proc/<pid>` pode olhar para outro processo ou para nenhum. O daemon/painel só usam
//! [`detect_pid`] como reserva (layer antiga, sem o campo no status), e com uma guarda de
//! identidade: se o cmdline daquele pid não menciona o executável do jogo, o resultado é
//! "desconhecido", nunca um chute sobre o processo errado.
//!
//! A classificação é uma função pura ([`classify`]) sobre os textos de `environ`, `cmdline` e
//! `maps`, para ser testável com fixtures. Sinais fortes são o nome da ferramenta num caminho
//! (`Proton - Experimental`, `GE-Proton11-7`, `Proton 9.0`) vindo de `STEAM_COMPAT_TOOL_PATHS`,
//! do cmdline ou do caminho de uma biblioteca do Wine já carregada (`winevulkan.so` etc. nos
//! maps). Sinais fracos (`SteamGameId`, variáveis `PROTON_*` soltas) nunca classificam sozinhos:
//! um jogo nativo da Steam também os tem. Sinais fortes conflitantes (Experimental no ambiente,
//! GE nos maps) viram "desconhecido" com a evidência dos dois lados. Cópia renomeada da
//! ferramenta não casa com os padrões estritos de nome e cai em Wine/desconhecido — é para isso
//! que existe o interruptor manual por jogo.
//!
//! A evidência guardada é só o sinal que casou (nome da variável e da ferramenta, biblioteca),
//! nunca o environ inteiro nem caminhos completos.

use std::io::{BufRead, BufReader, Read};

/// O que o jogo parece estar usando. `Unknown` é um resultado de verdade, não uma falha.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Kind {
    /// Detectado como Proton Experimental (o canal da Steam que se atualiza sozinho).
    Experimental,
    /// Detectado como GE-Proton.
    Ge,
    /// Outro Proton (versão numerada, Hotfix, Bleeding Edge, umu sem nome reconhecível...).
    OtherProton,
    /// Wine sem sinal de Proton (instalação própria, Lutris/Bottles com Wine puro...).
    Wine,
    /// Sem sinal de Wine/Proton, com as três fontes legíveis: jogo nativo.
    Native,
    /// Não deu para saber (sem permissão, processo sumiu, sinais fracos ou conflitantes).
    #[default]
    Unknown,
}

impl Kind {
    /// Código estável para o status/log (`experimental`, `ge`, ...).
    pub fn code(self) -> &'static str {
        match self {
            Kind::Experimental => "experimental",
            Kind::Ge => "ge",
            Kind::OtherProton => "other-proton",
            Kind::Wine => "wine",
            Kind::Native => "native",
            Kind::Unknown => "unknown",
        }
    }

    pub fn from_code(code: &str) -> Option<Self> {
        Some(match code {
            "experimental" => Kind::Experimental,
            "ge" => Kind::Ge,
            "other-proton" => Kind::OtherProton,
            "wine" => Kind::Wine,
            "native" => Kind::Native,
            "unknown" => Kind::Unknown,
            _ => return None,
        })
    }

    /// Nome para mostrar (texto-fonte em inglês; quem mostra traduz).
    pub fn label(self) -> &'static str {
        match self {
            Kind::Experimental => "Proton Experimental",
            Kind::Ge => "GE-Proton",
            Kind::OtherProton => "another Proton",
            Kind::Wine => "Wine (not Proton)",
            Kind::Native => "native (no Proton)",
            Kind::Unknown => "unknown",
        }
    }
}

/// Quanta confiança a evidência sustenta. O modo seguro automático só liga com `Medium` para
/// cima; `Low` é só para mostrar no diagnóstico.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default)]
pub enum Confidence {
    #[default]
    Low,
    Medium,
    High,
}

impl Confidence {
    pub fn code(self) -> &'static str {
        match self {
            Confidence::Low => "low",
            Confidence::Medium => "medium",
            Confidence::High => "high",
        }
    }

    pub fn from_code(code: &str) -> Option<Self> {
        Some(match code {
            "low" => Confidence::Low,
            "medium" => Confidence::Medium,
            "high" => Confidence::High,
            _ => return None,
        })
    }

    pub fn label(self) -> &'static str {
        match self {
            Confidence::Low => "low confidence",
            Confidence::Medium => "medium confidence",
            Confidence::High => "high confidence",
        }
    }
}

/// O resultado da detecção: o que parece ser, com que confiança, o nome da ferramenta quando
/// um caminho o revelou (`GE-Proton11-7`) e os sinais que casaram.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Detection {
    pub kind: Kind,
    pub confidence: Confidence,
    pub detail: String,
    pub evidence: Vec<String>,
}

impl Detection {
    pub fn unknown(evidence: Vec<String>) -> Self {
        Self { kind: Kind::Unknown, confidence: Confidence::Low, detail: String::new(), evidence }
    }

    /// Uma linha para log/diagnóstico, sem environ e sem caminho completo.
    pub fn summary(&self) -> String {
        let detail = if self.detail.is_empty() { String::new() } else { format!(" ({})", self.detail) };
        format!("detectado como {}{detail}, confiança {}; evidência: {}", self.kind.code(), self.confidence.code(), self.evidence.join("; "))
    }
}

/// O nome de ferramenta num caminho, se algum componente casa com os padrões conhecidos.
/// Estrito de propósito: cópia renomeada (`Proton - Experimental - copia`, `MeuProton`) não
/// casa, para não afirmar o que não se sabe.
fn tool_of_path(path: &str) -> Option<(Kind, String)> {
    for component in path.split(['/', '\\']) {
        let lower = component.to_ascii_lowercase();
        let kind = if lower == "proton - experimental" {
            Some(Kind::Experimental)
        } else if is_ge_name(&lower) {
            Some(Kind::Ge)
        } else if is_other_proton_name(&lower) {
            Some(Kind::OtherProton)
        } else {
            None
        };
        if let Some(kind) = kind {
            return Some((kind, component.to_string()));
        }
    }
    None
}

/// `GE-Proton11-7`, `GE-Proton9-20`, e o nome antigo `Proton-6.21-GE-2`.
fn is_ge_name(lower: &str) -> bool {
    if let Some(rest) = lower.strip_prefix("ge-proton") {
        // Depois do prefixo, só versão: dígitos, ponto, hífen (e um sufixo de arquitetura).
        // O sufixo sai antes: contando o hífen de `11-7-x86_64` como parte da versão, o nome das builds de hoje nunca casava.
        let version = ["-x86_64", "_x86_64"].iter().find_map(|suffix| rest.strip_suffix(suffix)).unwrap_or(rest);
        return version.starts_with(|c: char| c.is_ascii_digit()) && version.chars().all(|c| c.is_ascii_digit() || c == '.' || c == '-');
    }
    // Proton-6.21-GE-2: começa com proton-, tem -ge- e o resto é versão.
    lower.starts_with("proton-") && lower.contains("-ge-") && lower.chars().all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-')
}

/// `Proton 9.0`, `Proton Hotfix`, `Proton - Bleeding Edge`, `Proton-9.0`...
fn is_other_proton_name(lower: &str) -> bool {
    if matches!(lower, "proton hotfix" | "proton - bleeding edge" | "proton bleeding edge") {
        return true;
    }
    for prefix in ["proton ", "proton-"] {
        if let Some(rest) = lower.strip_prefix(prefix) {
            return !rest.is_empty() && rest.chars().all(|c| c.is_ascii_digit() || c == '.');
        }
    }
    false
}

/// Bibliotecas do Wine cuja presença nos maps prova um processo Wine (e diz o caminho de
/// janela: `winex11` × `winewayland`).
const WINE_LIBS: [&str; 5] = ["winevulkan", "winex11", "winewayland", "ntdll", "winebus"];

fn wine_lib_of(path: &str) -> Option<&'static str> {
    let file = path.rsplit(['/', '\\']).next().unwrap_or(path).to_ascii_lowercase();
    WINE_LIBS.iter().copied().find(|lib| file.starts_with(lib))
}

/// Classifica a partir dos textos crus. `None` numa fonte = não deu para ler (sem permissão,
/// processo sumiu); fonte vazia legível é `Some("")`.
pub fn classify(environ: Option<&str>, cmdline: Option<&str>, maps: Option<&str>) -> Detection {
    let mut evidence: Vec<String> = Vec::new();
    // Sinais fortes por fonte: (tipo, nome da ferramenta).
    let mut from_env: Option<(Kind, String)> = None;
    let mut from_cmd: Option<(Kind, String)> = None;
    let mut from_maps: Option<(Kind, String)> = None;
    let mut wine_lib: Option<&'static str> = None;
    let mut exe_in_cmdline = false;
    let mut weak: Vec<String> = Vec::new();

    if let Some(environ) = environ {
        for entry in environ.split(['\0', '\n']).filter(|e| !e.is_empty()) {
            let Some((key, value)) = entry.split_once('=') else { continue };
            match key {
                "STEAM_COMPAT_TOOL_PATHS" | "STEAM_COMPAT_TOOL_PATH" | "PROTONPATH" | "PROTON_PATH" => {
                    for path in value.split(':') {
                        if let Some(found) = tool_of_path(path) {
                            evidence.push(format!("{key}: {}", found.1));
                            from_env.get_or_insert(found);
                        }
                    }
                    if from_env.is_none() && !value.is_empty() {
                        weak.push(format!("{key} sem nome reconhecível"));
                    }
                }
                "UMU_ID" => weak.push("environ: UMU_ID (umu)".into()),
                "GAMEID" if value.to_ascii_lowercase().contains("umu") => weak.push("environ: GAMEID (umu)".into()),
                "SteamGameId" | "SteamAppId" => weak.push(format!("environ: {key}")),
                "STEAM_COMPAT_DATA_PATH" => weak.push("environ: STEAM_COMPAT_DATA_PATH".into()),
                "WINEPREFIX" | "WINELOADER" => weak.push(format!("environ: {key}")),
                _ if key.starts_with("PROTON_") => weak.push(format!("environ: {key}")),
                _ => {}
            }
        }
    }
    if let Some(cmdline) = cmdline {
        for arg in cmdline.split(['\0', '\n']).filter(|a| !a.is_empty()) {
            if arg.to_ascii_lowercase().ends_with(".exe") {
                exe_in_cmdline = true;
            }
            if let Some(found) = tool_of_path(arg) {
                evidence.push(format!("cmdline: {}", found.1));
                from_cmd.get_or_insert(found);
            }
        }
    }
    if let Some(maps) = maps {
        for line in maps.lines() {
            // O caminho é o sexto campo e pode conter espaços ("Proton - Experimental/..."):
            // pular os cinco primeiros campos e ficar com o resto da linha.
            let mut rest = line;
            for _ in 0..5 {
                rest = rest.trim_start();
                match rest.find(char::is_whitespace) {
                    Some(at) => rest = &rest[at..],
                    None => break,
                }
            }
            let path = rest.trim();
            if !path.starts_with('/') {
                continue;
            }
            if let Some(lib) = wine_lib_of(path) {
                if wine_lib.is_none() {
                    wine_lib = Some(lib);
                    evidence.push(format!("maps: {lib}"));
                }
                if let Some(found) = tool_of_path(path)
                    && from_maps.is_none()
                {
                    evidence.push(format!("maps: {} em {}", lib, found.1));
                    from_maps = Some(found);
                }
            }
        }
    }

    let strong: Vec<&(Kind, String)> = [&from_env, &from_cmd, &from_maps].into_iter().flatten().collect();
    let kinds: Vec<Kind> = {
        let mut kinds: Vec<Kind> = strong.iter().map(|(k, _)| *k).collect();
        kinds.sort_by_key(|k| k.code());
        kinds.dedup();
        kinds
    };
    if kinds.len() > 1 {
        // Ambiente diz uma ferramenta e o processo carregou outra: não escolher um lado.
        evidence.push("sinais fortes conflitantes".into());
        return Detection::unknown(evidence);
    }
    if let Some((kind, detail)) = strong.first() {
        // Alta: a biblioteca carregada confirma a ferramenta, ou duas fontes concordam.
        let confidence = if from_maps.is_some() || strong.len() >= 2 { Confidence::High } else { Confidence::Medium };
        return Detection { kind: *kind, confidence, detail: detail.clone(), evidence };
    }

    // Sem nome de ferramenta: Wine genérico, nativo ou desconhecido.
    evidence.extend(weak.iter().cloned());
    if wine_lib.is_some() {
        return Detection { kind: Kind::Wine, confidence: Confidence::High, detail: String::new(), evidence };
    }
    let umu = weak.iter().any(|w| w.contains("(umu)"));
    if umu {
        // umu roda builds de Proton; sem o nome da build, é "outro Proton" com confiança média.
        return Detection { kind: Kind::OtherProton, confidence: Confidence::Medium, detail: "umu".into(), evidence };
    }
    if exe_in_cmdline {
        evidence.push("cmdline: .exe".into());
        return Detection { kind: Kind::Wine, confidence: Confidence::Medium, detail: String::new(), evidence };
    }
    if environ.is_some() && cmdline.is_some() && maps.is_some() {
        evidence.push("sem sinais de Wine/Proton".into());
        return Detection { kind: Kind::Native, confidence: Confidence::Medium, detail: String::new(), evidence };
    }
    if evidence.is_empty() {
        evidence.push("não deu para ler /proc".into());
    }
    Detection::unknown(evidence)
}

fn read_capped(path: &std::path::Path, cap: u64) -> Option<String> {
    let file = std::fs::File::open(path).ok()?;
    let mut buf = Vec::new();
    file.take(cap).read_to_end(&mut buf).ok()?;
    Some(String::from_utf8_lossy(&buf).into_owned())
}

/// Os maps podem ter megabytes; só as linhas que podem conter sinal interessam.
fn read_maps(path: &std::path::Path) -> Option<String> {
    let file = std::fs::File::open(path).ok()?;
    let mut kept = String::new();
    for line in BufReader::new(file).lines().take(200_000) {
        let Ok(line) = line else { break };
        let lower = line.to_ascii_lowercase();
        if WINE_LIBS.iter().any(|lib| lower.contains(lib)) || lower.contains("proton") || lower.contains("compatibilitytools") {
            kept.push_str(&line);
            kept.push('\n');
            if kept.len() > 256 * 1024 {
                break;
            }
        }
    }
    Some(kept)
}

fn detect_in(proc_dir: &std::path::Path) -> Detection {
    let environ = read_capped(&proc_dir.join("environ"), 1024 * 1024);
    let cmdline = read_capped(&proc_dir.join("cmdline"), 256 * 1024);
    let maps = read_maps(&proc_dir.join("maps"));
    classify(environ.as_deref(), cmdline.as_deref(), maps.as_deref())
}

/// A detecção do próprio processo (o caminho da layer: sem problema de namespace de pid).
pub fn detect_self() -> Detection {
    detect_in(std::path::Path::new("/proc/self"))
}

/// A detecção de outro processo, com guarda de identidade: `expected_exe` é o executável que
/// a layer informou; se o cmdline daquele pid não o menciona, o pid provavelmente é de outro
/// namespace (contêiner da Steam) e o resultado é desconhecido.
pub fn detect_pid(pid: u32, expected_exe: Option<&str>) -> Detection {
    let dir = std::path::PathBuf::from(format!("/proc/{pid}"));
    if let Some(expected) = expected_exe.filter(|e| !e.is_empty()) {
        match read_capped(&dir.join("cmdline"), 256 * 1024) {
            Some(cmdline) if cmdline.to_ascii_lowercase().contains(&expected.to_ascii_lowercase()) => {}
            Some(_) => return Detection::unknown(vec![format!("pid {pid} não confere com o executável {expected} (outro namespace?)")]),
            None => return Detection::unknown(vec![format!("não deu para ler /proc/{pid}")]),
        }
    }
    detect_in(&dir)
}

#[cfg(test)]
mod tests {
    use super::*;

    const EXP_ENV: &str = "SteamGameId=123\0STEAM_COMPAT_TOOL_PATHS=/home/u/.steam/steam/steamapps/common/SteamLinuxRuntime_sniper:/home/u/.steam/steam/steamapps/common/Proton - Experimental\0STEAM_COMPAT_DATA_PATH=/home/u/.steam/steam/steamapps/compatdata/123\0";
    const EXP_MAPS: &str = "7f00-7f10 r-xp 00000000 08:01 1 /home/u/.steam/steam/steamapps/common/Proton - Experimental/files/lib/wine/x86_64-unix/winevulkan.so\n7f20-7f30 r-xp 00000000 08:01 2 /home/u/.steam/steam/steamapps/common/Proton - Experimental/files/lib/wine/x86_64-unix/winex11.so\n";
    const GE_MAPS: &str = "7f00-7f10 r-xp 00000000 08:01 1 /home/u/.steam/steam/compatibilitytools.d/GE-Proton11-7/files/lib/wine/x86_64-unix/winevulkan.so\n";

    #[test]
    fn experimental_from_environ_and_maps_is_high_confidence() {
        let d = classify(Some(EXP_ENV), Some("Z:\\games\\Jogo.exe\0"), Some(EXP_MAPS));
        assert_eq!(d.kind, Kind::Experimental);
        assert_eq!(d.confidence, Confidence::High);
        assert_eq!(d.detail, "Proton - Experimental");
        assert!(d.evidence.iter().any(|e| e.contains("STEAM_COMPAT_TOOL_PATHS")), "{:?}", d.evidence);
        assert!(d.evidence.iter().any(|e| e.contains("winevulkan")), "{:?}", d.evidence);
        // A evidência não vaza o environ nem caminhos completos.
        assert!(!d.summary().contains("/home/u"), "{}", d.summary());
    }

    #[test]
    fn ge_from_compatibilitytools_maps_and_old_name() {
        let d = classify(Some("SteamGameId=1\0"), Some("Jogo.exe\0"), Some(GE_MAPS));
        assert_eq!((d.kind, d.confidence, d.detail.as_str()), (Kind::Ge, Confidence::High, "GE-Proton11-7"));
        // O nome real da pasta hoje, com a arquitetura, ao lado do runtime da Steam (visto no Slime Rancher 2).
        let arch = classify(Some("STEAM_COMPAT_TOOL_PATHS=/x/compatibilitytools.d/GE-Proton11-7-x86_64:/x/common/SteamLinuxRuntime_4\0"), None, None);
        assert_eq!((arch.kind, arch.detail.as_str()), (Kind::Ge, "GE-Proton11-7-x86_64"), "{arch:?}");
        assert!(is_ge_name("ge-proton9-20_x86_64") && !is_ge_name("ge-proton11-7-dxvk-exp") && !is_ge_name("ge-proton-x86_64"));
        let old = classify(Some("STEAM_COMPAT_TOOL_PATHS=/x/compatibilitytools.d/Proton-6.21-GE-2\0"), None, None);
        assert_eq!((old.kind, old.confidence), (Kind::Ge, Confidence::Medium));
    }

    #[test]
    fn numbered_proton_and_umu_are_other_proton() {
        let d = classify(Some("STEAM_COMPAT_TOOL_PATHS=/x/steamapps/common/Proton 9.0\0"), None, None);
        assert_eq!((d.kind, d.detail.as_str()), (Kind::OtherProton, "Proton 9.0"));
        let umu = classify(Some("GAMEID=umu-123\0UMU_ID=umu-123\0"), Some("Jogo.exe\0"), None);
        assert_eq!(umu.kind, Kind::OtherProton);
        // umu apontando para um GE nomeia o GE, não o umu.
        let umu_ge = classify(Some("GAMEID=umu-1\0PROTONPATH=/home/u/.local/share/umu/GE-Proton11-7\0"), None, None);
        assert_eq!(umu_ge.kind, Kind::Ge);
    }

    #[test]
    fn wine_without_proton_name_is_wine_not_a_guess() {
        let maps = "7f00-7f10 r-xp 0 08:01 1 /usr/lib/wine/x86_64-unix/winevulkan.so\n";
        let d = classify(Some("WINEPREFIX=/home/u/.wine\0"), Some("Jogo.exe\0"), Some(maps));
        assert_eq!((d.kind, d.confidence), (Kind::Wine, Confidence::High));
        let exe_only = classify(Some(""), Some("C:\\Jogo.exe\0"), Some(""));
        assert_eq!((exe_only.kind, exe_only.confidence), (Kind::Wine, Confidence::Medium));
    }

    #[test]
    fn renamed_or_ambiguous_tools_are_unknown_or_wine_never_experimental() {
        // Cópia renomeada: o nome não casa com o padrão estrito.
        let env = "STEAM_COMPAT_TOOL_PATHS=/x/Proton - Experimental - copia\0";
        let maps = "7f00-7f10 r-xp 0 08:01 1 /x/Proton - Experimental - copia/files/lib/winevulkan.so\n";
        let d = classify(Some(env), Some("Jogo.exe\0"), Some(maps));
        assert_eq!(d.kind, Kind::Wine, "renomeado não vira Experimental: {d:?}");
        let custom = classify(Some("STEAM_COMPAT_TOOL_PATHS=/x/compatibilitytools.d/MeuProton\0SteamGameId=1\0"), Some("/x/MeuProton/run\0"), None);
        assert_eq!(custom.kind, Kind::Unknown, "{custom:?}");
    }

    #[test]
    fn conflicting_strong_signals_are_unknown_with_both_evidences() {
        let d = classify(Some(EXP_ENV), Some("Jogo.exe\0"), Some(GE_MAPS));
        assert_eq!(d.kind, Kind::Unknown);
        assert!(d.evidence.iter().any(|e| e.contains("Proton - Experimental")), "{:?}", d.evidence);
        assert!(d.evidence.iter().any(|e| e.contains("GE-Proton11-7")), "{:?}", d.evidence);
    }

    #[test]
    fn weak_signals_alone_never_classify_and_unreadable_is_unknown() {
        // Jogo nativo da Steam também tem SteamGameId e pode ter PROTON_* nas opções.
        let weak = classify(Some("SteamGameId=123\0PROTON_LOG=1\0"), None, None);
        assert_eq!(weak.kind, Kind::Unknown);
        assert_eq!(classify(None, None, None).kind, Kind::Unknown);
        assert_eq!(classify(None, None, None).evidence, ["não deu para ler /proc"]);
    }

    #[test]
    fn native_needs_all_three_sources_readable() {
        let d = classify(Some("SteamGameId=123\0DISPLAY=:0\0"), Some("/usr/bin/vkcube\0"), Some("7f00-7f10 r-xp 0 08:01 1 /usr/lib/libvulkan.so.1\n"));
        assert_eq!((d.kind, d.confidence), (Kind::Native, Confidence::Medium));
        // Sem maps legíveis, ausência de sinal não prova nativo.
        assert_eq!(classify(Some(""), Some("/usr/bin/vkcube\0"), None).kind, Kind::Unknown);
    }

    #[test]
    fn a_real_child_process_is_read_through_proc() {
        let mut child = std::process::Command::new("sleep")
            .arg("30")
            .env("STEAM_COMPAT_TOOL_PATHS", "/x/steamapps/common/Proton - Experimental")
            .spawn()
            .expect("sleep existe");
        // O `spawn` volta antes de o kernel publicar a linha de comando do filho: sem esperar, a guarda de identidade lia
        // o cmdline vazio e o teste falhava (172 de 200 vezes no Fedora 45).
        let cmdline = format!("/proc/{}/cmdline", child.id());
        for _ in 0..200 {
            if std::fs::read(&cmdline).is_ok_and(|c| c.starts_with(b"sleep")) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let d = detect_pid(child.id(), Some("sleep"));
        assert_eq!((d.kind, d.confidence), (Kind::Experimental, Confidence::Medium), "{d:?}");
        // Guarda de identidade: pid certo, executável errado = desconhecido, não o processo alheio.
        let wrong = detect_pid(child.id(), Some("RocketLeague"));
        assert_eq!(wrong.kind, Kind::Unknown);
        let _ = child.kill();
        let _ = child.wait();
        // Processo que sumiu: desconhecido.
        assert_eq!(detect_pid(child.id(), None).kind, Kind::Unknown);
    }

    #[test]
    fn detect_self_never_claims_experimental_for_the_test_process() {
        let d = detect_self();
        assert_ne!(d.kind, Kind::Experimental, "{d:?}");
    }
}
