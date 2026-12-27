//! Registro de falhas da layer: um pânico de Rust dentro de um jogo vira um `abort` sem mensagem visível. Com
//! `LINUX_RESHADE_LOG`, o gancho de pânico grava a mensagem, o local e a pilha no log antes de a falha seguir. Com
//! `LINUX_RESHADE_SIGNALS=1` o mesmo vale para SIGSEGV/SIGABRT/SIGBUS/SIGILL (falhas do driver ou do jogo).
//!
//! Nenhum dos dois caminhos passa pelo mutex do log: os dois escrevem direto no fd pré-aberto
//! (`log::write_crash`). Um pânico formatando uma linha de log (mutex preso) ou um sinal no meio
//! de uma escrita travava o processo no handler em vez de deixá-lo degradar/morrer. O handler de
//! sinal também não aloca nem captura pilha: só monta `SINAL <n>` num buffer de pilha e faz
//! `write(2)` — a pilha do sinal se perde, que é o preço de não travar (a do pânico continua).

use std::sync::Once;

unsafe extern "C" {
    fn signal(signum: i32, handler: usize) -> usize;
    fn raise(signum: i32) -> i32;
}

const SIGILL: i32 = 4;
const SIGABRT: i32 = 6;
const SIGBUS: i32 = 7;
const SIGSEGV: i32 = 11;

/// Monta `SINAL <n>\n` em `buf` sem alocar e devolve quantos bytes valem. Separado do handler
/// para poder ser testado sem mandar sinal para ninguém.
fn format_signal(signum: i32, buf: &mut [u8]) -> usize {
    let prefix = b"SINAL ";
    let mut len = 0;
    for &b in prefix {
        if len < buf.len() {
            buf[len] = b;
            len += 1;
        }
    }
    // Dígitos do número (sinais são pequenos e positivos; o sinal de menos é só por segurança).
    let mut digits = [0u8; 11];
    let mut count = 0;
    let mut value = signum.unsigned_abs();
    loop {
        digits[count] = b'0' + (value % 10) as u8;
        count += 1;
        value /= 10;
        if value == 0 {
            break;
        }
    }
    if signum < 0 && len < buf.len() {
        buf[len] = b'-';
        len += 1;
    }
    while count > 0 {
        count -= 1;
        if len < buf.len() {
            buf[len] = digits[count];
            len += 1;
        }
    }
    if len < buf.len() {
        buf[len] = b'\n';
        len += 1;
    }
    len
}

/// Deixa o sinal escrito no log e o repassa ao tratamento padrão (que mata o processo). Só
/// operações seguras dentro de um sinal: buffer de pilha, `write(2)` no fd pré-aberto,
/// `signal`/`raise`. Nada de mutex, alocação ou pilha de chamadas aqui.
extern "C" fn on_signal(signum: i32) {
    let mut buf = [0u8; 32];
    let len = format_signal(signum, &mut buf);
    crate::log::write_crash(&buf[..len]);
    unsafe {
        signal(signum, 0);
        raise(signum);
    }
}

static ONCE: Once = Once::new();

/// Instala o gancho de pânico (uma vez). Só faz algo se o log está ligado: sem log, não há onde escrever e o gancho original
/// do processo fica como estava.
pub fn install() {
    ONCE.call_once(|| {
        if std::env::var_os("LINUX_RESHADE_LOG").is_none_or(|v| v.is_empty()) {
            return;
        }
        // O fd fica aberto desde já: nem o gancho de pânico nem o handler de sinal abrem
        // arquivo nem pegam o mutex do log na hora da falha.
        crate::log::prime_crash_fd();
        let previous = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            let thread = std::thread::current();
            // Formata fora de qualquer lock da layer e escreve direto no fd: se o pânico veio
            // de dentro de uma escrita de log, isto não espera o mutex que ele mesmo prendeu.
            let message = format!("PÂNICO na thread {:?}: {info}\n{}\n", thread.name().unwrap_or("?"), std::backtrace::Backtrace::force_capture());
            crate::log::write_crash(message.as_bytes());
            previous(info);
        }));
        // Opt-in: jogos do Wine/Proton usam o SIGSEGV para si, e trocar o tratamento deles os quebraria.
        if std::env::var_os("LINUX_RESHADE_SIGNALS").is_some_and(|v| v == "1") {
            for sig in [SIGILL, SIGABRT, SIGBUS, SIGSEGV] {
                unsafe { signal(sig, on_signal as extern "C" fn(i32) as usize) };
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn format_signal_writes_the_number_without_allocating() {
        let mut buf = [0u8; 32];
        let len = format_signal(SIGSEGV, &mut buf);
        assert_eq!(&buf[..len], b"SINAL 11\n");
        let len = format_signal(SIGABRT, &mut buf);
        assert_eq!(&buf[..len], b"SINAL 6\n");
    }

    #[test]
    fn format_signal_respects_a_small_buffer() {
        let mut buf = [0u8; 4];
        let len = format_signal(SIGSEGV, &mut buf);
        assert_eq!(&buf[..len], b"SINA");
    }
}
