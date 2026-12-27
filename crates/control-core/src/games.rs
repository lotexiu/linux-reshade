//! Os presets dos jogos abertos: o vigia olha cada layer viva, acha o preset do jogo, monta o plano
//! ([`game_plan`](crate::game_plan)) e o publica no canal dela. Relê quando o arquivo do preset muda e
//! compila as etapas para cada resolução de cada swapchain do jogo.
//!
//! Quando um jogo tem preset (o dele ou o global), o plano manda sobre a escolha única de efeito (`lrctl use`).
//! O id do jogo é o nome do executável que a layer informa (`RocketLeague` para `RocketLeague.exe`, também sob
//! Proton) e, se ela não o souber, o nome da aplicação no Vulkan.
//!
//! É aqui que o modo seguro do Proton Experimental (ver [`crate::proton`]) é imposto: com ele
//! ativo para um jogo aberto, um plano novo cuja lista de etapas difere da publicada — macro,
//! técnica ligada/desligada, ordem, troca de preset, bundle recompilado no mesmo caminho,
//! perder o preset — não é publicado; fica pendente (marcador para o painel) e vale na próxima
//! abertura, quando a primeira publicação é a normal. Plano com as mesmas etapas e só valores
//! de uniform novos é publicado ao vivo: na layer, mesma assinatura só atualiza os uniforms,
//! sem recriar a cadeia. Desligar o modo seguro com pendente aplica na olhada seguinte.

use crate::analysis::{self, Feature};
use crate::compiler::{Compiler, Defines, Ensured, valid_name, variant_key};
use crate::game_plan;
use crate::util::modified;
use crate::watch::{Failures, Job};
use ipc::{EffectState, LiveLayer};
use preset::{Macros, Preset};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;
use std::time::SystemTime;
use i18n::{fmt};

/// O que já foi publicado para uma layer.
struct Published {
    game: String,
    file: PathBuf,
    modified: Option<SystemTime>,
    /// As etapas do plano publicado (`(modelo de caminho, técnica)`): é a assinatura que a
    /// layer compara para decidir recriar a cadeia ou só atualizar uniforms.
    steps: Vec<(String, String)>,
    /// Chave do que o modo seguro adiou (arquivo+carimbo+inversão, ou o motivo), para não
    /// remontar o mesmo plano a cada olhada nem repetir o aviso. `None`: nada pendente.
    deferred: Option<String>,
    /// Efeitos do plano (nome e definições com que foram compilados), para compilar em outras resoluções e para a
    /// poda do cache não os apagar.
    effects: Vec<(String, Defines)>,
    /// A profundidade invertida que valia quando o plano foi montado; mudou, remonta (a macro dos efeitos de profundidade muda).
    reversed: Option<bool>,
    /// O upside-down lembrado que valia quando o plano foi montado.
    upside_down: Option<bool>,
    /// A mudança de inversão vista e há quantos ticks seguidos: só vale depois de `REVERSED_TICKS` (a candidata escolhida pode
    /// piscar entre imagens de sentidos diferentes, e cada remontagem do plano refazia a cadeia do jogo).
    pending: (Option<bool>, u32),
}

const REVERSED_TICKS: u32 = 25;

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Report {
    /// `(jogo, etapas)` de cada plano publicado neste tick.
    pub published: Vec<(String, usize)>,
    pub compiled: Vec<Job>,
    /// `(jogo ou efeito, texto)`.
    pub warnings: Vec<(String, String)>,
    /// Jogos cuja mudança o modo seguro adiou neste tick (uma vez por mudança, para o log).
    pub deferred: Vec<String>,
    /// `(jogo, detecção, avaliação)` de cada layer vista pela primeira vez (para o log de
    /// diagnóstico registrar classificação, confiança e evidência uma vez por sessão).
    pub proton: Vec<(String, ipc::proton::Detection, crate::proton::Assessment)>,
}

/// A assinatura de um plano: as etapas sem os uniforms.
fn steps_of(plan: &ipc::Plan) -> Vec<(String, String)> {
    plan.steps.iter().map(|s| (s.template.clone(), s.technique.clone())).collect()
}

pub struct Games {
    presets_dir: PathBuf,
    /// Definições globais (`config.ini`), já lidas.
    global_macros: Macros,
    published: HashMap<String, Published>,
    /// Onde a layer lê o pedido de profundidade; `None` não aplica a escolha gravada no `game.ini` (testes).
    depth_dir: Option<PathBuf>,
    /// As layers (id) cuja escolha de profundidade gravada já foi aplicada.
    depth_applied: HashSet<String>,
    /// O preset (texto) do contador de desempenho acrescentado ao plano de cada jogo (`[OVERLAY]` do `config.ini`); `None` desligado.
    overlay: Option<String>,
    /// A detecção de Proton de cada layer, lida uma vez (a da layer, ou a reserva por pid).
    detections: HashMap<String, ipc::proton::Detection>,
    /// Se a profundidade de cada jogo é invertida, como a layer descobriu na última vez, e onde isso fica entre aberturas (`None`: não
    /// fica, nos testes).
    orientation: BTreeMap<String, bool>,
    orientation_file: Option<PathBuf>,
}

/// As resoluções em que a layer pode receber efeitos.
fn resolutions(layer: &LiveLayer) -> Vec<(u32, u32)> {
    let mut out: Vec<(u32, u32)> = layer
        .status
        .swapchains
        .iter()
        .filter(|s| !matches!(s.effect, EffectState::Unavailable(_)) && s.width > 0 && s.height > 0)
        .map(|s| (s.width, s.height))
        .collect();
    out.sort_unstable();
    out.dedup();
    out
}

impl Games {
    pub fn new(presets_dir: PathBuf) -> Self {
        Self { presets_dir, global_macros: Macros::new(), published: HashMap::new(), depth_dir: None, depth_applied: HashSet::new(), overlay: None, detections: HashMap::new(), orientation: BTreeMap::new(), orientation_file: None }
    }

    /// As definições de pré-processador globais (`NOME=VALOR,OUTRO`); valem para todos os efeitos, abaixo do preset.
    /// O contador de desempenho (`config::Overlay::preset_text`) a acrescentar ao plano de cada jogo.
    pub fn with_overlay(mut self, preset_text: Option<String>) -> Self {
        self.overlay = preset_text;
        self
    }

    pub fn with_global_macros(mut self, text: &str) -> Self {
        self.global_macros = preset::parse_macros(text);
        self
    }

    /// Passa a aplicar, ao ver um jogo pela primeira vez, a escolha de profundidade do `game.ini` (`depth=pass:2`) em `dir`.
    pub fn with_depth_dir(mut self, dir: PathBuf) -> Self {
        self.depth_dir = Some(dir);
        self
    }

    /// Passa a lembrar em `file` se a profundidade de cada jogo é invertida. A layer só descobre isso segundos depois de o jogo abrir:
    /// sem a lembrança, toda abertura publicava o plano duas vezes (a cadeia era montada, jogada fora e montada de novo) e, no modo
    /// seguro, a segunda publicação ficava "para a próxima abertura" em todas elas, então a orientação certa nunca valia.
    pub fn with_orientation_file(mut self, file: PathBuf) -> Self {
        if let Ok(note) = ini::Ini::load(&file) {
            let known = note.entries("reversed").into_iter().filter_map(|(game, value)| match value {
                "1" => Some((game.to_string(), true)),
                "0" => Some((game.to_string(), false)),
                _ => None,
            });
            self.orientation = known.collect();
        }
        self.orientation_file = Some(file);
        self
    }

    /// Anota a orientação que a layer descobriu (só escreve quando muda).
    fn remember_orientation(&mut self, game: &str, reversed: bool) {
        let Some(file) = &self.orientation_file else { return };
        if self.orientation.insert(game.to_string(), reversed) == Some(reversed) {
            return;
        }
        let mut note = ini::Ini::new();
        for (game, reversed) in &self.orientation {
            note.set("reversed", game, if *reversed { "1" } else { "0" });
        }
        let _ = note.save(file);
    }

    /// Os bundles que os planos publicados usam nos jogos abertos (o que a poda do cache não pode apagar).
    pub fn in_use(&self, layers: &[LiveLayer]) -> HashSet<(String, u32, u32)> {
        let mut used = HashSet::new();
        for layer in layers {
            let Some(p) = self.published.get(&layer.id) else { continue };
            for (name, defines) in &p.effects {
                let key = variant_key(name, defines);
                used.extend(layer.status.swapchains.iter().map(|s| (key.clone(), s.width, s.height)));
            }
        }
        used
    }

    /// Marca (em `dir`) os jogos cujo preset tem algum efeito que usa profundidade, e desmarca os outros: a layer arma a
    /// observação da profundidade ao abrir o jogo se o marcador existe. O que vale para todos (o preset global ou, sem ele, o efeito
    /// `chosen` do `lrctl use`) marca todos: um jogo que nunca teve preset não tem pasta aqui. Devolve os jogos marcados pelo preset deles.
    pub fn sync_depth_arm(&self, compiler: &Compiler, dir: &std::path::Path, chosen: Option<&str>, may_compile: bool) -> Vec<String> {
        // Compilar para analisar trava o vigia: só se permitido, e um efeito por vez.
        let mut budget = usize::from(may_compile);
        let mut reads_depth = |name: &str| {
            if !valid_name(name) {
                return false;
            }
            match analysis::load(compiler, name) {
                Some(info) => info.has(Feature::Depth),
                None if budget > 0 => {
                    budget -= 1;
                    analysis::ensure(compiler, name).has(Feature::Depth)
                }
                None => false,
            }
        };
        let mut preset_reads_depth = |path: &std::path::Path| {
            let Ok(bytes) = std::fs::read(path) else { return false };
            let preset = Preset::parse(&String::from_utf8_lossy(&bytes));
            game_plan::enabled_order(&preset).iter().filter_map(|id| id.file.as_deref()).any(|file| reads_depth(file.strip_suffix(".fx").unwrap_or(file)))
        };
        let mut armed = Vec::new();
        for entry in std::fs::read_dir(&self.presets_dir).into_iter().flatten().flatten() {
            let Some(game) = entry.file_name().to_str().map(str::to_string) else { continue };
            if !entry.path().is_dir() || !preset::game::valid_game_id(&game) {
                continue;
            }
            let needs = preset::game::find(&self.presets_dir, &game).is_some_and(|found| found.source == preset::game::Source::Game && preset_reads_depth(&found.path));
            let _ = ipc::set_depth_arm_in(dir, &game, needs);
            if needs {
                armed.push(game);
            }
        }
        let global = self.presets_dir.join(preset::game::GLOBAL_PRESET);
        let all = if global.is_file() { preset_reads_depth(&global) } else { chosen.is_some_and(&mut reads_depth) };
        let _ = ipc::set_depth_arm_all_in(dir, all);
        armed
    }

    /// Uma olhada: publica o plano de quem ainda não tem ou cujo preset mudou, e compila o que falta para as
    /// resoluções novas. `failures` é o mesmo registro do vigia (uma falha só se repete se o `.fx` mudar).
    pub fn tick(&mut self, compiler: &Compiler, state: &ipc::Writer, layers: &[LiveLayer], failures: &mut Failures) -> Report {
        let mut report = Report::default();
        // Layer que fechou com pendente: o marcador some (a próxima abertura publica o preset
        // como está no disco, que é onde a mudança adiada ficou gravada).
        let gone: Vec<String> = self.published.iter().filter(|(id, p)| p.deferred.is_some() && !layers.iter().any(|l| &l.id == *id)).map(|(_, p)| p.game.clone()).collect();
        for game in gone {
            self.set_pending(&game, None);
        }
        self.published.retain(|id, _| layers.iter().any(|l| &l.id == id));
        self.depth_applied.retain(|id| layers.iter().any(|l| &l.id == id));
        self.detections.retain(|id, _| layers.iter().any(|l| &l.id == id));
        for layer in layers {
            self.apply_depth_choice(layer);
            let first_sight = !self.detections.contains_key(&layer.id);
            let detection = self.detections.entry(layer.id.clone()).or_insert_with(|| crate::proton::detection_of(layer)).clone();
            let assessment = crate::proton::assess_layer(&self.presets_dir, layer, &detection);
            if first_sight {
                report.proton.push((layer.status.game_id().to_string(), detection, assessment.clone()));
            }
            self.tick_layer(compiler, state, layer, &assessment, failures, &mut report);
        }
        report
    }

    /// O marcador de pendente do painel (na pasta de estado, a mesma do pedido de profundidade).
    fn set_pending(&self, game: &str, layer_id: Option<&str>) {
        if let Some(dir) = &self.depth_dir {
            let _ = ipc::set_safe_pending_in(dir, game, layer_id);
        }
    }

    /// A primeira vez que se vê um jogo aberto: a escolha de profundidade gravada no `game.ini` vira o pedido que a layer lê
    /// (se a pessoa ainda não pediu outra coisa nesta sessão).
    fn apply_depth_choice(&mut self, layer: &LiveLayer) {
        let Some(dir) = &self.depth_dir else { return };
        let game = layer.status.game_id();
        let Some(mut record) = preset::game::depth_choice(&self.presets_dir, game).and_then(|t| ipc::DepthChoiceRecord::parse(&t)) else {
            self.depth_applied.insert(layer.id.clone());
            return;
        };
        // Migração do `candidate:N` antigo: resolve para a assinatura assim que a layer publica
        // candidatas e regrava o `game.ini` completo, sem perder ponto de captura nem orientação.
        let mut migrated = false;
        if record.legacy_candidate.is_some() {
            let signatures: Vec<ipc::DepthSignature> = layer.status.depth.iter().filter_map(|d| d.signature).collect();
            if record.migrate_legacy(&signatures) {
                migrated = true;
                let _ = preset::game::set_depth_choice(&self.presets_dir, game, record.text().as_deref());
            }
        }
        if self.depth_applied.contains(&layer.id) {
            return;
        }
        // Só marca aplicado quando não há migração pendente: sem candidatas ainda, tenta de novo
        // na próxima olhada (o pedido antigo já vale enquanto isso).
        if record.legacy_candidate.is_none() {
            self.depth_applied.insert(layer.id.clone());
        }
        // Pedido já existente é da pessoa nesta sessão — salvo o nosso, que acabou de migrar.
        if !migrated && !ipc::depth_request_in(dir, &layer.id).is_auto() {
            return;
        }
        let _ = ipc::set_depth_request_in(dir, &layer.id, record.into());
    }

    /// A escolha completa lembrada do jogo (assinatura/ponto/orientação), se houver.
    fn depth_record(&self, game: &str) -> ipc::DepthChoiceRecord {
        preset::game::depth_choice(&self.presets_dir, game).and_then(|t| ipc::DepthChoiceRecord::parse(&t)).unwrap_or_default()
    }

    fn tick_layer(&mut self, compiler: &Compiler, state: &ipc::Writer, layer: &LiveLayer, assessment: &crate::proton::Assessment, failures: &mut Failures, report: &mut Report) {
        let game = layer.status.game_id().to_string();
        let safe = assessment.active;
        let found = preset::game::find(&self.presets_dir, &game);
        let Some(found) = found else {
            // Perdeu o preset (apagado, ou game.ini mudou): a layer volta à escolha única.
            // Em modo seguro, tirar a cadeia também é recriar: adia como qualquer troca.
            if safe && (self.published.contains_key(&layer.id) || self.channel_plan(state, layer).is_some()) {
                if !self.published.contains_key(&layer.id)
                    && let Some(plan) = self.channel_plan(state, layer)
                {
                    self.published.insert(
                        layer.id.clone(),
                        Published { game: game.clone(), file: PathBuf::new(), modified: None, steps: steps_of(&plan), deferred: None, effects: Vec::new(), reversed: None, upside_down: None, pending: (None, 0) },
                    );
                }
                self.defer(layer, &game, "sem-preset".into(), report);
                return;
            }
            if self.published.remove(&layer.id).is_some() {
                self.set_pending(&game, None);
                if let Ok(channel) = state.channel(&layer.id) {
                    channel.clear_plan();
                }
            }
            return;
        };
        let resolutions = resolutions(layer);
        let Some(&(width, height)) = resolutions.first() else { return }; // ainda sem swapchain: a próxima olhada
        let stamp = modified(&found.path);
        let record = self.depth_record(&game);
        let detected = layer.status.depth.iter().find(|d| d.chosen).and_then(|d| d.reversed);
        let seen = record.reversed.or(detected);
        let upside_down = record.upside_down;
        let reversed = match self.published.get_mut(&layer.id) {
            Some(p) if p.reversed.is_some() && seen != p.reversed => {
                if seen.is_none() {
                    p.reversed
                } else {
                    p.pending = if p.pending.0 == seen { (seen, p.pending.1 + 1) } else { (seen, 1) };
                    if p.pending.1 >= REVERSED_TICKS { seen } else { p.reversed }
                }
            }
            Some(p) => {
                p.pending = (None, 0);
                seen
            }
            // Primeiro plano da abertura: enquanto a layer não descobriu, vale a orientação da última vez.
            None => seen.or_else(|| self.orientation.get(&game).copied()),
        };
        // A escolhida à mão já mora no `game.ini`; aqui só a que a layer descobriu e que passou pela espera acima.
        if record.reversed.is_none()
            && let Some(found) = detected.filter(|_| reversed == detected)
        {
            self.remember_orientation(&game, found);
        }
        // A chave do estado atual do preset: se é exatamente o que já foi adiado, não remontar.
        let key = format!("{}|{:?}|{:?}|{:?}", found.path.display(), stamp, reversed, upside_down);
        let already_deferred = safe && self.published.get(&layer.id).is_some_and(|p| p.deferred.as_deref() == Some(key.as_str()));
        // Desligar o modo seguro com pendente aplica na hora: força remontar e publicar.
        let apply_deferred = !safe && self.published.get(&layer.id).is_some_and(|p| p.deferred.is_some());
        let changed = apply_deferred || self.published.get(&layer.id).is_none_or(|p| p.file != found.path || p.modified != stamp || p.reversed != reversed || p.upside_down != upside_down);

        let mut republish = false;
        let mut plan = None;
        if changed && !already_deferred {
            let text = match std::fs::read(&found.path) {
                Ok(bytes) => String::from_utf8_lossy(&bytes).into_owned(),
                Err(e) => {
                    report.warnings.push((game.clone(), format!("{}: {e}", found.path.display())));
                    return;
                }
            };
            let _busy = ipc::busy_guard(); // a layer mostra o ícone de "processando" enquanto os efeitos compilam
            let preset = Preset::parse(&text);
            let mut built = game_plan::build(compiler, &preset, &self.global_macros, &game_plan::auto_depth_macros_oriented(reversed, upside_down), width, height);
            // O contador de desempenho entra por último (sobre o resultado dos outros efeitos), a menos que o preset já o tenha.
            if let Some(overlay) = &self.overlay
                && !game_plan::enabled_order(&preset).iter().any(|id| id.file.as_deref() == Some("FPSCounter.fx"))
            {
                let extra = game_plan::build(compiler, &Preset::parse(overlay), &Macros::new(), &Macros::new(), width, height);
                built.plan.steps.extend(extra.plan.steps);
                built.variants.extend(extra.variants);
                built.warnings.extend(extra.warnings);
            }
            report.warnings.extend(built.warnings.into_iter().map(|w| (game.clone(), w)));
            let new_steps = steps_of(&built.plan);
            // A linha de base: o plano já publicado nesta sessão; sem ele (daemon reiniciou com
            // o jogo aberto), o plano que já está no canal. Sem baseline, é a primeira
            // publicação da abertura e ela vai, mesmo em modo seguro.
            let baseline = match self.published.get(&layer.id) {
                Some(p) => Some(p.steps.clone()),
                None if safe => self.channel_plan(state, layer).map(|p| steps_of(&p)),
                None => None,
            };
            if safe && baseline.as_ref().is_some_and(|steps| *steps != new_steps) {
                // Recriaria a cadeia com o jogo aberto: grava o pendente e mantém o plano velho.
                // Os efeitos novos ficam registrados para a poda não apagar os bundles deles.
                let effects = built.variants.clone();
                let entry = self.published.entry(layer.id.clone()).or_insert_with(|| Published {
                    game: game.clone(),
                    file: found.path.clone(),
                    modified: stamp,
                    steps: baseline.clone().unwrap_or_default(),
                    deferred: None,
                    effects: Vec::new(),
                    reversed,
                    upside_down,
                    pending: (None, 0),
                });
                entry.effects = effects;
                self.defer(layer, &game, key, report);
            } else {
                let effects = built.variants.clone();
                self.published.insert(
                    layer.id.clone(),
                    Published { game: game.clone(), file: found.path.clone(), modified: stamp, steps: new_steps, deferred: None, effects, reversed, upside_down, pending: (None, 0) },
                );
                self.set_pending(&game, None);
                plan = Some(built.plan);
                republish = true;
            }
        }

        // Cada etapa em cada resolução do jogo (a primeira já foi compilada ao montar o plano).
        let _busy = ipc::busy_guard();
        let effects = self.published.get(&layer.id).map(|p| p.effects.clone()).unwrap_or_default();
        for (name, defines) in &effects {
            let variant = variant_key(name, defines);
            for &(w, h) in &resolutions {
                let job = Job { name: variant.clone(), width: w, height: h };
                if compiler.is_current(&variant, w, h) || failures.get(&job).is_some_and(|at| *at == compiler.source_modified(name)) {
                    continue;
                }
                // Bundle que já existia e recompilou (o `.fx` foi editado, ou `KeyReload`):
                // republicar faria a layer recarregar o bundle e recriar a cadeia. Bundle novo
                // (resolução nova) não recria nada que já esteja desenhando.
                let existed = compiler.bundle_dir(&variant, w, h).join("manifest.json").is_file();
                match compiler.ensure_with(name, w, h, defines) {
                    Ok(Ensured::Compiled(_)) => {
                        failures.remove(&job);
                        report.compiled.push(job);
                        if safe && existed && self.published.get(&layer.id).is_some_and(|p| p.deferred.is_none()) {
                            let key = format!("recompilado:{variant}:{w}x{h}:{:?}", compiler.source_modified(name));
                            self.defer(layer, &game, key, report);
                        } else if !(safe && existed) {
                            republish = true;
                        }
                    }
                    Ok(Ensured::Cached(_)) => {}
                    Err(e) => {
                        failures.insert(job.clone(), compiler.source_modified(name));
                        report.warnings.push((variant.clone(), format!("{w}x{h}: {e}")));
                    }
                }
            }
        }

        if republish && let Ok(channel) = state.channel(&layer.id) {
            // Sem plano novo (só bundles novos), publica o mesmo de novo para a layer relê-los.
            let plan = match plan {
                Some(p) => p,
                None => match channel.plan() {
                    ipc::PlanRead::Plan(p) => p,
                    _ => return,
                },
            };
            match channel.publish_plan(&plan) {
                Ok(()) => report.published.push((game.clone(), plan.steps.len())),
                Err(e) => report.warnings.push((game.clone(), fmt("could not publish the plan: {}", &[&e]))),
            }
        }
    }

    /// O plano que já está no canal da layer, se houver (baseline pós-restart do daemon).
    fn channel_plan(&self, state: &ipc::Writer, layer: &LiveLayer) -> Option<ipc::Plan> {
        match state.channel(&layer.id).ok()?.plan() {
            ipc::PlanRead::Plan(plan) => Some(plan),
            _ => None,
        }
    }

    /// Registra o adiamento: marcador para o painel e uma linha no relatório (só quando a
    /// chave muda, para o log não repetir a cada olhada).
    fn defer(&mut self, layer: &LiveLayer, game: &str, key: String, report: &mut Report) {
        let entry = self.published.entry(layer.id.clone()).or_insert_with(|| Published {
            game: game.to_string(),
            file: PathBuf::new(),
            modified: None,
            steps: Vec::new(),
            deferred: None,
            effects: Vec::new(),
            reversed: None,
            upside_down: None,
            pending: (None, 0),
        });
        if entry.deferred.as_deref() != Some(key.as_str()) {
            entry.deferred = Some(key);
            report.deferred.push(game.to_string());
        }
        self.set_pending(game, Some(&layer.id));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::compiler::testing::{calls, fake_with_bundles};
    use ipc::{LayerStatus, SwapchainStatus};
    use std::fs;
    use std::time::Duration;

    fn layer(app: &str, sizes: &[(u32, u32)]) -> LiveLayer {
        LiveLayer {
            id: format!("layer-{app}"),
            status: LayerStatus { perf: None,
                depth: Vec::new(), depth_passes: String::new(), depth_diag: None, depth_clears: Vec::new(), depth_pass_list: Vec::new(),
                techniques: Vec::new(),
                exe: String::new(), proton: None,
                app: app.into(),
                swapchains: sizes.iter().map(|&(w, h)| SwapchainStatus { width: w, height: h, format: 44, images: 3, effect: EffectState::Waiting }).collect(),
            },
        }
    }

    struct Env {
        f: crate::compiler::testing::Fake,
        state: ipc::Writer,
        presets: PathBuf,
    }

    fn env(name: &str) -> Env {
        let f = fake_with_bundles(name);
        let state = ipc::Writer::create_at(&f.root.join("state-dir/state")).unwrap();
        let presets = f.root.join("Presets");
        fs::create_dir_all(&presets).unwrap();
        Env { f, state, presets }
    }

    fn reader(e: &Env, layer: &str) -> ipc::ChannelReader {
        ipc::ChannelReader::open_in(&e.f.root.join("state-dir"), layer).unwrap().expect("canal criado")
    }

    #[test]
    fn publishes_the_game_preset_as_a_plan_and_compiles_every_resolution() {
        let e = env("games-publish");
        fs::create_dir_all(e.presets.join("Jogo")).unwrap();
        fs::write(e.presets.join("Jogo/game.ini"), "preset=Noturno.ini\n").unwrap();
        fs::write(e.presets.join("Jogo/Noturno.ini"), "Techniques=Sepia@Sepia.fx,Invert@Invert.fx\n\n[Sepia.fx]\nStrength=0.5\n").unwrap();
        fs::write(e.presets.join("preset.ini"), "Techniques=Invert@Invert.fx\n").unwrap();

        let layers = [layer("Jogo", &[(800, 600), (640, 480)])];
        let mut games = Games::new(e.presets.clone());
        let report = games.tick(&e.f.compiler, &e.state, &layers, &mut Failures::new());
        assert_eq!(report.published, vec![("Jogo".to_string(), 2)], "{report:?}");
        assert!(report.warnings.is_empty(), "{report:?}");
        for name in ["Sepia", "Invert"] {
            for (w, h) in [(800, 600), (640, 480)] {
                assert!(e.f.compiler.bundle_dir(name, w, h).join("manifest.json").is_file(), "{name} {w}x{h}");
            }
        }
        let ipc::PlanRead::Plan(plan) = reader(&e, "layer-Jogo").read_plan() else { panic!("sem plano") };
        assert_eq!(plan.steps.iter().map(|s| s.technique.as_str()).collect::<Vec<_>>(), ["Sepia", "Invert"], "o preset do jogo, não o global");
        assert_eq!(f32::from_le_bytes(plan.steps[0].uniforms[..4].try_into().unwrap()), 0.5);
        assert_eq!(games.in_use(&layers).len(), 4, "dois efeitos em duas resoluções");
    }

    #[test]
    fn the_performance_overlay_is_appended_last_to_each_games_plan_unless_the_preset_has_it() {
        let e = env("games-overlay");
        fs::write(e.presets.join("preset.ini"), "Techniques=Sepia@Sepia.fx\n").unwrap();
        let layers = [layer("Jogo", &[(800, 600)])];
        // O texto do config usa o FPSCounter; aqui o Invert faz o papel dele (o compilador de teste só conhece estes).
        let mut games = Games::new(e.presets.clone()).with_overlay(Some("Techniques=Invert@Invert.fx\n".into()));
        let report = games.tick(&e.f.compiler, &e.state, &layers, &mut Failures::new());
        assert!(report.warnings.is_empty(), "{report:?}");
        let ipc::PlanRead::Plan(plan) = reader(&e, "layer-Jogo").read_plan() else { panic!("sem plano") };
        assert_eq!(plan.steps.iter().map(|s| s.technique.as_str()).collect::<Vec<_>>(), ["Sepia", "Invert"], "o contador vem depois dos efeitos do preset");
        assert!(config::Overlay::default().preset_text().is_none(), "o contador e o ícone dependem do config.ini (o contador e o ícone são desligados de fábrica: o efeito do overlay custa passes de tela cheia)");
        let on = config::Overlay { enabled: true, busy: false, corner: 1, scale: 4, details: false };
        assert_eq!(on.preset_text().as_deref(), Some("Techniques=FPSCounter@FPSCounter.fx\n\n[FPSCounter.fx]\nCorner=1\nScale=4\nDetails=0\nShowStats=1\nShowBusy=0\n"));
        let only_busy = config::Overlay { busy: true, ..config::Overlay::default() };
        assert!(only_busy.preset_text().is_some_and(|t| t.contains("ShowStats=0") && t.contains("ShowBusy=1")), "só o ícone de processando também acrescenta o efeito");
    }

    #[test]
    fn macros_recompile_the_effect_and_each_combination_has_its_own_bundle() {
        let e = env("games-macros");
        fs::write(e.presets.join("preset.ini"), "PreprocessorDefinitions=QUALITY=1\nTechniques=Sepia@Sepia.fx,Invert@Invert.fx\n\n[Sepia.fx]\nPreprocessorDefinitions=FAST=2\n").unwrap();
        let layers = [layer("Jogo", &[(800, 600), (640, 480)])];
        let mut games = Games::new(e.presets.clone()).with_global_macros("QUALITY=0,GLOBAL=9");
        let report = games.tick(&e.f.compiler, &e.state, &layers, &mut Failures::new());
        assert!(report.warnings.is_empty(), "{report:?}");
        let calls = calls(&e.f);
        let sepia: Vec<_> = calls.iter().filter(|c| c.contains("/Sepia.fx")).collect();
        // Preset (QUALITY=1) vence o global (QUALITY=0); o efeito acrescenta FAST; o global sem conflito vale.
        assert!(sepia.iter().all(|c| c.contains("-D QUALITY=1") && c.contains("-D FAST=2") && c.contains("-D GLOBAL=9")), "{sepia:?}");
        let invert: Vec<_> = calls.iter().filter(|c| c.contains("/Invert.fx")).collect();
        assert!(invert.iter().all(|c| c.contains("-D QUALITY=1") && !c.contains("FAST")), "{invert:?}");
        assert_eq!(sepia.len(), 2, "uma compilação por resolução: {sepia:?}");

        // O plano aponta para os bundles das variantes, e a layer os resolve pelo modelo.
        let ipc::PlanRead::Plan(plan) = reader(&e, "layer-Jogo").read_plan() else { panic!("sem plano") };
        assert!(plan.steps[0].template.contains("Sepia.m") && plan.steps[1].template.contains("Invert.m"), "{plan:?}");
        for step in &plan.steps {
            assert!(std::path::PathBuf::from(step.template.replace("{W}", "800").replace("{H}", "600")).join("manifest.json").is_file(), "{}", step.template);
        }
        // Os bundles em uso não são apagados pela poda.
        assert_eq!(games.in_use(&layers).len(), 4);
    }

    #[test]
    fn editing_a_macro_publishes_a_plan_with_the_new_bundle() {
        let e = env("games-macro-edit");
        let file = e.presets.join("preset.ini");
        fs::write(&file, "Techniques=Sepia@Sepia.fx\n").unwrap();
        let layers = [layer("Jogo", &[(800, 600)])];
        let mut games = Games::new(e.presets.clone());
        let mut failures = Failures::new();
        games.tick(&e.f.compiler, &e.state, &layers, &mut failures);
        let channel = reader(&e, "layer-Jogo");
        let ipc::PlanRead::Plan(before) = channel.read_plan() else { panic!() };
        fs::write(&file, "PreprocessorDefinitions=Q=3\nTechniques=Sepia@Sepia.fx\n").unwrap();
        fs::File::options().write(true).open(&file).unwrap().set_modified(SystemTime::now() + Duration::from_secs(30)).unwrap();
        games.tick(&e.f.compiler, &e.state, &layers, &mut failures);
        let ipc::PlanRead::Plan(after) = channel.read_plan() else { panic!() };
        assert_ne!(before.steps[0].template, after.steps[0].template, "outra definição, outro bundle");
    }

    #[test]
    fn nothing_changes_while_the_preset_file_is_untouched() {
        let e = env("games-stable");
        fs::write(e.presets.join("preset.ini"), "Techniques=Invert@Invert.fx\n").unwrap();
        let layers = [layer("Jogo", &[(800, 600)])];
        let mut games = Games::new(e.presets.clone());
        let mut failures = Failures::new();
        assert_eq!(games.tick(&e.f.compiler, &e.state, &layers, &mut failures).published.len(), 1, "usa o preset global");
        let channel = reader(&e, "layer-Jogo");
        let generation = channel.plan_generation();
        let compiled = calls(&e.f).len();

        let again = games.tick(&e.f.compiler, &e.state, &layers, &mut failures);
        assert_eq!(again, Report::default());
        assert_eq!(channel.plan_generation(), generation, "não republica à toa");
        assert_eq!(calls(&e.f).len(), compiled);
    }

    #[test]
    fn editing_the_preset_republishes_and_a_new_resolution_compiles() {
        let e = env("games-edit");
        let file = e.presets.join("preset.ini");
        fs::write(&file, "Techniques=Invert@Invert.fx\n").unwrap();
        let mut games = Games::new(e.presets.clone());
        let mut failures = Failures::new();
        games.tick(&e.f.compiler, &e.state, &[layer("Jogo", &[(800, 600)])], &mut failures);
        let channel = reader(&e, "layer-Jogo");
        let g0 = channel.plan_generation();

        // O jogo muda de resolução: compila para ela e republica o mesmo plano.
        let bigger = [layer("Jogo", &[(800, 600), (1024, 768)])];
        let report = games.tick(&e.f.compiler, &e.state, &bigger, &mut failures);
        assert_eq!(report.compiled, vec![Job { name: "Invert".into(), width: 1024, height: 768 }]);
        assert_ne!(channel.plan_generation(), g0);

        // O usuário edita o preset (a data do arquivo muda): o plano novo é publicado.
        fs::write(&file, "Techniques=Sepia@Sepia.fx,Invert@Invert.fx\n").unwrap();
        fs::File::options().write(true).open(&file).unwrap().set_modified(SystemTime::now() + Duration::from_secs(60)).unwrap();
        let report = games.tick(&e.f.compiler, &e.state, &bigger, &mut failures);
        assert_eq!(report.published, vec![("Jogo".to_string(), 2)]);
        let ipc::PlanRead::Plan(plan) = channel.read_plan() else { panic!() };
        assert_eq!(plan.steps.len(), 2);
    }

    #[test]
    fn losing_the_preset_clears_the_plan() {
        let e = env("games-clear");
        let file = e.presets.join("preset.ini");
        fs::write(&file, "Techniques=Invert@Invert.fx\n").unwrap();
        let layers = [layer("Jogo", &[(800, 600)])];
        let mut games = Games::new(e.presets.clone());
        let mut failures = Failures::new();
        games.tick(&e.f.compiler, &e.state, &layers, &mut failures);
        let channel = reader(&e, "layer-Jogo");
        assert!(matches!(channel.read_plan(), ipc::PlanRead::Plan(_)));

        fs::remove_file(&file).unwrap();
        games.tick(&e.f.compiler, &e.state, &layers, &mut failures);
        assert_eq!(channel.read_plan(), ipc::PlanRead::None, "volta à escolha única");
    }

    #[test]
    fn a_game_without_any_preset_is_left_alone() {
        let e = env("games-none");
        let mut games = Games::new(e.presets.clone());
        let report = games.tick(&e.f.compiler, &e.state, &[layer("Jogo", &[(800, 600)])], &mut Failures::new());
        assert!(report.published.is_empty() && report.compiled.is_empty() && report.deferred.is_empty(), "{report:?}");
        assert_eq!(report.proton.len(), 1, "a classificação é registrada uma vez: {report:?}");
        assert!(ipc::ChannelReader::open_in(&e.f.root.join("state-dir"), "layer-Jogo").unwrap().is_none(), "nem cria canal");
    }

    #[test]
    fn a_layer_without_a_swapchain_waits() {
        let e = env("games-wait");
        fs::write(e.presets.join("preset.ini"), "Techniques=Invert@Invert.fx\n").unwrap();
        let mut games = Games::new(e.presets.clone());
        let mut failures = Failures::new();
        assert!(games.tick(&e.f.compiler, &e.state, &[layer("Jogo", &[])], &mut failures).published.is_empty());
        assert_eq!(games.tick(&e.f.compiler, &e.state, &[layer("Jogo", &[(100, 100)])], &mut failures).published.len(), 1);
    }

    #[test]
    fn depth_arm_marks_only_the_games_whose_preset_uses_depth() {
        let e = env("games-arm");
        for (game, techniques) in [("ComProf", "Depth@Depth.fx"), ("SemProf", "Sepia@Sepia.fx"), ("Global", "")] {
            fs::create_dir_all(e.presets.join(game)).unwrap();
            fs::write(e.presets.join(game).join("game.ini"), "preset=P.ini\n").unwrap();
            fs::write(e.presets.join(game).join("P.ini"), format!("Techniques={techniques}\n")).unwrap();
        }
        let dir = e.f.root.join("arm-dir");
        let games = Games::new(e.presets.clone());
        // Sem análise guardada e sem licença para compilar, nada é marcado (o vigia não pode travar).
        assert!(games.sync_depth_arm(&e.f.compiler, &dir, None, false).is_empty());
        for name in ["Depth", "Sepia"] {
            analysis::ensure(&e.f.compiler, name);
        }
        assert_eq!(games.sync_depth_arm(&e.f.compiler, &dir, None, false), ["ComProf"]);
        assert!(ipc::depth_arm_wanted_in(&dir, "ComProf") && !ipc::depth_arm_wanted_in(&dir, "SemProf"));

        // Trocar o preset desmarca (e o marcador não sobra).
        fs::write(e.presets.join("ComProf/P.ini"), "Techniques=Sepia@Sepia.fx\n").unwrap();
        assert!(games.sync_depth_arm(&e.f.compiler, &dir, None, false).is_empty());
        assert!(!ipc::depth_arm_wanted_in(&dir, "ComProf"));
    }

    /// Antes, um jogo sem preset próprio (que segue o global) nunca era marcado: o painel mandava reabrir o jogo, e reabrir não adiantava.
    #[test]
    fn depth_in_what_is_chosen_for_all_games_arms_a_game_without_a_preset() {
        let e = env("games-arm-all");
        let dir = e.f.root.join("arm-dir");
        let games = Games::new(e.presets.clone());
        for name in ["Depth", "Sepia"] {
            analysis::ensure(&e.f.compiler, name);
        }
        let armed = |chosen| {
            assert!(games.sync_depth_arm(&e.f.compiler, &dir, chosen, false).is_empty());
            ipc::depth_arm_wanted_in(&dir, "NuncaVisto")
        };
        assert!(!armed(None) && armed(Some("Depth")) && !armed(Some("Sepia")), "o efeito escolhido para todos");
        fs::create_dir_all(&e.presets).unwrap();
        fs::write(e.presets.join(preset::game::GLOBAL_PRESET), "Techniques=Depth@Depth.fx\n").unwrap();
        assert!(armed(None), "o preset global");
        fs::write(e.presets.join(preset::game::GLOBAL_PRESET), "Techniques=Sepia@Sepia.fx\n").unwrap();
        assert!(!armed(Some("Depth")), "o preset global manda sobre o efeito escolhido");
    }

    #[test]
    fn the_depth_choice_in_game_ini_becomes_the_layers_request_once() {
        let e = env("games-depth-choice");
        fs::create_dir_all(e.presets.join("Jogo")).unwrap();
        fs::write(e.presets.join("Jogo/game.ini"), "depth=pass:2\n").unwrap();
        let dir = e.f.root.join("pick-dir");
        let mut games = Games::new(e.presets.clone()).with_depth_dir(dir.clone());
        let live = [layer("Jogo", &[(8, 4)])];
        games.apply_depth_choice(&live[0]);
        assert_eq!(ipc::depth_pick_in(&dir, "layer-Jogo"), ipc::DepthPick::Pass(2));
        // A pessoa muda de ideia nesta sessão: não é sobrescrito de novo.
        ipc::set_depth_pick_in(&dir, "layer-Jogo", ipc::DepthPick::Candidate(1)).unwrap();
        games.apply_depth_choice(&live[0]);
        assert_eq!(ipc::depth_pick_in(&dir, "layer-Jogo"), ipc::DepthPick::Candidate(1));
        // `candidate:N` antigo migra para assinatura quando a layer publica candidatas, e o
        // game.ini é regravado completo sem perder a escolha.
        fs::create_dir_all(e.presets.join("Velho")).unwrap();
        fs::write(e.presets.join("Velho/game.ini"), "depth=candidate:1\n").unwrap();
        let mut migrating = Games::new(e.presets.clone()).with_depth_dir(dir.clone());
        let mut velho = layer("Velho", &[(8, 4)]);
        migrating.apply_depth_choice(&velho);
        assert_eq!(ipc::depth_pick_in(&dir, "layer-Velho"), ipc::DepthPick::Candidate(1), "sem candidatas, o número antigo vale");
        let sig = ipc::DepthSignature { width: 1920, height: 1080, format: 129, samples: 1, usage: 32, mip_levels: 1, array_layers: 1, occurrence: 1 };
        velho.status.depth = vec![ipc::DepthStatus { width: 1920, height: 1080, format: 129, signature: Some(sig), ..Default::default() }];
        migrating.apply_depth_choice(&velho);
        assert_eq!(ipc::depth_pick_in(&dir, "layer-Velho"), ipc::DepthPick::Signature(sig));
        assert_eq!(preset::game::depth_choice(&e.presets, "Velho").as_deref(), Some("v1;sig=sig1:1920x1080:f129:s1:u32:m1:l1#1"));
        // Sem escolha gravada, nada é pedido.
        let mut other = Games::new(e.presets.clone()).with_depth_dir(dir.clone());
        other.apply_depth_choice(&layer("Outro", &[(8, 4)]));
        assert_eq!(ipc::depth_pick_in(&dir, "layer-Outro"), ipc::DepthPick::Auto);
    }
    fn detected_layer(app: &str, kind: ipc::proton::Kind) -> LiveLayer {
        let mut l = layer(app, &[(800, 600)]);
        l.status.proton = Some(ipc::proton::Detection { kind, confidence: ipc::proton::Confidence::High, detail: String::new(), evidence: vec!["fixture".into()] });
        l
    }

    fn write_preset(e: &Env, text: &str, ahead_secs: u64) {
        let file = e.presets.join("Jogo/P.ini");
        fs::write(&file, text).unwrap();
        fs::File::options().write(true).open(&file).unwrap().set_modified(SystemTime::now() + Duration::from_secs(ahead_secs)).unwrap();
    }

    fn safe_env(name: &str, game_ini: &str) -> Env {
        let e = env(name);
        fs::create_dir_all(e.presets.join("Jogo")).unwrap();
        fs::write(e.presets.join("Jogo/game.ini"), game_ini).unwrap();
        fs::write(e.presets.join("Jogo/P.ini"), "Techniques=Sepia@Sepia.fx\n\n[Sepia.fx]\nStrength=0.5\n").unwrap();
        e
    }

    #[test]
    fn safe_mode_defers_a_macro_change_but_uniforms_still_apply_live() {
        let e = safe_env("games-safe", "preset=P.ini\nsafe_mode=on\n");
        let state_dir = e.f.root.join("state-dir");
        let mut games = Games::new(e.presets.clone()).with_depth_dir(state_dir.clone());
        let mut failures = Failures::new();
        let layers = [layer("Jogo", &[(800, 600)])];
        // A primeira publicação da abertura vai, mesmo em modo seguro.
        assert_eq!(games.tick(&e.f.compiler, &e.state, &layers, &mut failures).published.len(), 1);
        let channel = reader(&e, "layer-Jogo");
        let ipc::PlanRead::Plan(before) = channel.read_plan() else { panic!() };

        // Só uniform: mesmas etapas, publica ao vivo (a layer só atualiza os valores).
        write_preset(&e, "Techniques=Sepia@Sepia.fx\n\n[Sepia.fx]\nStrength=0.9\n", 30);
        let report = games.tick(&e.f.compiler, &e.state, &layers, &mut failures);
        assert_eq!(report.published.len(), 1, "{report:?}");
        assert!(report.deferred.is_empty());
        let ipc::PlanRead::Plan(uniform) = channel.read_plan() else { panic!() };
        assert_eq!(uniform.steps[0].template, before.steps[0].template);
        assert_ne!(uniform.steps[0].uniforms, before.steps[0].uniforms);

        // Macro: recriaria a cadeia. Adia, marca pendente e não republica.
        let generation = channel.plan_generation();
        write_preset(&e, "PreprocessorDefinitions=Q=3\nTechniques=Sepia@Sepia.fx\n\n[Sepia.fx]\nStrength=0.9\n", 60);
        let report = games.tick(&e.f.compiler, &e.state, &layers, &mut failures);
        assert!(report.published.is_empty(), "{report:?}");
        assert_eq!(report.deferred, ["Jogo"]);
        assert_eq!(channel.plan_generation(), generation, "o plano publicado não mudou");
        assert_eq!(ipc::safe_pending_in(&state_dir, "Jogo").as_deref(), Some("layer-Jogo"));
        // Olhada seguinte, sem mudança nova: nem remonta nem repete o aviso.
        let again = games.tick(&e.f.compiler, &e.state, &layers, &mut failures);
        assert!(again.published.is_empty() && again.deferred.is_empty(), "{again:?}");

        // Desligar o modo seguro aplica o pendente na hora e limpa o marcador.
        preset::game::set_safe_mode(&e.presets, "Jogo", preset::game::SafeMode::Off).unwrap();
        let report = games.tick(&e.f.compiler, &e.state, &layers, &mut failures);
        assert_eq!(report.published.len(), 1, "{report:?}");
        let ipc::PlanRead::Plan(after) = channel.read_plan() else { panic!() };
        assert_ne!(after.steps[0].template, before.steps[0].template, "a variante da macro nova");
        assert_eq!(ipc::safe_pending_in(&state_dir, "Jogo"), None);
    }

    #[test]
    fn detected_experimental_applies_live_in_auto_and_only_manual_on_defers() {
        let e = safe_env("games-safe-auto", "preset=P.ini\n");
        let mut games = Games::new(e.presets.clone());
        let mut failures = Failures::new();
        let layers = [detected_layer("Jogo", ipc::proton::Kind::Experimental)];
        let first = games.tick(&e.f.compiler, &e.state, &layers, &mut failures);
        assert_eq!(first.published.len(), 1);
        assert_eq!(first.proton.len(), 1, "classificação registrada na primeira olhada");
        assert!(!first.proton[0].2.active, "{:?}", first.proton);
        write_preset(&e, "PreprocessorDefinitions=Q=3\nTechniques=Sepia@Sepia.fx\n", 30);
        let report = games.tick(&e.f.compiler, &e.state, &layers, &mut failures);
        assert!(report.published.len() == 1 && report.deferred.is_empty(), "{report:?}");
        assert!(report.proton.is_empty(), "classificação só uma vez por sessão");
        // Ligado na mão, a próxima troca espera; de volta ao automático, ela vale na hora.
        preset::game::set_safe_mode(&e.presets, "Jogo", preset::game::SafeMode::On).unwrap();
        write_preset(&e, "PreprocessorDefinitions=Q=4\nTechniques=Sepia@Sepia.fx\n", 60);
        assert_eq!(games.tick(&e.f.compiler, &e.state, &layers, &mut failures).deferred, ["Jogo"]);
        preset::game::set_safe_mode(&e.presets, "Jogo", preset::game::SafeMode::Auto).unwrap();
        assert_eq!(games.tick(&e.f.compiler, &e.state, &layers, &mut failures).published.len(), 1);
    }

    #[test]
    fn ge_detection_does_not_defer_and_reopening_applies_the_pending_change() {
        let e = safe_env("games-safe-reopen", "preset=P.ini\nsafe_mode=on\n");
        let state_dir = e.f.root.join("state-dir");
        let mut games = Games::new(e.presets.clone()).with_depth_dir(state_dir.clone());
        let mut failures = Failures::new();
        let layers = [layer("Jogo", &[(800, 600)])];
        games.tick(&e.f.compiler, &e.state, &layers, &mut failures);
        write_preset(&e, "Techniques=Sepia@Sepia.fx,Invert@Invert.fx\n", 30);
        assert_eq!(games.tick(&e.f.compiler, &e.state, &layers, &mut failures).deferred, ["Jogo"]);
        // O jogo fecha e reabre (outra layer): a primeira publicação é a do preset novo.
        let mut reopened = layer("Jogo", &[(800, 600)]);
        reopened.id = "layer-Jogo-2".into();
        let report = games.tick(&e.f.compiler, &e.state, &[reopened], &mut failures);
        assert_eq!(report.published, [("Jogo".to_string(), 2)], "{report:?}");
        assert_eq!(ipc::safe_pending_in(&state_dir, "Jogo"), None, "marcador da sessão velha some");
    }

    /// O jogo aberto pela `opening`ª vez, com o que a layer já descobriu da profundidade.
    fn opened(opening: u32, reversed: Option<bool>) -> LiveLayer {
        let mut l = layer("Jogo", &[(800, 600)]);
        l.id = format!("layer-Jogo-{opening}");
        l.status.depth = vec![ipc::DepthStatus { chosen: true, reversed, ..Default::default() }];
        l
    }

    #[test]
    fn the_orientation_the_layer_found_is_used_from_the_start_of_the_next_opening() {
        let e = safe_env("games-orientation", "preset=P.ini\n");
        write_preset(&e, "Techniques=Depth@Depth.fx\n", 30);
        let file = e.f.root.join("cache/depth-orientation.ini");
        let mut failures = Failures::new();
        let first_step = |id: &str| {
            let ipc::PlanRead::Plan(plan) = reader(&e, id).read_plan() else { panic!("sem plano em {id}") };
            plan.steps[0].template.clone()
        };
        let mut games = Games::new(e.presets.clone()).with_orientation_file(file.clone());
        // Primeira vez deste jogo: o plano sai sem a orientação e é refeito quando a layer a descobre.
        assert_eq!(games.tick(&e.f.compiler, &e.state, &[opened(1, None)], &mut failures).published.len(), 1);
        let unknown = first_step("layer-Jogo-1");
        assert_eq!(games.tick(&e.f.compiler, &e.state, &[opened(1, Some(false))], &mut failures).published.len(), 1);
        let normal = first_step("layer-Jogo-1");
        assert_ne!(unknown, normal, "a macro da orientação muda o bundle");

        // Da segunda em diante, com o daemon reiniciado no meio: o primeiro plano já é o certo, e a descoberta não refaz nada.
        let mut games = Games::new(e.presets.clone()).with_orientation_file(file.clone());
        assert_eq!(games.tick(&e.f.compiler, &e.state, &[opened(2, None)], &mut failures).published.len(), 1);
        assert_eq!(first_step("layer-Jogo-2"), normal);
        assert!(games.tick(&e.f.compiler, &e.state, &[opened(2, Some(false))], &mut failures).published.is_empty(), "nada mudou");

        // O jogo mudou de orientação: vale depois da espera de sempre, e é a nova que fica.
        let flips: usize = (0..=REVERSED_TICKS).map(|_| games.tick(&e.f.compiler, &e.state, &[opened(2, Some(true))], &mut failures).published.len()).sum();
        assert_eq!(flips, 1);
        let mut games = Games::new(e.presets.clone()).with_orientation_file(file);
        games.tick(&e.f.compiler, &e.state, &[opened(3, None)], &mut failures);
        assert_eq!(first_step("layer-Jogo-3"), first_step("layer-Jogo-2"));
        assert_ne!(first_step("layer-Jogo-3"), normal);
    }

    #[test]
    fn in_safe_mode_the_orientation_waits_only_for_the_first_opening() {
        let e = safe_env("games-safe-orientation", "preset=P.ini\nsafe_mode=on\n");
        write_preset(&e, "Techniques=Depth@Depth.fx\n", 30);
        let state_dir = e.f.root.join("state-dir");
        let mut failures = Failures::new();
        let mut games = Games::new(e.presets.clone()).with_depth_dir(state_dir.clone()).with_orientation_file(e.f.root.join("cache/depth-orientation.ini"));
        games.tick(&e.f.compiler, &e.state, &[opened(1, None)], &mut failures);
        assert_eq!(games.tick(&e.f.compiler, &e.state, &[opened(1, Some(false))], &mut failures).deferred, ["Jogo"]);
        assert!(ipc::safe_pending_in(&state_dir, "Jogo").is_some());

        // "Vale na próxima abertura": sem a lembrança, ficava pendente de novo em toda abertura.
        games.tick(&e.f.compiler, &e.state, &[opened(2, None)], &mut failures);
        let report = games.tick(&e.f.compiler, &e.state, &[opened(2, Some(false))], &mut failures);
        assert!(report.deferred.is_empty() && report.published.is_empty(), "{report:?}");
        assert_eq!(ipc::safe_pending_in(&state_dir, "Jogo"), None);
    }

    #[test]
    fn a_daemon_restart_does_not_sneak_a_deferred_change_past_safe_mode() {
        let e = safe_env("games-safe-restart", "preset=P.ini\nsafe_mode=on\n");
        let layers = [layer("Jogo", &[(800, 600)])];
        let mut failures = Failures::new();
        Games::new(e.presets.clone()).tick(&e.f.compiler, &e.state, &layers, &mut failures);
        let channel = reader(&e, "layer-Jogo");
        let generation = channel.plan_generation();
        // Daemon novo (sem memória do que publicou), preset editado com o jogo aberto: a
        // baseline é o plano que já está no canal, e a troca continua adiada.
        write_preset(&e, "PreprocessorDefinitions=Q=3\nTechniques=Sepia@Sepia.fx\n", 30);
        let mut restarted = Games::new(e.presets.clone());
        let report = restarted.tick(&e.f.compiler, &e.state, &layers, &mut failures);
        assert_eq!(report.deferred, ["Jogo"], "{report:?}");
        assert_eq!(channel.plan_generation(), generation);
    }

    #[test]
    fn losing_the_preset_in_safe_mode_waits_for_the_next_opening() {
        let e = safe_env("games-safe-loss", "preset=P.ini\nsafe_mode=on\n");
        let layers = [layer("Jogo", &[(800, 600)])];
        let mut failures = Failures::new();
        let mut games = Games::new(e.presets.clone());
        games.tick(&e.f.compiler, &e.state, &layers, &mut failures);
        fs::remove_file(e.presets.join("Jogo/P.ini")).unwrap();
        fs::remove_file(e.presets.join("Jogo/game.ini")).unwrap();
        preset::game::set_safe_mode(&e.presets, "Jogo", preset::game::SafeMode::On).unwrap();
        let report = games.tick(&e.f.compiler, &e.state, &layers, &mut failures);
        assert_eq!(report.deferred, ["Jogo"], "{report:?}");
        assert!(matches!(reader(&e, "layer-Jogo").read_plan(), ipc::PlanRead::Plan(_)), "a cadeia continua até fechar");
    }
}
