//! Os efeitos do repositório oficial do ReShade (<https://github.com/crosire/reshade-shaders>), baixados na primeira vez que o programa abre.
//!
//! Eles não vêm nos pacotes: cada um tem a sua licença, várias não deixam que outro programa os distribua, e o `ReShadeUI.fxh`, de que quase
//! todos dependem, não declara nenhuma. O instalador do ReShade no Windows faz igual: baixa na hora.
//!
//! O download é do commit fixado (o mesmo com que o projeto é testado), pelo `curl` ou `wget` da máquina, e vai para uma subpasta própria,
//! `Shaders/reshade-shaders`. Nada que já exista é trocado, e sem internet o programa segue com os efeitos dele e tenta na próxima vez.

use i18n::{fmt, tr};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};

/// Os dois ramos do repositório, nos commits de `tools/fx2spv/deps.sh`: "slim" tem os cabeçalhos e os efeitos padrão; "legacy", os clássicos.
const BRANCHES: [(&str, &str); 2] = [("slim", "fd0022170615ce0d8162d219bff07232fa6dd84f"), ("legacy", "bcb5ba54199f4455026dd8ba66dc1b74461d3152")];
const FOLDER: &str = "reshade-shaders";
/// O arquivo de apoio que quase todo efeito da comunidade inclui: se a pessoa já o tem, tem a própria coleção.
const HEADER: &str = "ReShadeUI.fxh";

static DOWNLOADING: AtomicBool = AtomicBool::new(false);

/// Há um download em andamento neste processo (o painel mostra)?
pub fn downloading() -> bool {
    DOWNLOADING.load(Ordering::Relaxed)
}

/// Os efeitos da comunidade faltam? Não, se alguma pasta de efeitos já tem o `ReShadeUI.fxh`, ou se a pasta deles já foi criada (quem apagou os
/// arquivos de dentro não os quer de volta).
pub fn missing(config: &config::Config) -> bool {
    let Some(data) = &config.data_dir else { return false };
    !data.join("Shaders").join(FOLDER).exists() && !config.effect_paths.iter().any(|p| has_header(&p.dir, if p.recursive { 6 } else { 0 }))
}

fn has_header(dir: &Path, depth: u32) -> bool {
    let Ok(entries) = std::fs::read_dir(dir) else { return false };
    entries.flatten().any(|e| e.file_name() == HEADER || (depth > 0 && e.path().is_dir() && has_header(&e.path(), depth - 1)))
}

/// Baixa os efeitos para a pasta de dados. Devolve quantos `.fx` chegaram.
pub fn download(config: &config::Config) -> Result<usize, String> {
    let data = config.data_dir.as_ref().ok_or(tr("do not know where your data lives (HOME is empty)"))?;
    if DOWNLOADING.swap(true, Ordering::Relaxed) {
        return Err(tr("the effects are already being downloaded").into());
    }
    let work = data.join(format!(".reshade-shaders.{}", std::process::id()));
    let result = fetch(&work).and_then(|()| install(&work, data));
    let _ = std::fs::remove_dir_all(&work);
    DOWNLOADING.store(false, Ordering::Relaxed);
    result
}

/// Baixa e abre os dois ramos em `work/<ramo>`.
fn fetch(work: &Path) -> Result<(), String> {
    for (branch, commit) in BRANCHES {
        let dir = work.join(branch);
        std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        let archive = work.join(format!("{branch}.tar.gz"));
        get(&format!("https://codeload.github.com/crosire/reshade-shaders/tar.gz/{commit}"), &archive)?;
        run(Command::new("tar").arg("-xzf").arg(&archive).arg("-C").arg(&dir).args(["--strip-components=1", "--no-same-owner"]))?;
    }
    Ok(())
}

/// Baixa `url` para `to`, com o `curl` ou, sem ele, o `wget`.
fn get(url: &str, to: &Path) -> Result<(), String> {
    let mut curl = Command::new("curl");
    curl.args(["-fsSL", "--proto", "=https", "--retry", "2", "--connect-timeout", "15", "--max-time", "300", "-o"]).arg(to).arg(url);
    let mut wget = Command::new("wget");
    wget.args(["-q", "--https-only", "--tries=2", "--timeout=30", "-O"]).arg(to).arg(url);
    match run(&mut curl) {
        Err(_) if !exists("curl") => run(&mut wget),
        done => done,
    }
}

fn exists(tool: &str) -> bool {
    std::env::var_os("PATH").is_some_and(|path| std::env::split_paths(&path).any(|dir| dir.join(tool).is_file()))
}

/// Roda um programa do sistema. Num AppImage o `LD_LIBRARY_PATH` aponta para as bibliotecas de dentro dele, que não servem a um programa de fora.
fn run(command: &mut Command) -> Result<(), String> {
    let name = command.get_program().to_string_lossy().into_owned();
    let out = command.env_remove("LD_LIBRARY_PATH").stdin(Stdio::null()).output().map_err(|e| format!("{name}: {e}"))?;
    if out.status.success() { Ok(()) } else { Err(format!("{name}: {}", String::from_utf8_lossy(&out.stderr).trim())) }
}

/// Leva os efeitos e as texturas para `<dados>/{Shaders,Textures}/reshade-shaders`. A pasta dos efeitos só aparece pronta, de uma vez.
fn install(work: &Path, data: &Path) -> Result<usize, String> {
    let ready = work.join("pronto");
    let textures = data.join("Textures").join(FOLDER);
    for (branch, _) in BRANCHES {
        crate::install::copy_tree(&work.join(branch).join("Shaders"), &ready);
        crate::install::copy_tree(&work.join(branch).join("Textures"), &textures);
    }
    if !ready.join(HEADER).is_file() {
        return Err(fmt("the download did not bring {}", &[&HEADER]));
    }
    let shaders: PathBuf = data.join("Shaders").join(FOLDER);
    if shaders.exists() {
        // De novo, a pedido (`lrctl effects download`): completa o que falta e não troca o que a pessoa mudou.
        crate::install::copy_tree(&ready, &shaders);
    } else {
        std::fs::create_dir_all(data.join("Shaders")).and_then(|()| std::fs::rename(&ready, &shaders)).map_err(|e| format!("{}: {e}", shaders.display()))?;
    }
    let effects = std::fs::read_dir(&shaders).map_err(|e| e.to_string())?;
    Ok(effects.flatten().filter(|e| e.path().extension().is_some_and(|x| x.eq_ignore_ascii_case("fx"))).count())
}

/// Na abertura do painel de um pacote: se faltam, baixa em segundo plano.
pub fn download_if_missing() {
    if !crate::install::is_packaged() || !missing(&config::Config::load()) {
        return;
    }
    let _ = std::thread::Builder::new().name("baixa-efeitos".into()).spawn(|| match download(&config::Config::load()) {
        Ok(count) => println!("{}", fmt("{} effects downloaded from the ReShade repository", &[&count])),
        Err(e) => eprintln!("{}", fmt("could not download the ReShade effects: {}", &[&e])),
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folder(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("lr-community-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn the_commits_are_the_ones_the_project_is_tested_with() {
        let deps = include_str!("../../../tools/fx2spv/deps.sh");
        for (branch, commit) in BRANCHES {
            assert!(deps.contains(&format!("SHADERS_{}_COMMIT={commit}", branch.to_uppercase())), "{branch}");
        }
    }

    #[test]
    fn only_who_has_no_collection_gets_the_download() {
        let data = folder("missing");
        let config = |dir: Option<&Path>, paths: Vec<config::SearchPath>| config::Config { data_dir: dir.map(Path::to_path_buf), effect_paths: paths, ..config::Config::load() };
        let shaders = config::SearchPath { dir: data.join("Shaders"), recursive: true };
        std::fs::create_dir_all(data.join("Shaders/Pack/deep")).unwrap();
        assert!(missing(&config(Some(&data), vec![shaders.clone()])));
        assert!(!missing(&config(None, vec![shaders.clone()])), "sem pasta de dados não há onde pôr");
        std::fs::write(data.join("Shaders/Pack/deep").join(HEADER), "").unwrap();
        assert!(!missing(&config(Some(&data), vec![shaders.clone()])));
        assert!(missing(&config(Some(&data), vec![config::SearchPath::flat(data.join("Shaders"))])), "uma busca sem subpastas não o acharia");
        // A pasta já criada, mesmo vazia: a pessoa decidiu.
        std::fs::remove_dir_all(data.join("Shaders/Pack")).unwrap();
        std::fs::create_dir_all(data.join("Shaders").join(FOLDER)).unwrap();
        assert!(!missing(&config(Some(&data), vec![shaders])));
        std::fs::remove_dir_all(&data).unwrap();
    }

    #[test]
    fn what_was_downloaded_goes_to_its_own_folder_and_never_replaces_a_file() {
        let data = folder("install");
        let work = data.join("trabalho");
        let archive = |header: bool| {
            for (branch, file) in [("slim", "Deband.fx"), ("legacy", "Bloom.FX")] {
                std::fs::create_dir_all(work.join(branch).join("Shaders")).unwrap();
                std::fs::create_dir_all(work.join(branch).join("Textures")).unwrap();
                std::fs::write(work.join(branch).join("Shaders").join(file), "baixado").unwrap();
                std::fs::write(work.join(branch).join("Textures").join(format!("{branch}.png")), "").unwrap();
            }
            if header {
                std::fs::write(work.join("slim/Shaders").join(HEADER), "").unwrap();
            }
        };
        archive(false);
        assert!(install(&work, &data).is_err(), "sem o cabeçalho não é o que se pediu");
        assert!(!data.join("Shaders").join(FOLDER).exists());
        std::fs::remove_dir_all(&work).unwrap();
        archive(true);
        assert_eq!(install(&work, &data), Ok(2));
        assert!(data.join("Textures").join(FOLDER).join("legacy.png").is_file());
        std::fs::write(data.join("Shaders").join(FOLDER).join("Deband.fx"), "da pessoa").unwrap();
        std::fs::remove_dir_all(&work).unwrap();
        archive(true);
        assert_eq!(install(&work, &data), Ok(2));
        assert_eq!(std::fs::read_to_string(data.join("Shaders").join(FOLDER).join("Deband.fx")).unwrap(), "da pessoa");
        std::fs::remove_dir_all(&data).unwrap();
    }
}
