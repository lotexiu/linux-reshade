//! O que se diz à layer sobre a profundidade de um jogo, por arquivos na pasta de estado: armar a observação, o pedido da pessoa (imagem, passe ou limpeza) e a política.

use super::*;

/// O marcador "este jogo precisa da profundidade" (`depth-arm-<jogo>`): o app de controle o cria quando o preset do
/// jogo tem efeitos que a usam, e a layer o lê ao criar o dispositivo (antes de o jogo criar as imagens), para armar a
/// observação sem a pessoa precisar de `LINUX_RESHADE_DEPTH=1`.
fn depth_arm_file(dir: &std::path::Path, game: &str) -> Option<PathBuf> {
    (!game.is_empty() && !game.starts_with('.') && !game.contains(['/', '\\', '\0'])).then(|| dir.join(format!("depth-arm-{game}")))
}

/// O aviso que vale para todos os jogos: o preset global usa profundidade. (Um id de jogo não começa com ponto.)
const DEPTH_ARM_ALL: &str = ".todos.depth";

/// O jogo deve abrir com a profundidade armada: pelo preset dele, ou pelo que vale para todos.
pub fn depth_arm_wanted_in(dir: &std::path::Path, game: &str) -> bool {
    depth_arm_file(dir, game).is_some_and(|f| private_file_exists(&f)) || private_file_exists(&dir.join(DEPTH_ARM_ALL))
}

pub fn depth_arm_wanted(game: &str) -> bool {
    depth_arm_wanted_in(&state_dir(), game)
}

/// Cria ou remove o marcador de um jogo; não mexe no disco se já está como se pede.
pub fn set_depth_arm_in(dir: &std::path::Path, game: &str, on: bool) -> io::Result<()> {
    depth_arm_file(dir, game).map_or(Ok(()), |file| set_marker(dir, &file, on))
}

/// O mesmo, para todos os jogos.
pub fn set_depth_arm_all_in(dir: &std::path::Path, on: bool) -> io::Result<()> {
    set_marker(dir, &dir.join(DEPTH_ARM_ALL), on)
}

fn set_marker(dir: &std::path::Path, file: &std::path::Path, on: bool) -> io::Result<()> {
    match (on, private_file_exists(file)) {
        (true, false) => {
            ensure_private_dir(dir)?;
            write_private_file(file, b"")
        }
        (false, true) => fs::remove_file(file),
        _ => Ok(()),
    }
}

pub fn set_depth_arm(game: &str, on: bool) -> io::Result<()> {
    set_depth_arm_in(&state_dir(), game, on)
}


/// Assinatura versionada de uma candidata de profundidade: o que ela é, não o handle nem a posição
/// na lista do quadro. Estável entre recriações da imagem (resize, troca de qualidade) enquanto
/// tamanho/formato/amostras/uso/mips/camadas forem os mesmos. `usage` é o uso ORIGINAL pedido pelo
/// jogo (antes de a layer acrescentar `SAMPLED`/`TRANSFER_SRC`), para a assinatura não depender de
/// a observação estar armada. Duas candidatas idênticas em tudo isso colidem: `occurrence` desempata
/// pela ordem em que aparecem no quadro (posição do primeiro passe); é o melhor desempate possível
/// sem handle — se as duas trocarem de ordem entre quadros, a escolha pode trocar junto, e o
/// diagnóstico mostra a ocorrência para isso ser visível.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct DepthSignature {
    pub width: u32,
    pub height: u32,
    /// `VkFormat` como número.
    pub format: i32,
    pub samples: u32,
    /// `VkImageUsageFlags` originais como número.
    pub usage: u32,
    pub mip_levels: u32,
    pub array_layers: u32,
    /// 1 = primeira candidata com esta assinatura no quadro, 2 = segunda idêntica, ...
    pub occurrence: u32,
}

impl DepthSignature {
    /// Texto versionado (`sig1:1920x1080:f129:s4:u32:m1:l1#1`): vai no `game.ini`, no pedido para a
    /// layer e no diagnóstico. Versão nova de assinatura ganha prefixo novo; leitor antigo ignora.
    pub fn text(&self) -> String {
        format!("sig1:{}x{}:f{}:s{}:u{}:m{}:l{}#{}", self.width, self.height, self.format, self.samples, self.usage, self.mip_levels, self.array_layers, self.occurrence)
    }

    pub fn parse(text: &str) -> Option<Self> {
        let rest = text.trim().strip_prefix("sig1:")?;
        let (rest, occurrence) = match rest.split_once('#') {
            Some((r, o)) => (r, o.parse::<u32>().ok().filter(|n| *n > 0)?),
            None => (rest, 1),
        };
        let mut parts = rest.split(':');
        let (width, height) = parts.next()?.split_once('x')?;
        let field = |parts: &mut std::str::Split<'_, char>, prefix: char| parts.next()?.strip_prefix(prefix)?.parse::<i64>().ok();
        let sig = DepthSignature {
            width: width.parse().ok().filter(|n: &u32| *n > 0)?,
            height: height.parse().ok().filter(|n: &u32| *n > 0)?,
            format: i32::try_from(field(&mut parts, 'f')?).ok()?,
            samples: u32::try_from(field(&mut parts, 's')?).ok().filter(|n| *n > 0)?,
            usage: u32::try_from(field(&mut parts, 'u')?).ok()?,
            mip_levels: u32::try_from(field(&mut parts, 'm')?).ok().filter(|n| *n > 0)?,
            array_layers: u32::try_from(field(&mut parts, 'l')?).ok().filter(|n| *n > 0)?,
            occurrence,
        };
        parts.next().is_none().then_some(sig)
    }

    /// A mesma assinatura sem o desempate de ocorrência (para agrupar idênticas).
    pub fn base(&self) -> Self {
        Self { occurrence: 1, ..*self }
    }
}

/// O ponto do quadro onde a profundidade é copiada, como a pessoa pediu.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DepthCapture {
    #[default]
    Auto,
    Pass(u32),
    Clear(u32),
}

impl DepthCapture {
    pub fn text(self) -> &'static str {
        match self {
            DepthCapture::Auto => "auto",
            DepthCapture::Pass(_) => "pass",
            DepthCapture::Clear(_) => "clear",
        }
    }
}

/// A escolha de profundidade lembrada de um jogo, completa: candidata (por assinatura), ponto de
/// captura e orientação (reversed/upside-down) quando a pessoa as fixou. É o que vai no `game.ini`
/// (`depth=v1;sig=...;capture=clear:2;reversed=yes;upside=no`). O formato antigo
/// (`candidate:N`, `pass:N`, `clear:N`) continua legível: `candidate:N` vira `legacy_candidate` e
/// é migrado para assinatura na primeira vez em que a lista de candidatas do jogo aberto permite
/// resolver o número — sem perder a escolha se o jogo ainda não publicou candidatas.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct DepthChoiceRecord {
    pub signature: Option<DepthSignature>,
    pub capture: DepthCapture,
    pub reversed: Option<bool>,
    pub upside_down: Option<bool>,
    /// `candidate:N` antigo ainda não migrado.
    pub legacy_candidate: Option<u32>,
}

impl DepthChoiceRecord {
    pub fn is_auto(&self) -> bool {
        *self == Self::default()
    }

    /// Como se grava no `game.ini`; `None` para a automática (sem chave).
    pub fn text(&self) -> Option<String> {
        if self.is_auto() {
            return None;
        }
        // Sem assinatura nem orientação, o formato curto antigo continua valendo (legível por versões velhas).
        if self.signature.is_none() && self.reversed.is_none() && self.upside_down.is_none() {
            return match (self.legacy_candidate, self.capture) {
                (Some(n), DepthCapture::Auto) => Some(format!("candidate:{n}")),
                (None, DepthCapture::Pass(n)) => Some(format!("pass:{n}")),
                (None, DepthCapture::Clear(n)) => Some(format!("clear:{n}")),
                _ => None,
            };
        }
        let mut out = String::from("v1");
        if let Some(sig) = &self.signature {
            out.push_str(&format!(";sig={}", sig.text()));
        }
        if let Some(n) = self.legacy_candidate {
            out.push_str(&format!(";candidate={n}"));
        }
        match self.capture {
            DepthCapture::Auto => {}
            DepthCapture::Pass(n) => out.push_str(&format!(";capture=pass:{n}")),
            DepthCapture::Clear(n) => out.push_str(&format!(";capture=clear:{n}")),
        }
        if let Some(r) = self.reversed {
            out.push_str(if r { ";reversed=yes" } else { ";reversed=no" });
        }
        if let Some(u) = self.upside_down {
            out.push_str(if u { ";upside=yes" } else { ";upside=no" });
        }
        Some(out)
    }

    pub fn parse(text: &str) -> Option<Self> {
        let text = text.trim();
        if let Some(rest) = text.strip_prefix("v1;").or_else(|| (text == "v1").then_some("")) {
            let mut record = Self::default();
            for part in rest.split(';').filter(|p| !p.is_empty()) {
                let (key, value) = part.split_once('=')?;
                match key {
                    "sig" => record.signature = Some(DepthSignature::parse(value)?),
                    "candidate" => record.legacy_candidate = Some(value.parse::<u32>().ok().filter(|n| *n > 0)?),
                    "capture" => {
                        record.capture = match value.split_once(':') {
                            Some(("pass", n)) => DepthCapture::Pass(n.parse::<u32>().ok().filter(|n| *n > 0)?),
                            Some(("clear", n)) => DepthCapture::Clear(n.parse::<u32>().ok().filter(|n| *n > 0)?),
                            _ if value == "auto" => DepthCapture::Auto,
                            _ => return None,
                        }
                    }
                    "reversed" => record.reversed = Some(parse_yes_no(value)?),
                    "upside" => record.upside_down = Some(parse_yes_no(value)?),
                    _ => return None,
                }
            }
            return Some(record);
        }
        // Formato antigo.
        match DepthPick::parse(text)? {
            DepthPick::Auto => Some(Self::default()),
            DepthPick::Candidate(n) => Some(Self { legacy_candidate: Some(n), ..Self::default() }),
            DepthPick::Pass(n) => Some(Self { capture: DepthCapture::Pass(n), ..Self::default() }),
            DepthPick::Clear(n) => Some(Self { capture: DepthCapture::Clear(n), ..Self::default() }),
            DepthPick::Signature(sig) => Some(Self { signature: Some(sig), ..Self::default() }),
        }
    }

    /// Migra um `candidate:N` antigo para a assinatura da N-ésima candidata publicada (de 1).
    /// Devolve `true` se migrou; sem candidata correspondente, o registro fica como está.
    pub fn migrate_legacy(&mut self, signatures: &[DepthSignature]) -> bool {
        let Some(n) = self.legacy_candidate else { return false };
        let Some(sig) = signatures.get(n as usize - 1) else { return false };
        self.signature = Some(*sig);
        self.legacy_candidate = None;
        true
    }
}

fn parse_yes_no(value: &str) -> Option<bool> {
    match value {
        "yes" => Some(true),
        "no" => Some(false),
        _ => None,
    }
}

/// O pedido que a layer lê do arquivo `depth-pick-<id>`: candidata por assinatura (ou número
/// antigo) e ponto de captura podem coexistir — antes um excluía o outro no arquivo.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct DepthRequest {
    pub signature: Option<DepthSignature>,
    pub legacy_candidate: Option<u32>,
    pub capture: DepthCapture,
}

impl DepthRequest {
    pub fn is_auto(&self) -> bool {
        *self == Self::default()
    }
}

impl From<DepthChoiceRecord> for DepthRequest {
    fn from(record: DepthChoiceRecord) -> Self {
        Self { signature: record.signature, legacy_candidate: record.legacy_candidate, capture: record.capture }
    }
}

/// O pedido da pessoa para a profundidade de um jogo: a layer lê o arquivo `depth-pick-<id da layer>` (ver `docs/arquitetura/depth.md`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DepthPick {
    /// A heurística da layer.
    #[default]
    Auto,
    /// A N-ésima candidata (de 1) da lista que a layer publica. Formato antigo: o painel novo pede por assinatura.
    Candidate(u32),
    /// A candidata desta assinatura (estável entre recriações e sessões).
    Signature(DepthSignature),
    /// A profundidade logo depois do N-ésimo passe (de 1) que a desenha: a layer faz uma cópia nesse ponto.
    Pass(u32),
    /// A profundidade logo antes da N-ésima limpeza (de 1) dela no quadro, como o "copiar antes de limpar" do ReShade.
    Clear(u32),
}

impl DepthPick {
    /// Como se grava no `game.ini` (`pass:2`, `candidate:1`); `None` para a automática.
    pub fn text(self) -> Option<String> {
        match self {
            DepthPick::Auto => None,
            DepthPick::Candidate(n) => Some(format!("candidate:{n}")),
            DepthPick::Signature(sig) => DepthChoiceRecord { signature: Some(sig), ..DepthChoiceRecord::default() }.text(),
            DepthPick::Pass(n) => Some(format!("pass:{n}")),
            DepthPick::Clear(n) => Some(format!("clear:{n}")),
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        if text.trim().starts_with("v1") {
            let record = DepthChoiceRecord::parse(text)?;
            return Some(match (record.signature, record.legacy_candidate, record.capture) {
                (Some(sig), _, _) => DepthPick::Signature(sig),
                (None, Some(n), _) => DepthPick::Candidate(n),
                (None, None, DepthCapture::Pass(n)) => DepthPick::Pass(n),
                (None, None, DepthCapture::Clear(n)) => DepthPick::Clear(n),
                (None, None, DepthCapture::Auto) => DepthPick::Auto,
            });
        }
        let (kind, n) = text.trim().split_once(':')?;
        let n: u32 = n.trim().parse().ok().filter(|n| *n > 0)?;
        match kind.trim() {
            "candidate" => Some(DepthPick::Candidate(n)),
            "pass" => Some(DepthPick::Pass(n)),
            "clear" => Some(DepthPick::Clear(n)),
            _ => None,
        }
    }
}

fn depth_pick_file(dir: &std::path::Path, layer_id: &str) -> Option<PathBuf> {
    (!layer_id.is_empty() && !layer_id.contains(['/', '\\', '\0'])).then(|| dir.join(format!("depth-pick-{layer_id}")))
}

pub fn set_depth_request_in(dir: &std::path::Path, layer_id: &str, request: DepthRequest) -> io::Result<()> {
    let Some(path) = depth_pick_file(dir, layer_id) else { return Ok(()) };
    if request.is_auto() {
        return match fs::remove_file(&path) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        };
    }
    let mut text = String::new();
    if let Some(sig) = &request.signature {
        text.push_str(&format!("signature={}\n", sig.text()));
    }
    if let Some(n) = request.legacy_candidate {
        text.push_str(&format!("candidate={n}\n"));
    }
    match request.capture {
        DepthCapture::Auto => {}
        DepthCapture::Pass(n) => text.push_str(&format!("pass={n}\n")),
        DepthCapture::Clear(n) => text.push_str(&format!("clear={n}\n")),
    }
    ensure_private_dir(dir)?;
    write_private_file(&path, text.as_bytes())
}

pub fn set_depth_request(layer_id: &str, request: DepthRequest) -> io::Result<()> {
    set_depth_request_in(&state_dir(), layer_id, request)
}

/// O pedido completo que a layer lê (assinatura/número antigo + ponto de captura).
pub fn depth_request_in(dir: &std::path::Path, layer_id: &str) -> DepthRequest {
    let Some(path) = depth_pick_file(dir, layer_id) else { return DepthRequest::default() };
    let text = read_control_file(&path, 1024).unwrap_or_default();
    let mut request = DepthRequest::default();
    for line in text.lines() {
        match line.split_once('=') {
            Some(("signature", v)) => request.signature = DepthSignature::parse(v),
            Some(("candidate", n)) => request.legacy_candidate = n.trim().parse::<u32>().ok().filter(|n| *n > 0),
            Some(("pass", n)) => {
                if let Some(n) = n.trim().parse::<u32>().ok().filter(|n| *n > 0) {
                    request.capture = DepthCapture::Pass(n);
                }
            }
            Some(("clear", n)) => {
                if let Some(n) = n.trim().parse::<u32>().ok().filter(|n| *n > 0) {
                    request.capture = DepthCapture::Clear(n);
                }
            }
            _ => {}
        }
    }
    request
}

pub fn depth_request(layer_id: &str) -> DepthRequest {
    depth_request_in(&state_dir(), layer_id)
}

pub fn set_depth_pick_in(dir: &std::path::Path, layer_id: &str, pick: DepthPick) -> io::Result<()> {
    let request = match pick {
        DepthPick::Auto => DepthRequest::default(),
        DepthPick::Candidate(n) => DepthRequest { legacy_candidate: Some(n), ..DepthRequest::default() },
        DepthPick::Signature(sig) => DepthRequest { signature: Some(sig), ..DepthRequest::default() },
        DepthPick::Pass(n) => DepthRequest { capture: DepthCapture::Pass(n), ..DepthRequest::default() },
        DepthPick::Clear(n) => DepthRequest { capture: DepthCapture::Clear(n), ..DepthRequest::default() },
    };
    set_depth_request_in(dir, layer_id, request)
}

pub fn set_depth_pick(layer_id: &str, pick: DepthPick) -> io::Result<()> {
    set_depth_pick_in(&state_dir(), layer_id, pick)
}

/// O que a pessoa pediu, na visão antiga de um pedido só (`Auto` se não há arquivo). Com assinatura
/// e ponto de captura juntos, a assinatura manda nesta visão; quem precisa dos dois usa
/// [`depth_request_in`].
pub fn depth_pick_in(dir: &std::path::Path, layer_id: &str) -> DepthPick {
    let request = depth_request_in(dir, layer_id);
    match (request.signature, request.legacy_candidate, request.capture) {
        (Some(sig), _, _) => DepthPick::Signature(sig),
        (None, Some(n), _) => DepthPick::Candidate(n),
        (None, None, DepthCapture::Pass(n)) => DepthPick::Pass(n),
        (None, None, DepthCapture::Clear(n)) => DepthPick::Clear(n),
        (None, None, DepthCapture::Auto) => DepthPick::Auto,
    }
}

/// Os ajustes de política da profundidade de um jogo (`split`, `copy`, `snapshot` = `on`/`off`), em `depth-policy-<id da layer>`: a layer os
/// lê de tempos em tempos e vale na hora, sem reiniciar o jogo. Chave ausente = o padrão da layer.
pub const DEPTH_POLICY_KEYS: [&str; 5] = ["split", "copy", "snapshot", "resignal", "upside"];

fn depth_policy_file(dir: &std::path::Path, layer_id: &str) -> Option<PathBuf> {
    (!layer_id.is_empty() && !layer_id.contains(['/', '\\', '\0'])).then(|| dir.join(format!("depth-policy-{layer_id}")))
}

/// Os ajustes escritos para a layer.
pub fn depth_policy_in(dir: &std::path::Path, layer_id: &str) -> Vec<(String, String)> {
    let Some(path) = depth_policy_file(dir, layer_id) else { return Vec::new() };
    read_control_file(&path, 4096)
        .unwrap_or_default()
        .lines()
        .filter_map(|l| l.split_once('='))
        .filter(|(k, _)| DEPTH_POLICY_KEYS.contains(&k.trim()))
        .map(|(k, v)| (k.trim().to_string(), v.trim().to_string()))
        .collect()
}

pub fn depth_policy(layer_id: &str) -> Vec<(String, String)> {
    depth_policy_in(&state_dir(), layer_id)
}

/// Muda um ajuste (`value` `None`: volta ao padrão da layer).
pub fn set_depth_policy_in(dir: &std::path::Path, layer_id: &str, key: &str, value: Option<&str>) -> io::Result<()> {
    let Some(path) = depth_policy_file(dir, layer_id) else { return Ok(()) };
    if !DEPTH_POLICY_KEYS.contains(&key) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, format!("{key}")));
    }
    // O valor vai para o arquivo como `chave=valor`: só `on`/`off`, sem injetar outras chaves.
    if let Some(v) = value
        && v != "on"
        && v != "off"
    {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, format!("{key}={v}")));
    }
    let mut entries = depth_policy_in(dir, layer_id);
    entries.retain(|(k, _)| k != key);
    if let Some(v) = value {
        entries.push((key.to_string(), v.to_string()));
    }
    if entries.is_empty() {
        return match fs::remove_file(&path) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        };
    }
    ensure_private_dir(dir)?;
    write_private_file(&path, entries.iter().map(|(k, v)| format!("{k}={v}\n")).collect::<String>().as_bytes())
}

pub fn set_depth_policy(layer_id: &str, key: &str, value: Option<&str>) -> io::Result<()> {
    set_depth_policy_in(&state_dir(), layer_id, key, value)
}

pub fn depth_pick(layer_id: &str) -> DepthPick {
    depth_pick_in(&state_dir(), layer_id)
}

/// O diagnóstico de depth completo e versionado, para copiar e mandar junto de um relato: a layer
/// o escreve em `depth-diag-<id da layer>.json` (arquivo separado porque o status tem teto de
/// 8192 bytes) e o `lrctl depth diag` / botão do painel o leem. Sem arquivo (layer antiga), o
/// diagnóstico é montado do status estruturado, com o que ele tiver.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DepthDiagnostic {
    pub game: String,
    pub frame: u64,
    pub capture: String,
    pub since_frame: u64,
    pub state: String,
    pub margin_draws: i64,
    pub snapshot_age: Option<u32>,
    pub pre_transform: u32,
    pub submits: u64,
    pub candidates: Vec<crate::DepthStatus>,
    pub clears: Vec<crate::DepthClearStatus>,
    pub passes: Vec<crate::DepthPassStatus>,
    /// Transferências do quadro como linhas já formatadas (`blit src->dst offset... flip_y tela`).
    pub transfers: Vec<String>,
    /// Decisor shadow (fase 5): o que ele decidiria/absteria e os contadores contra a
    /// cascata. `None` numa layer antiga.
    pub shadow: Option<crate::DepthShadow>,
    /// Score do shadow por candidata, como linhas formatadas (componentes limitados),
    /// para calibrar os pesos com jogos rotulados depois.
    pub shadow_scores: Vec<String>,
}

fn json_escape(text: &str) -> String {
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
}

impl DepthDiagnostic {
    pub fn to_json(&self) -> String {
        let mut out = format!(
            "{{\"version\":1,\"game\":\"{}\",\"frame\":{},\"capture\":\"{}\",\"since_frame\":{},\"state\":\"{}\",\"margin_draws\":{},\"snapshot_age\":{},\"pre_transform\":{},\"submits\":{},\"candidates\":[",
            json_escape(&self.game),
            self.frame,
            json_escape(&self.capture),
            self.since_frame,
            json_escape(&self.state),
            self.margin_draws,
            self.snapshot_age.map_or_else(|| "null".to_string(), |v| v.to_string()),
            self.pre_transform,
            self.submits,
        );
        for (i, c) in self.candidates.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            out.push_str(&format!(
                "{{\"signature\":{},\"width\":{},\"height\":{},\"format\":{},\"samples\":{},\"draws\":{},\"vertices\":{},\"passes\":{},\"load\":\"{}\",\"store\":\"{}\",\"reversed\":{},\"chosen\":{},\"automatic\":{},\"unusable\":{},\"sampled\":{},\"layout\":{},\"greater\":{},\"less\":{},\"first_clear_milli\":{},\"area\":[{},{}],\"area_offset\":[{},{}],\"viewport_milli\":[{},{},{},{}],\"viewport_source\":\"{}\",\"viewport_changes\":{},\"colors\":\"{}\",\"clears\":{},\"scene_clears\":{},\"partial_clears\":{},\"stencil_only_clears\":{}}}",
                c.signature.map_or_else(|| "null".to_string(), |s| format!("\"{}\"", s.text())),
                c.width, c.height, c.format, c.samples, c.draws, c.vertices, c.passes,
                json_escape(&c.load), json_escape(&c.store),
                c.reversed.map_or_else(|| "null".to_string(), |v| v.to_string()),
                c.chosen, c.automatic,
                c.unusable.as_ref().map_or_else(|| "null".to_string(), |u| format!("\"{}\"", json_escape(u))),
                c.sampled, c.layout, c.greater, c.less,
                c.first_clear_milli.map_or_else(|| "null".to_string(), |v| v.to_string()),
                c.area.0, c.area.1, c.area_offset.0, c.area_offset.1,
                c.viewport_milli[0], c.viewport_milli[1], c.viewport_milli[2], c.viewport_milli[3],
                json_escape(&c.viewport_source), c.viewport_changes, json_escape(&c.colors),
                c.clears, c.scene_clears, c.partial_clears, c.stencil_only_clears,
            ));
        }
        out.push_str("],\"clears\":[");
        for (i, (number, c)) in self.clear_numbers().zip(&self.clears).enumerate() {
            if i > 0 {
                out.push(',');
            }
            out.push_str(&format!(
                "{{\"number\":{},\"draws_before\":{},\"splittable\":{},\"kind\":\"{}\",\"depth\":{},\"stencil\":{},\"partial\":{},\"counted\":{}}}",
                number.map_or_else(|| "null".to_string(), |n| n.to_string()),
                c.draws_before, c.splittable, json_escape(&c.kind), c.depth, c.stencil, c.partial, c.counted
            ));
        }
        out.push_str("],\"passes\":[");
        for (i, p) in self.passes.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            out.push_str(&format!(
                "{{\"draws\":{},\"indirect\":{},\"load\":\"{}\",\"store\":\"{}\",\"area\":[{},{}],\"area_offset\":[{},{}]}}",
                p.draws, p.indirect, json_escape(&p.load), json_escape(&p.store), p.area.0, p.area.1, p.area_offset.0, p.area_offset.1
            ));
        }
        out.push_str("],\"transfers\":[");
        for (i, t) in self.transfers.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            out.push_str(&format!("\"{}\"", json_escape(t)));
        }
        out.push_str("],\"shadow\":");
        match &self.shadow {
            None => out.push_str("null"),
            Some(s) => {
                let boolean = |b: Option<bool>| b.map_or_else(|| "null".to_string(), |v| v.to_string());
                out.push_str(&format!(
                    "{{\"candidate\":{},\"candidate_state\":\"{}\",\"candidate_margin_milli\":{},\"candidate_reason\":\"{}\",\"segment\":\"{}\",\"segment_state\":\"{}\",\"segment_margin_milli\":{},\"segment_reason\":\"{}\",\"reversed\":{},\"reversed_state\":\"{}\",\"reversed_margin_milli\":{},\"reversed_reason\":\"{}\",\"upside\":{},\"upside_state\":\"{}\",\"upside_margin_milli\":{},\"upside_reason\":\"{}\",\"color_path\":\"{}\",\"counters\":{{\"frames\":{},\"informative\":{},\"candidate_agree\":{},\"candidate_diverge\":{},\"candidate_abstain\":{},\"segment_agree\":{},\"segment_diverge\":{},\"segment_abstain\":{},\"reversed_agree\":{},\"reversed_diverge\":{},\"reversed_abstain\":{},\"upside_decided\":{},\"upside_abstain\":{},\"manual_frames\":{}}},\"candidate_scores\":[",
                    s.candidate.map_or_else(|| "null".to_string(), |sig| format!("\"{}\"", sig.text())),
                    json_escape(&s.candidate_state), s.candidate_margin_milli, json_escape(&s.candidate_reason),
                    json_escape(&s.segment), json_escape(&s.segment_state), s.segment_margin_milli, json_escape(&s.segment_reason),
                    boolean(s.reversed), json_escape(&s.reversed_state), s.reversed_margin_milli, json_escape(&s.reversed_reason),
                    boolean(s.upside), json_escape(&s.upside_state), s.upside_margin_milli, json_escape(&s.upside_reason),
                    json_escape(&s.color_path),
                    s.counters.frames, s.counters.informative, s.counters.candidate_agree, s.counters.candidate_diverge,
                    s.counters.candidate_abstain, s.counters.segment_agree, s.counters.segment_diverge, s.counters.segment_abstain,
                    s.counters.reversed_agree, s.counters.reversed_diverge, s.counters.reversed_abstain,
                    s.counters.upside_decided, s.counters.upside_abstain, s.counters.manual_frames,
                ));
                for (i, score) in self.shadow_scores.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    out.push_str(&format!("\"{}\"", json_escape(score)));
                }
                out.push_str("]}");
            }
        }
        out.push_str("}\n");
        out
    }

    /// O `N` de cada limpeza em `lrctl depth pick clear N` e em `capture=clear:N`. A layer só conta as que a regra dela enxerga; as outras
    /// (a do começo de um passe clássico, por exemplo) aparecem na lista sem número, porque não dá para pedi-las.
    fn clear_numbers(&self) -> impl Iterator<Item = Option<usize>> + '_ {
        self.clears.iter().scan(0, |counted, c| {
            *counted += usize::from(c.counted);
            Some(c.counted.then_some(*counted))
        })
    }

    /// A versão legível do mesmo diagnóstico (para colar num relato).
    pub fn to_human(&self) -> String {
        let mut out = format!(
            "depth diagnostic v1: game={} frame={} capture={} since_frame={} state={} margin_draws={} snapshot_age={} pre_transform={} submits={}\n",
            self.game,
            self.frame,
            self.capture,
            self.since_frame,
            self.state,
            self.margin_draws,
            self.snapshot_age.map_or_else(|| "none".to_string(), |v| v.to_string()),
            self.pre_transform,
            self.submits,
        );
        for (i, c) in self.candidates.iter().enumerate() {
            out.push_str(&format!(
                "candidate {}: {} {}x{} format={} samples={} draws={} vertices={} passes={} {}->{} reversed={:?} chosen={} automatic={} sampled={} layout={} greater={} less={} first_clear_milli={:?} area={}x{}+{},{} viewport_milli={:?}/{}x{} colors={} clears={}/{}/{}/{} unusable={:?}\n",
                i + 1,
                c.signature.map_or_else(|| "-".to_string(), |s| s.text()),
                c.width, c.height, c.format, c.samples, c.draws, c.vertices, c.passes, c.load, c.store, c.reversed,
                c.chosen, c.automatic, c.sampled, c.layout, c.greater, c.less, c.first_clear_milli,
                c.area.0, c.area.1, c.area_offset.0, c.area_offset.1, c.viewport_milli, c.viewport_source, c.viewport_changes,
                c.colors, c.clears, c.scene_clears, c.partial_clears, c.stencil_only_clears, c.unusable,
            ));
        }
        for (number, c) in self.clear_numbers().zip(&self.clears) {
            let number = number.map_or_else(|| "-".to_string(), |n| n.to_string());
            out.push_str(&format!("clear {number}: {} draws_before={} splittable={} depth={} stencil={} partial={} counted={}\n", c.kind, c.draws_before, c.splittable, c.depth, c.stencil, c.partial, c.counted));
        }
        for (i, p) in self.passes.iter().enumerate() {
            out.push_str(&format!("pass {}: draws={} indirect={} {}->{} area={}x{}+{},{}\n", i + 1, p.draws, p.indirect, p.load, p.store, p.area.0, p.area.1, p.area_offset.0, p.area_offset.1));
        }
        for t in &self.transfers {
            out.push_str(&format!("transfer: {t}\n"));
        }
        if let Some(s) = &self.shadow {
            out.push_str(&format!(
                "shadow: candidate={} state={} margin_milli={} reason={} segment={} state={} margin_milli={} reason={} reversed={:?} state={} margin_milli={} reason={} upside={:?} state={} margin_milli={} reason={} color_path={} counters=frames:{},informative:{},candidate_agree:{},candidate_diverge:{},candidate_abstain:{},segment_agree:{},segment_diverge:{},segment_abstain:{},reversed_agree:{},reversed_diverge:{},reversed_abstain:{},upside_decided:{},upside_abstain:{},manual:{}\n",
                s.candidate.map_or_else(|| "none".to_string(), |sig| sig.text()),
                s.candidate_state, s.candidate_margin_milli, s.candidate_reason,
                s.segment, s.segment_state, s.segment_margin_milli, s.segment_reason,
                s.reversed, s.reversed_state, s.reversed_margin_milli, s.reversed_reason,
                s.upside, s.upside_state, s.upside_margin_milli, s.upside_reason,
                s.color_path,
                s.counters.frames, s.counters.informative, s.counters.candidate_agree, s.counters.candidate_diverge,
                s.counters.candidate_abstain, s.counters.segment_agree, s.counters.segment_diverge, s.counters.segment_abstain,
                s.counters.reversed_agree, s.counters.reversed_diverge, s.counters.reversed_abstain,
                s.counters.upside_decided, s.counters.upside_abstain, s.counters.manual_frames,
            ));
            for score in &self.shadow_scores {
                out.push_str(&format!("shadow-score: {score}\n"));
            }
        }
        out
    }

    /// Monta do status estruturado (layer sem arquivo de diagnóstico).
    pub fn from_status(game: &str, status: &crate::LayerStatus) -> Self {
        let diag = status.depth_diag.clone().unwrap_or_default();
        Self {
            game: game.to_string(),
            frame: diag.frame,
            capture: diag.capture,
            since_frame: diag.since_frame,
            state: diag.state,
            margin_draws: diag.margin_draws,
            snapshot_age: diag.snapshot_age,
            pre_transform: diag.pre_transform,
            submits: diag.submits,
            candidates: status.depth.clone(),
            clears: status.depth_clears.clone(),
            passes: status.depth_pass_list.clone(),
            transfers: Vec::new(),
            shadow: diag.shadow,
            shadow_scores: Vec::new(),
        }
    }
}

fn depth_diag_file(dir: &std::path::Path, layer_id: &str) -> Option<PathBuf> {
    (!layer_id.is_empty() && !layer_id.contains(['/', '\\', '\0'])).then(|| dir.join(format!("depth-diag-{layer_id}.json")))
}

/// A layer grava o diagnóstico completo (JSON) ao lado do status.
pub fn write_depth_diagnostic_in(dir: &std::path::Path, layer_id: &str, diagnostic: &DepthDiagnostic) -> io::Result<()> {
    let Some(path) = depth_diag_file(dir, layer_id) else { return Ok(()) };
    ensure_private_dir(dir)?;
    write_private_file(&path, diagnostic.to_json().as_bytes())
}

/// O JSON do diagnóstico que a layer gravou, se houver.
pub fn read_depth_diagnostic_in(dir: &std::path::Path, layer_id: &str) -> Option<String> {
    let path = depth_diag_file(dir, layer_id)?;
    read_control_file(&path, 256 * 1024).filter(|t| t.starts_with('{'))
}

pub fn read_depth_diagnostic(layer_id: &str) -> Option<String> {
    read_depth_diagnostic_in(&state_dir(), layer_id)
}
