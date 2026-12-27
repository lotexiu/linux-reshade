//! Interpretação da linha de comando, sem efeitos colaterais (para ser testada sem terminal).

use std::path::PathBuf;
use control_core::i18n::{fmt, tr};

pub const USAGE: &str = "\
usage: lrctl <command> [options]

  on | off | toggle | status      turn the effects on/off (or show the state)
  daemon                          stay resident and react to the global shortcut
  daemon-ensure                   start the daemon, or replace the one left over from an older build
  daemon-stop                     stop the running daemon

  use <Name>                      choose an effect by name (e.g. Sepia); it is compiled for the
                                  resolution of each open game, and for new ones that show up
  use <bundle-directory>          choose an already compiled bundle (fixed at one resolution)
  use none                        undo the choice (with --layer: no effect only in that game)
  use inherit --layer <game>      the game goes back to following the choice for all
  current                         show the chosen effect
  effects                         list the effects that can be chosen by name
  effects download                get the effects of the ReShade repository into your data folder
  layers                          show the games with the layer active: resolution, format, state
  doctor [--json]                 named checks (ok/warning/failure) with what to do: layer installed,
                                  data folder, compiler, daemon, open games, recent Xid
  doctor export [file] [--json] [--yes]
                                  diagnostic export with preview and redaction (home path, user, pid
                                  and long ids removed): without a file it prints the preview; with a
                                  file it only writes after --yes
  watch                           only compile, without the global shortcut (the daemon already does that)
  setup [--remove]                install (or remove) the Vulkan layer for the user: the library goes to ~/.local/share/linux-reshade/lib
  flatpak [list]                  list the Flatpak apps and whether linux-reshade is on for each one
  flatpak enable|disable <app-id> turn on/undo the setup of a Flatpak app (layer extension and permissions)
  flatpak global on|off           turn on/undo for ALL Flatpak apps (one app opts out with LINUX_RESHADE=0)

  stats on|off                    turn the layer's performance measurement on/off (shown in 'layers' and in the panel's Performance tab)
  stats export [--csv|--json] [--seconds N]
                                  print the measured series (one sample per second) as CSV (default) or JSON
  screenshot                      capture the screen of each game with the layer (with and without effects); the daemon/watch writes the PNGs

  depth pick candidate <N>        choose the Nth depth candidate from the 'lrctl layers' list (from 1); with
                                  --layer <game> it applies only to that game
  depth pick pass <N>             use the depth right after the Nth pass that draws it (from 1), by copy
  depth pick clear <N>            use the depth right before its Nth clear in the frame (like ReShade), by copy
  depth pick auto                 go back to the automatic choice
  depth diag [--json]             print the structured depth diagnostic of the open game (candidates with
                                  signatures, capture point, margin, snapshot age), to paste into a report
  depth policy [key=on|off|default ...]
                                  split (split the pass at a clear), copy (the depth copy; off = the game's image) and
                                  snapshot (any copy) and resignal (the effects' submit re-signals the game's semaphores instead of the present
                                  waiting for ours) and upside (straighten the depth of games that keep it upside down) in the open game,
                                  right away; with no arguments it shows what is in effect

  config                          show where the effects, textures, presets and cache are
  config init [folder]            prepare the data folder (Shaders, Textures, Presets, config.ini);
                                  without <folder>: ~/.local/share/linux-reshade
                                  and choose it; it survives reinstalling the game or the machine

  uniforms                        list the effect's parameters, with current value and range
  get <name>                      show the current value of a parameter
  set <name> <value...>           change a parameter (vectors: 0.1 0.2 0.3 or 0.1,0.2,0.3)
  reset                           put all parameters back to the default values

  preset show                     the preset's techniques (execution order; [x] on, [ ] off)
  preset enable|disable <technique> turn on or off (Name@File.fx, or just Name)
  preset move <technique> <position> change the position in the execution order (starts at 1)
  preset set <File.fx> <parameter> <value...>
                                  write a parameter's value into the preset
  preset macros [File.fx] [NAME=VALUE,...]
                                  show or set the preset's preprocessor definitions (or just the effect's); empty
                                  clears; changing them recompiles the affected effects
  preset new <name> --game <id>   create a preset for the game, copying what applies now, and choose it
  preset use <name|none> --game <id>
                                  choose the game's preset; none goes back to the global preset
                                  (the daemon applies the preset to open games as soon as the file changes)
  proton [--game <id>] [auto|on|off]
                                  show which Proton each open game was detected as, with the
                                  evidence, and the safe mode (do not rebuild the effect chain
                                  while the game is open; changes apply on the next opening).
                                  With a value and --game, sets that game's safe mode: auto
                                  (the default) leaves it off and only warns about Proton
                                  Experimental; on/off set it by hand

options:
  --game <id>                     the game for the 'preset' commands: edits the preset that applies to it
  --file <file.ini>               or any preset file
  --layer <game>                  applies only to one open game, given by process number (PID column
                                  of 'lrctl layers') or name; works in use, current, uniforms, get, set
                                  and reset. Without it the command applies to all games. The game's
                                  choice and parameters take priority over the ones for all.
  --bundle <directory>            the effect for the parameter commands; without it, the one chosen with
                                  'use' applies and, failing that, the LINUX_RESHADE_BUNDLE variable";

#[derive(Debug, PartialEq, Eq)]
pub enum Command {
    Status,
    On,
    Off,
    Toggle,
    Daemon,
    /// Inicia o daemon desta build, ou troca o que sobrou de uma build anterior.
    DaemonEnsure,
    /// Encerra o daemon em execução (e o processo dos atalhos dele).
    DaemonStop,
    /// Só os atalhos globais (o daemon inicia este processo quando há um jogo aberto).
    Keys,
    /// Pede uma captura de tela a cada jogo com a layer aberta (o daemon ou o `watch` grava os PNG).
    Screenshot,
    /// Liga ou desliga a medição de desempenho da layer (aparece em `layers`).
    Stats(bool),
    /// Exporta a série medida (uma amostra por segundo) em CSV ou JSON.
    StatsExport { json: bool, seconds: u32 },
    Layers,
    /// Instala a camada do Vulkan para o usuário (a biblioteca numa pasta fixa e o manifesto), ou a tira (`false`).
    Setup(bool),
    /// Liga o linux-reshade a jogos Flatpak (ver `control_core::flatpak`).
    Flatpak(FlatpakAction),
    Watch,
    Effects,
    /// Baixa os efeitos do repositório do ReShade para a pasta de dados.
    EffectsDownload,
    /// Mostra a configuração de pastas (`init: false`) ou prepara uma pasta de dados (`dir`, ou a padrão).
    Config { init: bool, dir: Option<PathBuf> },
    /// Escolhe o efeito (`Some`) ou desfaz a escolha (`None`). Com `layer`, só para aquele jogo.
    Use { bundle: Option<PathBuf>, layer: Option<String> },
    /// O jogo `layer` volta a seguir a escolha global.
    Inherit { layer: String },
    Current { layer: Option<String> },
    /// Os comandos de parâmetros levam o `--bundle` explícito, se houve; quem decide o padrão é [`resolve_bundle`].
    Uniforms { bundle: Option<PathBuf>, layer: Option<String> },
    Get { bundle: Option<PathBuf>, layer: Option<String>, name: String },
    Set { bundle: Option<PathBuf>, layer: Option<String>, name: String, values: Vec<String> },
    Reset { bundle: Option<PathBuf>, layer: Option<String> },
    /// Escolhe a candidata de profundidade ou o passe de onde ela é copiada (o jogo precisa ter sido aberto com
    /// `LINUX_RESHADE_DEPTH=1`).
    DepthPick { pick: DepthPick, layer: Option<String> },
    /// `lrctl depth policy [chave=on|off|default ...]`: ajustes da profundidade que valem na hora no jogo aberto.
    DepthPolicy { changes: Vec<(String, Option<String>)>, layer: Option<String> },
    /// `lrctl depth diag [--json]`: o diagnóstico estruturado de depth do jogo aberto.
    DepthDiag { json: bool, layer: Option<String> },
    /// Edita um preset: o que vale para `game`, ou o arquivo `file`.
    Preset { action: PresetAction, game: Option<String>, file: Option<PathBuf> },
    /// Mostra a detecção de Proton dos jogos abertos e o modo seguro; com `mode` e `game`, grava o interruptor.
    Proton { game: Option<String>, mode: Option<preset::game::SafeMode> },
    /// `lrctl doctor [--json]`: checks nomeados com o que fazer.
    Doctor { json: bool },
    /// `lrctl doctor export [arquivo] [--json] [--yes]`: prévia redigida; grava só com `--yes`.
    DoctorExport { path: Option<PathBuf>, json: bool, yes: bool },
}

#[derive(Debug, PartialEq, Eq)]
pub enum FlatpakAction {
    /// Lista os apps Flatpak e o estado de cada um.
    List,
    /// Liga (`true`) ou desfaz (`false`) a configuração de um app.
    Set { app: String, on: bool },
    /// Escreve a árvore da extensão da layer numa pasta nova (é o `scripts/package.sh` que usa; fora da ajuda).
    ExportExtension { version: String, dir: PathBuf },
    /// Liga (`true`) ou desfaz (`false`) a configuração global (todos os apps).
    Global(bool),
}

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum DepthPick {
    Candidate(u32),
    Pass(u32),
    Clear(u32),
    Auto,
}

#[derive(Debug, PartialEq, Eq)]
pub enum PresetAction {
    Show,
    Enable(String),
    Disable(String),
    /// Posição de 1 em diante.
    Move(String, usize),
    Set { file: String, parameter: String, values: Vec<String> },
    New(String),
    /// Mostra (`text: None`) ou define (`Some`, vazio apaga) as definições de pré-processador do preset (`file: None`) ou de um efeito.
    Macros { file: Option<String>, text: Option<String> },
    /// `None`: volta ao preset global.
    Use(Option<String>),
}

/// `lrctl use X` escolhe por *nome* ou por *diretório*? Um diretório que existe, ou qualquer coisa com
/// barra, é um caminho; o resto é o nome de um efeito.
pub fn is_path(arg: &str) -> bool {
    arg.contains('/') || std::path::Path::new(arg).is_dir()
}

/// Qual bundle os comandos de parâmetros usam: o `--bundle` explícito; senão o escolhido com `use`;
/// senão o da variável de ambiente.
pub fn resolve_bundle(explicit: Option<PathBuf>, selected: ipc::SelectionRead, env: Option<PathBuf>) -> Result<PathBuf, String> {
    if let Some(path) = explicit {
        return Ok(path);
    }
    if let ipc::SelectionRead::Path(path) = selected {
        return Ok(PathBuf::from(path));
    }
    env.ok_or_else(|| tr("no effect chosen: use 'lrctl use <directory>', --bundle <directory> or set LINUX_RESHADE_BUNDLE").to_string())
}

/// `args` sem o nome do programa.
pub fn parse(args: &[String]) -> Result<Command, String> {
    // Separa `--bundle X` e `--layer X` (em qualquer posição) do resto.
    let mut bundle: Option<PathBuf> = None;
    let mut layer: Option<String> = None;
    let mut game: Option<String> = None;
    let mut file: Option<PathBuf> = None;
    let mut rest = Vec::new();
    let mut it = args.iter();
    while let Some(a) = it.next() {
        if a == "--bundle" {
            bundle = Some(PathBuf::from(it.next().ok_or(tr("--bundle needs a directory"))?));
        } else if let Some(dir) = a.strip_prefix("--bundle=") {
            bundle = Some(PathBuf::from(dir));
        } else if a == "--layer" {
            layer = Some(it.next().ok_or(tr("--layer needs the process number or the game name (see 'lrctl layers')"))?.clone());
        } else if let Some(name) = a.strip_prefix("--layer=") {
            layer = Some(name.to_string());
        } else if a == "--game" {
            game = Some(it.next().ok_or(tr("--game needs the game id"))?.clone());
        } else if let Some(id) = a.strip_prefix("--game=") {
            game = Some(id.to_string());
        } else if a == "--file" {
            file = Some(PathBuf::from(it.next().ok_or(tr("--file needs an .ini file"))?));
        } else if let Some(path) = a.strip_prefix("--file=") {
            file = Some(PathBuf::from(path));
        } else {
            rest.push(a.clone());
        }
    }
    let Some((command, tail)) = rest.split_first() else { return Ok(Command::Status) };
    let no_args = |c: Command| if tail.is_empty() { Ok(c) } else { Err(fmt("'{}' takes no arguments", &[&command])) };
    if layer.is_some() && !matches!(command.as_str(), "use" | "current" | "uniforms" | "get" | "set" | "reset" | "depth") {
        return Err(fmt("--layer does not apply to '{}'", &[&command]));
    }
    if (game.is_some() || file.is_some()) && !matches!(command.as_str(), "preset" | "proton") {
        return Err(fmt("--game and --file only apply to 'preset', not to '{}'", &[&command]));
    }
    if file.is_some() && command == "proton" {
        return Err(tr("--file does not apply to 'proton'").into());
    }
    if game.is_some() && file.is_some() {
        return Err(tr("use --game or --file, not both").into());
    }
    match command.as_str() {
        "depth" => {
            let number = |n: &str| n.parse::<u32>().ok().filter(|n| *n > 0).ok_or_else(|| fmt("invalid number: {} (starts at 1)", &[&format!("{:?}", n)]));
            if tail.first().map(String::as_str) == Some("policy") {
                let mut changes = Vec::new();
                for arg in &tail[1..] {
                    let (key, value) = arg.split_once('=').ok_or_else(|| tr("usage: lrctl depth policy [split|copy|snapshot|resignal|upside=on|off|default ...]  (--layer <game> optional)").to_string())?;
                    if !ipc::DEPTH_POLICY_KEYS.contains(&key) {
                        return Err(fmt("unknown policy key: {}", &[&key]));
                    }
                    changes.push((key.to_string(), match value {
                        "on" | "off" => Some(value.to_string()),
                        "default" => None,
                        other => return Err(fmt("invalid value: {}", &[&other])),
                    }));
                }
                return Ok(Command::DepthPolicy { changes, layer });
            }
            if tail.first().map(String::as_str) == Some("diag") {
                return match tail[1..].iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
                    [] => Ok(Command::DepthDiag { json: false, layer }),
                    ["--json"] => Ok(Command::DepthDiag { json: true, layer }),
                    _ => Err(tr("usage: lrctl depth diag [--json]  (--layer <game> optional)").into()),
                };
            }
            let pick = match tail.iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
                ["pick", "candidate", n] => DepthPick::Candidate(number(n)?),
                ["pick", "pass", n] => DepthPick::Pass(number(n)?),
                ["pick", "clear", n] => DepthPick::Clear(number(n)?),
                ["pick", "auto"] => DepthPick::Auto,
                _ => return Err(tr("usage: lrctl depth pick candidate <N> | pass <N> | auto  (--layer <game> optional)").into()),
            };
            Ok(Command::DepthPick { pick, layer })
        }
        "preset" => {
            let action = match tail.iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
                [] | ["show"] => PresetAction::Show,
                ["enable", t] => PresetAction::Enable((*t).into()),
                ["disable", t] => PresetAction::Disable((*t).into()),
                ["move", t, pos] => match pos.parse::<usize>() {
                    Ok(n) if n >= 1 => PresetAction::Move((*t).into(), n),
                    _ => return Err(fmt("invalid position: {} (starts at 1)", &[&format!("{:?}", pos)])),
                },
                ["set", f, parameter, values @ ..] if !values.is_empty() => {
                    PresetAction::Set { file: (*f).into(), parameter: (*parameter).into(), values: values.iter().map(|v| (*v).into()).collect() }
                }
                ["new", name] if !name.starts_with('-') => PresetAction::New((*name).into()),
                ["macros"] => PresetAction::Macros { file: None, text: None },
                ["macros", f] if f.ends_with(".fx") => PresetAction::Macros { file: Some((*f).into()), text: None },
                ["macros", text] => PresetAction::Macros { file: None, text: Some((*text).into()) },
                ["macros", f, text] if f.ends_with(".fx") => PresetAction::Macros { file: Some((*f).into()), text: Some((*text).into()) },
                ["use", "none"] => PresetAction::Use(None),
                ["use", name] if !name.starts_with('-') => PresetAction::Use(Some((*name).into())),
                _ => return Err(tr("usage: lrctl preset show | enable|disable <technique> | move <technique> <position> | macros [File.fx] [NAME=VALUE,...] | set <File.fx> <parameter> <value...> | new <name> | use <name|none>  (with --game <id> or --file <file>)").into()),
            };
            Ok(Command::Preset { action, game, file })
        }
        "proton" => {
            let mode = match tail {
                [] => None,
                [x] if x == "auto" => Some(preset::game::SafeMode::Auto),
                [x] if x == "on" => Some(preset::game::SafeMode::On),
                [x] if x == "off" => Some(preset::game::SafeMode::Off),
                _ => return Err(tr("usage: lrctl proton [--game <id>] [auto|on|off]").into()),
            };
            if mode.is_some() && game.is_none() {
                return Err(tr("'proton auto|on|off' needs --game <id>").into());
            }
            Ok(Command::Proton { game, mode })
        }
        "status" => no_args(Command::Status),
        "on" => no_args(Command::On),
        "off" => no_args(Command::Off),
        "toggle" => no_args(Command::Toggle),
        "daemon" => no_args(Command::Daemon),
        "daemon-ensure" => no_args(Command::DaemonEnsure),
        "daemon-stop" => no_args(Command::DaemonStop),
        "keys" => no_args(Command::Keys),
        "screenshot" => no_args(Command::Screenshot),
        "setup" => match tail {
            [] => Ok(Command::Setup(true)),
            [x] if x == "--remove" => Ok(Command::Setup(false)),
            _ => Err("uso: lrctl setup [--remove]".to_string()),
        },
        "flatpak" => match tail {
            [] => Ok(Command::Flatpak(FlatpakAction::List)),
            [x] if x == "list" => Ok(Command::Flatpak(FlatpakAction::List)),
            [x, app] if x == "enable" => Ok(Command::Flatpak(FlatpakAction::Set { app: app.clone(), on: true })),
            [x, app] if x == "disable" => Ok(Command::Flatpak(FlatpakAction::Set { app: app.clone(), on: false })),
            [x, y] if x == "global" && (y == "on" || y == "off") => Ok(Command::Flatpak(FlatpakAction::Global(y == "on"))),
            [x, version, dir] if x == "export-extension" => Ok(Command::Flatpak(FlatpakAction::ExportExtension { version: version.clone(), dir: PathBuf::from(dir) })),
            _ => Err("uso: lrctl flatpak [list] | enable <app-id> | disable <app-id> | global on|off".to_string()),
        },
        "stats" => match tail {
            [x] if x == "on" => Ok(Command::Stats(true)),
            [x] if x == "off" => Ok(Command::Stats(false)),
            [x, rest @ ..] if x == "export" => {
                let (mut json, mut seconds) = (false, 10u32);
                let mut it = rest.iter();
                while let Some(arg) = it.next() {
                    match arg.as_str() {
                        "--csv" => json = false,
                        "--json" => json = true,
                        "--seconds" => {
                            seconds = it.next().and_then(|v| v.parse().ok()).filter(|n| (1..=3600).contains(n)).ok_or_else(|| tr("usage: lrctl stats export [--csv|--json] [--seconds N]  (N from 1 to 3600)").to_string())?;
                        }
                        other => {
                            if let Some(v) = other.strip_prefix("--seconds=") {
                                seconds = v.parse().ok().filter(|n| (1..=3600).contains(n)).ok_or_else(|| tr("usage: lrctl stats export [--csv|--json] [--seconds N]  (N from 1 to 3600)").to_string())?;
                            } else {
                                return Err(tr("usage: lrctl stats export [--csv|--json] [--seconds N]  (N from 1 to 3600)").to_string());
                            }
                        }
                    }
                }
                Ok(Command::StatsExport { json, seconds })
            }
            _ => Err(tr("usage: lrctl stats on|off|export [--csv|--json] [--seconds N]").to_string()),
        },
        "doctor" => {
            let (mut json, mut yes, mut export, mut path) = (false, false, false, None);
            for arg in tail {
                match arg.as_str() {
                    "--json" => json = true,
                    "--yes" => yes = true,
                    "export" if !export && path.is_none() => export = true,
                    other if export && path.is_none() && !other.starts_with('-') => path = Some(PathBuf::from(other)),
                    _ => return Err(tr("usage: lrctl doctor [--json] | lrctl doctor export [file] [--json] [--yes]").into()),
                }
            }
            if export { Ok(Command::DoctorExport { path, json, yes }) }
            else if yes { Err(tr("usage: lrctl doctor [--json] | lrctl doctor export [file] [--json] [--yes]").into()) }
            else { Ok(Command::Doctor { json }) }
        }
        "current" => no_args(Command::Current { layer }),
        "layers" => no_args(Command::Layers),
        "effects" if tail.len() == 1 && tail[0] == "download" => Ok(Command::EffectsDownload),
        "effects" => no_args(Command::Effects),
        "watch" => no_args(Command::Watch),
        "config" => match tail {
            [] => Ok(Command::Config { init: false, dir: None }),
            [init] if init == "init" => Ok(Command::Config { init: true, dir: None }),
            [init, dir] if init == "init" && !dir.starts_with('-') => Ok(Command::Config { init: true, dir: Some(PathBuf::from(dir)) }),
            _ => Err(tr("usage: lrctl config | lrctl config init [folder]").into()),
        },
        "use" => match tail {
            [none] if none == "none" => Ok(Command::Use { bundle: None, layer }),
            [inherit] if inherit == "inherit" => match layer {
                Some(layer) => Ok(Command::Inherit { layer }),
                None => Err(tr("'use inherit' needs --layer <game>").into()),
            },
            [dir] => Ok(Command::Use { bundle: Some(PathBuf::from(dir)), layer }),
            _ => Err(tr("usage: lrctl use <Name|bundle-directory> | lrctl use none | lrctl use inherit --layer <game>").into()),
        },
        "uniforms" => no_args(Command::Uniforms { bundle, layer }),
        "reset" => no_args(Command::Reset { bundle, layer }),
        "get" => match tail {
            [name] => Ok(Command::Get { bundle, layer, name: name.clone() }),
            _ => Err(tr("usage: lrctl get <name>").into()),
        },
        "set" => match tail {
            [name, values @ ..] if !values.is_empty() => {
                Ok(Command::Set { bundle, layer, name: name.clone(), values: values.to_vec() })
            }
            _ => Err(tr("usage: lrctl set <name> <value...>").into()),
        },
        other => Err(fmt("unknown command: {}", &[&format!("{:?}", other)])),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_help_text_has_its_portuguese_translation() {
        // A chave é o texto inteiro: um comando novo na ajuda, sem mexer na tradução, a fazia sair em inglês.
        let key = USAGE.replace('\n', "\\n");
        assert!(include_str!("../../i18n/locales/pt_BR.tsv").lines().any(|line| line.split('\t').next() == Some(&key)));
    }
    use ipc::SelectionRead;

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    fn p(path: &str) -> Option<PathBuf> {
        Some(PathBuf::from(path))
    }

    #[test]
    fn depth_pick_commands() {
        assert_eq!(parse(&args(&["depth", "pick", "candidate", "2"])), Ok(Command::DepthPick { pick: DepthPick::Candidate(2), layer: None }));
        assert_eq!(parse(&args(&["depth", "pick", "pass", "7", "--layer", "Haste"])), Ok(Command::DepthPick { pick: DepthPick::Pass(7), layer: Some("Haste".into()) }));
        assert_eq!(parse(&args(&["depth", "pick", "auto"])), Ok(Command::DepthPick { pick: DepthPick::Auto, layer: None }));
        assert_eq!(parse(&args(&["depth", "diag"])), Ok(Command::DepthDiag { json: false, layer: None }));
        assert_eq!(parse(&args(&["depth", "diag", "--json"])), Ok(Command::DepthDiag { json: true, layer: None }));
        assert!(parse(&args(&["depth", "pick", "pass", "0"])).is_err());
        assert!(parse(&args(&["depth", "pick", "pass", "x"])).is_err());
        assert!(parse(&args(&["depth", "pick"])).is_err());
    }

    #[test]
    fn doctor_commands() {
        assert_eq!(parse(&args(&["doctor"])), Ok(Command::Doctor { json: false }));
        assert_eq!(parse(&args(&["doctor", "--json"])), Ok(Command::Doctor { json: true }));
        assert_eq!(parse(&args(&["doctor", "export"])), Ok(Command::DoctorExport { path: None, json: false, yes: false }));
        assert_eq!(parse(&args(&["doctor", "export", "diag.txt", "--yes"])), Ok(Command::DoctorExport { path: p("diag.txt"), json: false, yes: true }));
        assert!(parse(&args(&["doctor", "--yes"])).is_err(), "--yes sem export não grava nada");
        assert!(parse(&args(&["doctor", "export", "a", "b"])).is_err());
    }

    #[test]
    fn proton_command_shows_and_sets_the_safe_mode() {
        assert_eq!(parse(&args(&["proton"])), Ok(Command::Proton { game: None, mode: None }));
        assert_eq!(
            parse(&args(&["proton", "on", "--game", "Jogo"])),
            Ok(Command::Proton { game: Some("Jogo".into()), mode: Some(preset::game::SafeMode::On) })
        );
        assert!(parse(&args(&["proton", "on"])).is_err(), "gravar precisa do jogo");
        assert!(parse(&args(&["proton", "talvez", "--game", "Jogo"])).is_err());
    }

    #[test]
    fn preset_commands_and_their_targets() {
        let c = parse(&args(&["preset", "enable", "Sepia", "--game", "vkcube"]));
        assert_eq!(c, Ok(Command::Preset { action: PresetAction::Enable("Sepia".into()), game: Some("vkcube".into()), file: None }));
        let c = parse(&args(&["preset", "--file=/x/p.ini", "move", "Sepia", "2"]));
        assert_eq!(c, Ok(Command::Preset { action: PresetAction::Move("Sepia".into(), 2), game: None, file: p("/x/p.ini") }));
        assert!(matches!(parse(&args(&["preset"])), Ok(Command::Preset { action: PresetAction::Show, .. })));
        let c = parse(&args(&["preset", "set", "Sepia.fx", "Strength", "0.5"]));
        assert!(matches!(c, Ok(Command::Preset { action: PresetAction::Set { .. }, .. })));
        assert!(matches!(parse(&args(&["preset", "use", "none", "--game", "g"])), Ok(Command::Preset { action: PresetAction::Use(None), .. })));
        assert!(matches!(parse(&args(&["preset", "use", "Noturno", "--game", "g"])), Ok(Command::Preset { action: PresetAction::Use(Some(_)), .. })));
        // Posição começa em 1; nome de preset não é uma opção; as opções só valem em 'preset'.
        let m = parse(&args(&["preset", "macros", "Sepia.fx", "Q=2,FAST", "--game", "g"]));
        assert!(matches!(m, Ok(Command::Preset { action: PresetAction::Macros { file: Some(f), text: Some(t) }, .. }) if f == "Sepia.fx" && t == "Q=2,FAST"));
        assert!(matches!(parse(&args(&["preset", "macros", "--game", "g"])), Ok(Command::Preset { action: PresetAction::Macros { file: None, text: None }, .. })));
        assert!(matches!(parse(&args(&["preset", "macros", "Q=1", "--game", "g"])), Ok(Command::Preset { action: PresetAction::Macros { file: None, text: Some(_) }, .. })));
        assert!(parse(&args(&["preset", "move", "Sepia", "0"])).is_err());
        assert!(parse(&args(&["preset", "new", "--help"])).is_err());
        assert!(parse(&args(&["preset", "set", "Sepia.fx", "Strength"])).is_err());
        assert!(parse(&args(&["use", "Sepia", "--game", "g"])).is_err());
        assert!(parse(&args(&["preset", "show", "--game", "g", "--file", "x.ini"])).is_err());
    }

    #[test]
    fn no_arguments_means_status() {
        assert_eq!(parse(&[]), Ok(Command::Status));
    }

    #[test]
    fn simple_commands_take_no_arguments() {
        assert_eq!(parse(&args(&["toggle"])), Ok(Command::Toggle));
        assert_eq!(parse(&args(&["daemon"])), Ok(Command::Daemon));
        assert_eq!(parse(&args(&["current"])), Ok(Command::Current { layer: None }));
        assert!(parse(&args(&["on", "x"])).is_err());
        assert_eq!(parse(&args(&["stats", "export"])), Ok(Command::StatsExport { json: false, seconds: 10 }));
        assert_eq!(parse(&args(&["stats", "export", "--json", "--seconds=30"])), Ok(Command::StatsExport { json: true, seconds: 30 }));
        assert!(parse(&args(&["stats", "export", "--seconds", "0"])).is_err());
        assert!(parse(&args(&["stats", "export", "--xml"])).is_err());
    }

    #[test]
    fn layers_and_watch_take_no_arguments() {
        assert_eq!(parse(&args(&["layers"])), Ok(Command::Layers));
        assert_eq!(parse(&args(&["watch"])), Ok(Command::Watch));
        assert_eq!(parse(&args(&["effects"])), Ok(Command::Effects));
        assert!(parse(&args(&["layers", "x"])).is_err());
    }

    #[test]
    fn config_shows_or_initialises() {
        assert_eq!(parse(&args(&["config"])), Ok(Command::Config { init: false, dir: None }));
        assert_eq!(parse(&args(&["config", "init", "/mnt/D/reshade"])), Ok(Command::Config { init: true, dir: p("/mnt/D/reshade") }));
        assert_eq!(parse(&args(&["config", "init"])), Ok(Command::Config { init: true, dir: None }));
        // Uma opção não é nome de pasta (`config init --help` já criou uma pasta chamada `--help`).
        assert!(parse(&args(&["config", "init", "--help"])).is_err());
        assert!(parse(&args(&["config", "x"])).is_err());
    }

    #[test]
    fn names_and_paths_are_told_apart() {
        assert!(!is_path("Sepia"));
        assert!(!is_path("FilmicPass"));
        assert!(is_path("build/bundles/Sepia-1920x1080"));
        assert!(is_path("/abs/Sepia"));
        assert!(is_path("./Sepia"));
        assert!(is_path("/tmp"), "um diretório que existe é um caminho");
    }

    #[test]
    fn use_selects_or_clears_the_effect() {
        assert_eq!(parse(&args(&["use", "/b/Sepia"])), Ok(Command::Use { bundle: p("/b/Sepia"), layer: None }));
        assert_eq!(parse(&args(&["use", "none"])), Ok(Command::Use { bundle: None, layer: None }));
        assert!(parse(&args(&["use"])).is_err());
        assert!(parse(&args(&["use", "a", "b"])).is_err());
    }

    fn game(name: &str) -> Option<String> {
        Some(name.to_string())
    }

    #[test]
    fn layer_targets_one_game_in_every_command_that_takes_it() {
        assert_eq!(parse(&args(&["use", "Sepia", "--layer", "1234"])), Ok(Command::Use { bundle: p("Sepia"), layer: game("1234") }));
        assert_eq!(parse(&args(&["--layer=vkcube", "use", "none"])), Ok(Command::Use { bundle: None, layer: game("vkcube") }));
        assert_eq!(parse(&args(&["use", "inherit", "--layer", "7"])), Ok(Command::Inherit { layer: "7".into() }));
        assert_eq!(parse(&args(&["current", "--layer", "7"])), Ok(Command::Current { layer: game("7") }));
        assert_eq!(parse(&args(&["uniforms", "--layer", "7"])), Ok(Command::Uniforms { bundle: None, layer: game("7") }));
        assert_eq!(parse(&args(&["get", "X", "--layer", "7"])), Ok(Command::Get { bundle: None, layer: game("7"), name: "X".into() }));
        assert_eq!(
            parse(&args(&["set", "X", "1", "--layer", "7", "--bundle", "/b"])),
            Ok(Command::Set { bundle: p("/b"), layer: game("7"), name: "X".into(), values: args(&["1"]) })
        );
        assert_eq!(parse(&args(&["reset", "--layer", "7"])), Ok(Command::Reset { bundle: None, layer: game("7") }));
    }

    #[test]
    fn layer_is_refused_where_it_means_nothing_and_inherit_needs_it() {
        assert!(parse(&args(&["toggle", "--layer", "7"])).is_err());
        assert!(parse(&args(&["layers", "--layer", "7"])).is_err());
        assert!(parse(&args(&["use", "inherit"])).is_err(), "herdar não faz sentido para todos os jogos");
        assert!(parse(&args(&["use", "Sepia", "--layer"])).is_err(), "falta o jogo");
    }

    #[test]
    fn the_explicit_bundle_flag_is_kept_for_the_parameter_commands() {
        assert_eq!(parse(&args(&["uniforms"])), Ok(Command::Uniforms { bundle: None, layer: None }));
        assert_eq!(parse(&args(&["--bundle", "/x", "uniforms"])), Ok(Command::Uniforms { bundle: p("/x"), layer: None }));
        assert_eq!(parse(&args(&["uniforms", "--bundle=/y"])), Ok(Command::Uniforms { bundle: p("/y"), layer: None }));
    }

    #[test]
    fn the_bundle_is_resolved_from_flag_then_selection_then_environment() {
        let selected = || SelectionRead::Path("/escolhido".into());
        assert_eq!(resolve_bundle(p("/flag"), selected(), p("/env")), Ok(PathBuf::from("/flag")), "a flag vence tudo");
        assert_eq!(resolve_bundle(None, selected(), p("/env")), Ok(PathBuf::from("/escolhido")), "depois o efeito escolhido");
        assert_eq!(resolve_bundle(None, SelectionRead::Cleared, p("/env")), Ok(PathBuf::from("/env")), "por fim o ambiente");
        assert_eq!(resolve_bundle(None, SelectionRead::Unstable, p("/env")), Ok(PathBuf::from("/env")));
        let err = resolve_bundle(None, SelectionRead::Cleared, None).unwrap_err();
        assert!(err.contains("lrctl use"), "{err}");
    }

    #[test]
    fn set_keeps_every_value_as_text() {
        assert_eq!(
            parse(&args(&["set", "Color", "0.1", "0.2,0.3"])),
            Ok(Command::Set { bundle: None, layer: None, name: "Color".into(), values: args(&["0.1", "0.2,0.3"]) })
        );
        assert!(parse(&args(&["set", "Color"])).is_err(), "sem valor");
        assert!(parse(&args(&["get"])).is_err());
        assert!(parse(&args(&["get", "a", "b"])).is_err());
    }

    #[test]
    fn depth_policy_changes_are_parsed() {
        assert_eq!(
            parse(&args(&["depth", "policy", "split=off", "copy=default"])),
            Ok(Command::DepthPolicy { changes: vec![("split".into(), Some("off".into())), ("copy".into(), None)], layer: None })
        );
        assert_eq!(parse(&args(&["depth", "policy", "--layer", "7"])), Ok(Command::DepthPolicy { changes: vec![], layer: Some("7".into()) }));
        assert!(parse(&args(&["depth", "policy", "nope=on"])).is_err());
        assert!(parse(&args(&["depth", "policy", "split=maybe"])).is_err());
        assert!(parse(&args(&["depth", "policy", "split"])).is_err());
    }

    #[test]
    fn unknown_commands_and_dangling_flags_are_errors() {
        assert!(parse(&args(&["voar"])).is_err());
        assert!(parse(&args(&["uniforms", "--bundle"])).is_err());
    }
}
