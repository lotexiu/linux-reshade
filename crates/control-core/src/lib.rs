//! O que o app de controle faz, sem saber como é apresentado: a linha de comando (`lrctl`) e a interface
//! gráfica usam as mesmas peças.
//!
//! - [`action`]: as ações do usuário (ligar/desligar efeitos) sobre o estado compartilhado
//! - [`analysis`]: o que cada efeito pede e se o runtime dá conta (lista "Adicionar efeito")
//! - [`community`]: os efeitos do repositório do ReShade, baixados na primeira vez
//! - [`compiler`]: compilação sob demanda dos efeitos por resolução, com cache
//! - [`game_plan`]: do preset do jogo ao plano que a layer executa
//! - [`games`]: o preset de cada jogo aberto vira o plano da layer dele
//! - [`layers`]: a lista de jogos com a layer ativa
//! - [`location`]: onde estão os dados do usuário (pastas de shaders, presets, cache)
//! - [`params`]: listar e alterar os parâmetros de um efeito
//! - [`presets`]: editar presets (técnicas, ordem, valores; preset de cada jogo)
//! - [`select`]: escolher o efeito que a layer executa
//! - [`watch`]: o vigia, que mantém compilado o que os jogos abertos precisam
//! - [`doctor`]: checks nomeados e export de diagnóstico com prévia/redação (`lrctl doctor`)
//! - [`proton`]: o modo seguro do Proton Experimental (interruptor manual × detecção da layer)

pub use i18n;
pub mod action;
pub mod analysis;
mod util;
pub mod community;
pub mod compiler;
pub mod doctor;
pub mod flatpak;
pub mod game_plan;
pub mod install;
pub mod games;
pub mod layers;
pub mod location;
pub mod maintenance;
pub mod params;
pub mod patches;
pub mod presets;
pub mod proton;
pub mod select;
pub mod shots;
pub mod tech_keys;
pub mod watch;

/// `println!` do daemon com a hora local na frente (o log vira uma linha do tempo que se casa com a do jogo e a do sistema).
#[macro_export]
macro_rules! logln {
    ($($arg:tt)*) => { println!("[{}] {}", ipc::clock(), format_args!($($arg)*)) };
}

/// O mesmo para `eprintln!`.
#[macro_export]
macro_rules! elogln {
    ($($arg:tt)*) => { eprintln!("[{}] {}", ipc::clock(), format_args!($($arg)*)) };
}
