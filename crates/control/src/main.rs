//! `lrctl`: o app de controle do linux-reshade.
//!
//! - `lrctl on|off|toggle|status`: liga/desliga os efeitos.
//! - `lrctl daemon`: fica residente e reage ao atalho global.
//! - `lrctl use|current`: escolhe o efeito que a layer carrega.
//! - `lrctl uniforms|get|set|reset`: lê e altera os parâmetros do efeito em tempo real.

mod backend;
mod bindings;
mod cli;
mod commands;
mod daemon;
mod preset_cmd;

use std::process::ExitCode;
use control_core::i18n::fmt;

/// `lrctl layers | head -1`: quem para de ler a saída encerra o comando em silêncio, como nos outros programas de terminal. O Rust ignora o
/// SIGPIPE, e aí o `println!` entra em pânico. O daemon, os atalhos e o vigia ficam de fora: eles não podem morrer porque alguém fechou o log.
fn quit_when_output_closes() {
    const SIGPIPE: i32 = 13;
    const SIG_DFL: usize = 0;
    unsafe extern "C" {
        fn signal(signal: i32, handler: usize) -> usize;
    }
    // SAFETY: `signal` é da libc que o std já usa; volta à ação padrão do sistema, sem instalar função nenhuma.
    unsafe { signal(SIGPIPE, SIG_DFL) };
}

fn main() -> ExitCode {
    control_core::install::restore_outer_library_path();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let command = match cli::parse(&args) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("lrctl: {e}\n\n{}", control_core::i18n::tr(cli::USAGE));
            return ExitCode::from(2);
        }
    };
    if !matches!(command, cli::Command::Daemon | cli::Command::Keys | cli::Command::Watch) {
        quit_when_output_closes();
    }
    let state = match ipc::Writer::create() {
        Ok(w) => w,
        Err(e) => {
            eprintln!("{}", fmt("lrctl: could not open {}: {}", &[&ipc::state_path().display(), &e]));
            return ExitCode::FAILURE;
        }
    };
    commands::run(command, &state)
}
