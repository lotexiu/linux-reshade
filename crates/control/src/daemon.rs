//! Modo residente: registra os atalhos globais, aplica a ação de cada evento e, em paralelo, mantém
//! compilados os efeitos que os jogos abertos precisam.

use control_core::compiler::Compiler;
use crate::{backend, bindings};
use control_core::{action::Action, watch};
use shortcuts::{Context, Error};
use control_core::i18n::{fmt, tr};

/// Onde o daemon anota as teclas que registrou (id=tecla), para saber, na próxima vez, quais o sistema precisa esquecer.
fn registered_file(config: &config::Config) -> std::path::PathBuf {
    config.cache_dir.parent().unwrap_or(&config.cache_dir).join("shortcuts-bound.ini")
}

fn read_registered(file: &std::path::Path) -> Vec<(String, String)> {
    ini::Ini::load(file).map(|i| i.entries("bound").into_iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()).unwrap_or_default()
}

/// O sistema só usa a tecla sugerida na primeira vez que vê um atalho: o que mudou de tecla (ou perdeu a tecla) é esquecido
/// antes de registrar. Devolve quantos o sistema esqueceu.
fn forget_changed(previous: &[(String, String)], wanted: &[(String, String)]) -> usize {
    // Sem anotação de antes (versões que ainda não anotavam), vale a tecla de fábrica: a do ligar/desligar já estava registrada.
    let before = |id: &str| previous.iter().find(|(p, _)| p == id).map(|(_, t)| t.clone()).or_else(|| (id == "toggle-effects").then(|| config::default_key("KeyEffects").to_string()));
    let mut stale: Vec<String> = wanted.iter().filter(|(id, trigger)| before(id).is_some_and(|b| &b != trigger)).map(|(id, _)| id.clone()).collect();
    // O que não tem tecla agora (tivesse ou não antes): esquecê-lo é inofensivo se o sistema nem o conhecia. Os atalhos de técnica
    // que sumiram dos presets só aparecem na anotação de antes.
    let known = bindings::all_ids().into_iter().map(String::from).chain(previous.iter().map(|(id, _)| id.clone()));
    for id in known {
        if !wanted.iter().any(|(w, _)| *w == id) && !stale.contains(&id) {
            stale.push(id);
        }
    }
    let ids: Vec<&str> = stale.iter().map(String::as_str).collect();
    shortcuts_portal::forget(&ids)
}

/// As teclas soltas que ficaram anotadas (ver `shortcuts_portal::released`), só dos atalhos que não mudaram de tecla desde então: os que
/// mudaram foram esquecidos por `forget_changed`, e devolver a tecla antiga desfaria a troca.
fn read_released(file: &std::path::Path, previous: &[(String, String)], wanted: &[(String, String)]) -> Vec<(String, Vec<i32>)> {
    let Ok(ini) = ini::Ini::load(file) else { return Vec::new() };
    ini.entries("released")
        .into_iter()
        .filter(|(id, _)| wanted.iter().any(|w| w.0 == *id && previous.contains(w)))
        .map(|(id, keys)| (id.to_string(), keys.split(',').filter_map(|k| k.trim().parse().ok()).collect()))
        .collect()
}

fn write_released(file: &std::path::Path, released: &[(String, Vec<i32>)]) {
    let mut note = ini::Ini::new();
    for (id, keys) in released {
        note.set("released", id, &keys.iter().map(i32::to_string).collect::<Vec<_>>().join(","));
    }
    let _ = note.save(file);
}

/// Código de saída de `lrctl keys` quando a pessoa recusou o registro dos atalhos na janela do sistema.
pub const KEYS_DENIED: u8 = 42;

/// Código de saída de `lrctl keys` quando o sistema não oferece atalhos globais (sem portal
/// GlobalShortcuts: Sway/wlroots, COSMIC, GNOME antigo, X11). Sem um código à parte, o daemon
/// relançava o processo a cada segundo, para sempre, nesses ambientes.
pub const KEYS_UNAVAILABLE: u8 = 43;

/// Freio dos relançamentos do `lrctl keys`: cada morte rápida espera o dobro da anterior
/// (5 s, 10 s, 20 s, ...), com teto de 5 min. Um processo que viveu bastante (o portal caiu no
/// meio da sessão) zera a contagem, e abrir o painel tenta de novo na hora — é o sinal de que a
/// pessoa mexeu no ambiente. A recusa (`KEYS_DENIED`) continua sem relançamento até o painel abrir.
#[derive(Default)]
struct KeysRetry {
    failures: u32,
    retry_at: Option<std::time::Instant>,
    unavailable_logged: bool,
}

impl KeysRetry {
    /// Quanto esperar após a n-ésima morte seguida (n >= 1).
    fn delay(failures: u32) -> std::time::Duration {
        let secs = 5u64.checked_shl(failures.saturating_sub(1).min(6)).unwrap_or(300).min(300);
        std::time::Duration::from_secs(secs)
    }

    fn may_spawn(&self, now: std::time::Instant) -> bool {
        self.retry_at.is_none_or(|at| now >= at)
    }

    /// Registra uma morte (ou uma falha ao nascer) e devolve a espera até o próximo relançamento.
    /// `lived` é quanto o processo viveu; quem viveu >= 60 s não conta como falha seguida.
    fn on_failure(&mut self, now: std::time::Instant, lived: std::time::Duration) -> std::time::Duration {
        if lived >= std::time::Duration::from_secs(60) {
            self.failures = 0;
            self.unavailable_logged = false;
        }
        self.failures = self.failures.saturating_add(1);
        let delay = Self::delay(self.failures);
        self.retry_at = Some(now + delay);
        delay
    }

    /// O aviso "sem portal" sai uma vez por sequência de falhas, não a cada relançamento.
    fn log_unavailable_once(&mut self) -> bool {
        !std::mem::replace(&mut self.unavailable_logged, true)
    }

    fn reset(&mut self) {
        *self = Self::default();
    }
}

/// O processo dos atalhos (`lrctl keys`) enquanto algum jogo com a layer está aberto.
static KEYS_CHILD: std::sync::Mutex<Option<std::process::Child>> = std::sync::Mutex::new(None);

fn stop_keys() {
    if let Some(mut child) = KEYS_CHILD.lock().unwrap_or_else(|e| e.into_inner()).take() {
        let _ = child.kill();
        let _ = child.wait();
    }
}

/// O daemon: vigia os jogos (compila os efeitos que eles precisam) e liga os atalhos globais SÓ enquanto há um jogo com a
/// layer aberto. Registrar os atalhos o tempo todo tomava F1, F2... de todos os outros programas: o sistema entrega a tecla
/// ao daemon, não à janela em foco. Os atalhos moram num processo à parte (`lrctl keys`): ao encerrá-lo, o sistema os solta.
/// `LINUX_RESHADE_KEYS_ALWAYS=1` volta a registrá-los sempre.
pub fn run(state: &ipc::Writer) -> Result<(), Error> {
    // Um daemon só: o painel (AppImage) o inicia quando não há, e dois registrariam os atalhos em dobro.
    control_core::install::ensure_desktop_entry();
    let Some(lock) = ipc::daemon_lock::acquire() else {
        control_core::logln!("{}", tr("the daemon is already running; this one exits"));
        return Ok(());
    };
    // Diz de que build é: o painel troca o daemon que sobrou de uma versão anterior (ver `install::ensure_daemon_current`).
    if let Some(stamp) = std::env::current_exe().ok().and_then(|exe| ipc::daemon_lock::exe_stamp(&exe)) {
        ipc::daemon_lock::publish(&lock, &stamp);
    }
    let _lock = lock;
    // As cópias da layer que os apps Flatpak usam ficam em dia com a layer atual (em segundo plano: o `flatpak` leva alguns segundos).
    std::thread::spawn(|| {
        if control_core::flatpak::available() {
            for version in control_core::flatpak::refresh_stale_extensions() {
                control_core::logln!("{}", fmt("the layer of the Flatpak runtime {} was brought up to date", &[&version]));
            }
        }
    });
    let config = config::Config::load();
    let techs = config.presets_dir.as_deref().map(control_core::tech_keys::scan).unwrap_or_default();
    // A troca de tecla no painel vale na hora: o daemon reinicia a si mesmo ao ver o `config.ini` mudar.
    spawn_config_watch(&config, &techs);
    let always = std::env::var_os("LINUX_RESHADE_KEYS_ALWAYS").is_some_and(|v| v != "0");

    std::thread::scope(|scope| {
        // O vigia precisa do fx2spv; sem ele o atalho continua funcionando e só a compilação automática fica de fora.
        match Compiler::from_env() {
            Ok(compiler) => {
                control_core::logln!("{}", tr("watching the games with the layer: compiling the effects chosen by name for each resolution"));
                let config = config::Config::load();
                scope.spawn(move || watch::run(&compiler, state, config.presets_dir, &config.global_macros, &config.screenshot_dir));
            }
            Err(e) => control_core::elogln!("{}", fmt("warning: no automatic effect compilation ({})", &[&e])),
        }

        let exe = std::env::current_exe().map_err(|e| Error::Backend(e.to_string()))?;
        let mut missing_since: Option<std::time::Instant> = None;
        let (mut denied, mut panel_was_open) = (false, false);
        let (mut retry, mut spawned_at) = (KeysRetry::default(), None);
        loop {
            std::thread::sleep(std::time::Duration::from_secs(1));
            let present = true; let _ = always;
            let mut slot = KEYS_CHILD.lock().unwrap_or_else(|e| e.into_inner());
            let panel = ipc::panel_open();
            let mut exited = None;
            if slot.as_mut().is_some_and(|c| match c.try_wait().ok().flatten() {
                Some(status) => {
                    exited = status.code();
                    true
                }
                None => false,
            }) {
                *slot = None;
                let lived = spawned_at.take().map(|at: std::time::Instant| at.elapsed()).unwrap_or_default();
                match exited {
                    Some(code) if code == i32::from(KEYS_DENIED) => {
                        denied = true;
                        control_core::logln!("{}", tr("shortcut registration refused: it is asked again when the panel is opened"));
                    }
                    Some(code) if code == i32::from(KEYS_UNAVAILABLE) => {
                        // Sem portal GlobalShortcuts não adianta relançar a cada segundo: espera
                        // crescente (o portal pode aparecer) e um aviso claro, uma vez, com a saída.
                        let delay = retry.on_failure(std::time::Instant::now(), lived);
                        if retry.log_unavailable_once() {
                            control_core::logln!("{}", fmt("global shortcuts unavailable (no GlobalShortcuts portal in this session): retrying in {}s, then less and less often; meanwhile use the panel or 'lrctl toggle'", &[&delay.as_secs()]));
                        }
                    }
                    _ => {
                        let delay = retry.on_failure(std::time::Instant::now(), lived);
                        control_core::logln!("{}", fmt("the shortcuts process ended; retrying in {}s", &[&delay.as_secs()]));
                    }
                }
            }
            // Recusado na janela do sistema: não pede de novo a cada segundo; o painel, ao abrir, tenta mais uma vez.
            // Abrir o painel também zera o freio: é o sinal de que a pessoa mexeu no ambiente.
            if panel && !panel_was_open {
                denied = false;
                retry.reset();
            }
            panel_was_open = panel;
            match (present && !denied && retry.may_spawn(std::time::Instant::now()), slot.is_some()) {
                (true, false) => {
                    missing_since = None;
                    match std::process::Command::new(&exe).arg("keys").spawn() {
                        Ok(child) => {
                            control_core::logln!("{}", tr("game open: global shortcuts on"));
                            spawned_at = Some(std::time::Instant::now());
                            *slot = Some(child);
                        }
                        Err(e) => {
                            let delay = retry.on_failure(std::time::Instant::now(), std::time::Duration::ZERO);
                            control_core::elogln!("{}", fmt("could not start the shortcuts: {}; retrying in {}s", &[&e, &delay.as_secs()]));
                        }
                    }
                }
                // Um jogo que fecha e abre em seguida (trocar de mapa) não deve soltar as teclas por um instante.
                (false, true) => {
                    let since = *missing_since.get_or_insert_with(std::time::Instant::now);
                    if since.elapsed() >= std::time::Duration::from_secs(3) {
                        drop(slot);
                        stop_keys();
                        missing_since = None;
                        control_core::logln!("{}", tr("no game open: global shortcuts released (F1, F2... go back to the other programs)"));
                    }
                }
                _ => missing_since = None,
            }
        }
    })
}

/// Os atalhos globais (processo `lrctl keys`): registra no sistema e aplica a ação de cada evento até ser encerrado.
pub fn run_keys(state: &ipc::Writer) -> Result<(), Error> {
    // Se o daemon morrer, este processo não pode ficar segurando as teclas.
    let parent = rustix::process::getppid();
    std::thread::spawn(move || loop {
        std::thread::sleep(std::time::Duration::from_secs(1));
        if rustix::process::getppid() != parent {
            std::process::exit(0);
        }
    });
    let config = config::Config::load();
    let techs = config.presets_dir.as_deref().map(control_core::tech_keys::scan).unwrap_or_default();
    let wanted = bindings::wanted(&config, &techs);
    let dispatcher = bindings::dispatcher(&wanted, &techs)?;
    let registered = registered_file(&config);
    let previous = read_registered(&registered);
    let forgotten = forget_changed(&previous, &wanted);
    if forgotten > 0 {
        control_core::logln!("{}", fmt("{} shortcut(s) with a new key or no key forgotten by the system", &[&forgotten]));
    }
    control_core::install::ensure_desktop_entry();
    // O processo anterior pode ter terminado com as teclas soltas (nenhum jogo aberto): o KDE as guarda como "sem tecla". Sem devolvê-las
    // antes de registrar, os atalhos voltavam sem tecla, eram esquecidos e a janela de confirmação do sistema abria a cada partida.
    let released_file = registered.with_file_name("shortcuts-released.ini");
    let left = read_released(&released_file, &previous, &wanted);
    if !left.is_empty() {
        let ids: Vec<String> = left.iter().map(|(id, _)| id.clone()).collect();
        shortcuts_portal::resume_released(left);
        shortcuts_portal::set_grabbed(shortcuts_portal::APP_ID, &ids.iter().map(String::as_str).collect::<Vec<_>>(), true);
    }
    let mut backend = backend::select()?;
    control_core::logln!("{}", fmt("shortcuts backend: {}", &[&backend.name()]));

    let mut bound_now = backend.bind(&dispatcher.global_shortcuts())?;
    // O KDE só usa a tecla sugerida na primeira vez que vê o id: se o id já existia sem tecla (limpo, ou registrado por outro programa),
    // o atalho volta SEM tecla e a tecla do painel não funciona. Um atalho que devia ter tecla e voltou sem nenhuma é esquecido e
    // registrado de novo, uma vez.
    let keyless: Vec<String> = bound_now.iter().filter(|b| b.trigger_description.trim().is_empty() && wanted.iter().any(|(id, _)| *id == b.id)).map(|b| b.id.clone()).collect();
    if !keyless.is_empty() {
        let ids: Vec<&str> = keyless.iter().map(String::as_str).collect();
        let forgotten = shortcuts_portal::forget(&ids);
        control_core::logln!("{}", fmt("{} shortcut(s) came back without a key; forgotten {} and registering again", &[&keyless.len(), &forgotten]));
        if forgotten > 0 {
            bound_now = backend.bind(&dispatcher.global_shortcuts())?;
        }
    }
    for bound in bound_now {
        // A combinação em vigor pode ser diferente da sugerida: o usuário pode tê-la trocado.
        control_core::logln!("{}", fmt("shortcut {}: {}", &[&format!("{:?}", bound.id), &bound.trigger_description]));
    }
    // Anota o que foi registrado (sempre: um id que perde a tecla some da lista).
    let mut note = ini::Ini::new();
    for (id, trigger) in &wanted {
        note.set("bound", id, trigger);
    }
    let _ = std::fs::create_dir_all(registered.parent().unwrap_or(std::path::Path::new(".")));
    let _ = note.save(&registered);

    // Os atalhos ficam sempre registrados (aparecem nas configurações do KDE e a confirmação é pedida uma vez), mas só tomam a tecla
    // enquanto o painel ou um jogo com a layer está aberto: fora disso o KDE as solta e F1, F2... voltam para os outros programas.
    {
        let ids: Vec<String> = wanted.iter().map(|(id, _)| id.clone()).collect();
        let always = std::env::var_os("LINUX_RESHADE_KEYS_ALWAYS").is_some_and(|v| v == "1");
        std::thread::spawn(move || {
            let ids: Vec<&str> = ids.iter().map(String::as_str).collect();
            let mut grabbed: Option<bool> = None;
            loop {
                let want = always || ipc::panel_open() || !ipc::live_layers().unwrap_or_default().is_empty();
                if grabbed != Some(want) && shortcuts_portal::set_grabbed(shortcuts_portal::APP_ID, &ids, want) {
                    grabbed = Some(want);
                    write_released(&released_file, &shortcuts_portal::released());
                    control_core::logln!("{}", if want { tr("panel or game open: shortcut keys active") } else { tr("no panel or game open: shortcut keys released (F1, F2... go back to the other programs)") });
                }
                std::thread::sleep(std::time::Duration::from_millis(700));
            }
        });
    }
    // Ainda não há janela: só atalhos globais valem.
    let ctx = Context { window_visible: false };
    let presets_dir = config.presets_dir.clone();
    let screenshot_before = config.screenshot_before;
    let reloader = Compiler::from_env().ok();
    loop {
        let event = backend.next_event()?;
        if let Some(action) = dispatcher.resolve(&event, &ctx) {
            report(*action, state, presets_dir.as_deref(), screenshot_before, &techs, reloader.as_ref());
        }
    }
}

fn report(action: Action, state: &ipc::Writer, presets_dir: Option<&std::path::Path>, screenshot_before: bool, techs: &[control_core::tech_keys::TechKey], compiler: Option<&Compiler>) {
    let result = match action {
        Action::Technique(i) => match (techs.get(i), presets_dir) {
            (Some(key), Some(dir)) => match control_core::tech_keys::toggle(dir, key) {
                Ok(on) => format!("{} {}", key.technique.name, if on { "ligada" } else { "desligada" }),
                Err(why) => why,
            },
            _ => tr("unknown technique").into(),
        },
        Action::ReloadEffects => reload_effects(compiler, presets_dir),
        other => other.run(state, presets_dir, screenshot_before),
    };
    control_core::logln!("{action:?} -> {result}");
}

/// Apaga os compilados dos efeitos dos presets dos jogos abertos (e do global): o vigia os compila de novo (pega o `.fx` editado).
fn reload_effects(compiler: Option<&Compiler>, presets_dir: Option<&std::path::Path>) -> String {
    let (Some(compiler), Some(dir)) = (compiler, presets_dir) else { return tr("no compiler or presets folder").into() };
    let mut names: Vec<String> = Vec::new();
    let mut presets: Vec<std::path::PathBuf> = vec![dir.join("preset.ini")];
    for layer in ipc::live_layers().unwrap_or_default() {
        if let Some(found) = preset::game::find(dir, layer.status.game_id()) {
            presets.push(found.path);
        }
    }
    for path in presets {
        if let Ok(preset) = preset::Preset::load(&path) {
            for id in preset.techniques() {
                if let Some(file) = id.file {
                    let name = file.trim_end_matches(".fx").to_string();
                    if !names.contains(&name) {
                        names.push(name);
                    }
                }
            }
        }
    }
    let removed: usize = names.iter().map(|n| compiler.invalidate(n)).sum();
    fmt("{} compiled bundle(s) of {} effect(s) deleted; the watcher redoes them", &[&removed, &names.len()])
}

/// Olha o `config.ini` a cada 2 s; se as teclas mudaram, o daemon se reexecuta (os atalhos são registrados na partida).
fn spawn_config_watch(config: &config::Config, techs: &[control_core::tech_keys::TechKey]) {
    let Some(path) = config.config_path() else { return };
    // Reinicia por qualquer ajuste que o daemon lê só na partida: teclas, pastas e capturas.
    let keys_now = |c: &config::Config| {
        let mut v: Vec<String> = config::KEY_NAMES.iter().map(|(k, _)| c.key(k)).collect();
        v.push(format!("{:?}|{:?}|{:?}|{:?}|{}|{:?}", c.effect_paths, c.texture_paths, c.presets_dir, c.screenshot_dir, c.screenshot_before, c.overlay));
        v
    };
    // Os atalhos de técnica moram nos presets: se mudam, o daemon também se reinicia.
    let tech_signature = |dir: &Option<std::path::PathBuf>| dir.as_deref().map(|d| control_core::tech_keys::scan(d).into_iter().map(|k| (k.id, k.trigger)).collect::<Vec<_>>()).unwrap_or_default();
    let (start, start_techs, presets_dir) = (keys_now(config), tech_signature(&config.presets_dir), config.presets_dir.clone());
    let _ = techs;
    std::thread::spawn(move || loop {
        std::thread::sleep(std::time::Duration::from_secs(2));
        let config_changed = std::fs::metadata(&path).is_ok() && keys_now(&config::Config::load()) != start;
        if config_changed || tech_signature(&presets_dir) != start_techs {
            control_core::logln!("{}", tr("shortcut keys changed (config.ini or presets): restarting the daemon"));
            let Ok(exe) = std::env::current_exe() else { return };
            stop_keys(); // o exec mantém o pid: o processo dos atalhos antigo não perceberia que o daemon mudou
            use std::os::unix::process::CommandExt;
            let error = std::process::Command::new(exe).args(std::env::args().skip(1)).exec();
            control_core::elogln!("{}", fmt("could not restart the daemon: {}", &[&error]));
            return;
        }
    });
}

#[cfg(test)]
mod tests {
    use super::KeysRetry;
    use std::time::{Duration, Instant};

    /// Reiniciar o daemon sem jogo aberto não pode perder as teclas soltas, nem ressuscitar a tecla antiga de um atalho que mudou.
    #[test]
    fn released_keys_survive_a_restart_unless_the_shortcut_changed() {
        let dir = std::env::temp_dir().join(format!("lr-released-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("pasta");
        let file = dir.join("shortcuts-released.ini");
        let pair = |id: &str, key: &str| (id.to_string(), key.to_string());
        super::write_released(&file, &[("toggle-effects".into(), vec![16_777_264]), ("screenshot".into(), vec![16_777_267, 5]), ("next-preset".into(), vec![16_777_266])]);
        let previous = [pair("toggle-effects", "F1"), pair("screenshot", "F4"), pair("next-preset", "F3")];
        // A tecla do próximo preset mudou de F3 para F6 no painel.
        let wanted = [pair("toggle-effects", "F1"), pair("screenshot", "F4"), pair("next-preset", "F6")];
        assert_eq!(super::read_released(&file, &previous, &wanted), vec![("toggle-effects".to_string(), vec![16_777_264]), ("screenshot".to_string(), vec![16_777_267, 5])]);
        // Teclas retomadas: a anotação fica vazia e nada é devolvido na próxima partida.
        super::write_released(&file, &[]);
        assert!(super::read_released(&file, &previous, &wanted).is_empty());
        std::fs::remove_dir_all(&dir).expect("limpeza");
    }

    #[test]
    fn backoff_doubles_until_the_ceiling() {
        let delays: Vec<u64> = (1..=9).map(|n| KeysRetry::delay(n).as_secs()).collect();
        assert_eq!(delays, vec![5, 10, 20, 40, 80, 160, 300, 300, 300]);
    }

    #[test]
    fn a_dead_keys_process_is_not_respawned_every_second() {
        let t0 = Instant::now();
        let mut retry = KeysRetry::default();
        assert!(retry.may_spawn(t0));
        // Sem portal, o `lrctl keys` morre na hora: a próxima tentativa é só daqui a 5 s...
        assert_eq!(retry.on_failure(t0, Duration::ZERO), Duration::from_secs(5));
        assert!(!retry.may_spawn(t0 + Duration::from_secs(1)));
        assert!(retry.may_spawn(t0 + Duration::from_secs(5)));
        // ...e a seguinte, 10 s depois dela.
        assert_eq!(retry.on_failure(t0 + Duration::from_secs(5), Duration::ZERO), Duration::from_secs(10));
        assert!(!retry.may_spawn(t0 + Duration::from_secs(14)));
        assert!(retry.may_spawn(t0 + Duration::from_secs(15)));
    }

    #[test]
    fn a_long_lived_process_resets_the_count_and_the_warning() {
        let t0 = Instant::now();
        let mut retry = KeysRetry::default();
        retry.on_failure(t0, Duration::ZERO);
        retry.on_failure(t0, Duration::ZERO);
        assert!(retry.log_unavailable_once());
        assert!(!retry.log_unavailable_once());
        // Viveu 10 min e caiu (o portal morreu no meio): volta à espera curta e avisa de novo.
        assert_eq!(retry.on_failure(t0, Duration::from_secs(600)), Duration::from_secs(5));
        assert!(retry.log_unavailable_once());
    }

    #[test]
    fn opening_the_panel_retries_at_once() {
        let t0 = Instant::now();
        let mut retry = KeysRetry::default();
        retry.on_failure(t0, Duration::ZERO);
        retry.on_failure(t0, Duration::ZERO);
        retry.reset();
        assert!(retry.may_spawn(t0));
        assert_eq!(retry.on_failure(t0, Duration::ZERO), Duration::from_secs(5));
    }
}
