//! Proteção contra pânico na fronteira com o jogo.
//!
//! Um pânico de Rust que desenrola até um gancho `extern "system"` aborta o processo inteiro: o
//! jogo morre por um defeito da layer, que é opcional. A regra aqui é degradar: o trabalho da
//! layer roda dentro de [`guarded`]; se panicar, o chamador marca o que ficou não confiável
//! (device, profundidade) como morto e repassa a chamada original ao próximo elo sem efeito, ou
//! devolve o erro seguro da classe do gancho. O repasse em si fica fora do guard: ele é a chamada
//! do jogo, não pode acontecer duas vezes nem ser engolido.
//!
//! O outro lado do mesmo problema é o envenenamento: um pânico segurando um `Mutex`/`RwLock`
//! envenena o lock, e todo `lock().unwrap()` seguinte panica também — uma falha localizada vira
//! crash garantido. [`MutexRecover`]/[`RwLockRecover`] recuperam o guard do poison em vez de
//! panicar. Recuperar não é o mesmo que confiar: quem chama decide, pela classe do gancho, se o
//! estado pode seguir em uso ou se o dono dele é marcado como morto e só o repasse continua (o
//! estado envenenado então só é tocado para destruir/limpar, nunca para desenhar).

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Mutex, MutexGuard, RwLock, RwLockReadGuard, RwLockWriteGuard};

/// Roda `work` capturando um eventual pânico. `Err(())` = panicou; o chamador degrada (marca o
/// estado como morto e repassa a chamada original), nunca deixa o pânico atravessar a FFI.
///
/// `AssertUnwindSafe` é a promessa do chamador: depois de um pânico, nada do que `work` tocou é
/// usado como se estivesse íntegro — ou o dono é marcado como morto, ou o estado é da classe que
/// tolera a interrupção (mapas e contadores de observação, por exemplo).
#[allow(clippy::result_unit_err)] // o erro é só "panicou": quem chama degrada, não há detalhe a carregar
pub fn guarded<T>(work: impl FnOnce() -> T) -> Result<T, ()> {
    catch_unwind(AssertUnwindSafe(work)).map_err(|_| ())
}

/// `Mutex::lock` sem cascata de poison: devolve o guard mesmo se outra thread panicou segurando.
pub trait MutexRecover<T> {
    fn lock_recover(&self) -> MutexGuard<'_, T>;
}

impl<T> MutexRecover<T> for Mutex<T> {
    fn lock_recover(&self) -> MutexGuard<'_, T> {
        self.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// `RwLock::read`/`write` sem cascata de poison.
pub trait RwLockRecover<T> {
    fn read_recover(&self) -> RwLockReadGuard<'_, T>;
    fn write_recover(&self) -> RwLockWriteGuard<'_, T>;
}

impl<T> RwLockRecover<T> for RwLock<T> {
    fn read_recover(&self) -> RwLockReadGuard<'_, T> {
        self.read().unwrap_or_else(|e| e.into_inner())
    }

    fn write_recover(&self) -> RwLockWriteGuard<'_, T> {
        self.write().unwrap_or_else(|e| e.into_inner())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    #[test]
    fn guarded_returns_the_value_when_nothing_panics() {
        assert_eq!(guarded(|| 40 + 2), Ok(42));
    }

    #[test]
    fn guarded_catches_a_panic_and_the_next_call_still_runs() {
        // O processo não aborta e a chamada seguinte (o próximo present, por exemplo) segue.
        assert_eq!(guarded(|| -> i32 { panic!("defeito forçado") }), Err(()));
        assert_eq!(guarded(|| 7), Ok(7));
    }

    #[test]
    fn a_poisoned_mutex_does_not_cascade() {
        let map = Mutex::new(HashMap::from([(1u64, "a")]));
        // Panica segurando o lock: o mutex fica envenenado.
        let _ = guarded(|| {
            let mut guard = map.lock_recover();
            guard.insert(2, "b");
            panic!("defeito forçado segurando o lock");
        });
        assert!(map.is_poisoned());
        // Sem recuperação, cada lock seguinte panicaria; com ela, o estado segue acessível.
        assert_eq!(map.lock_recover().get(&1), Some(&"a"));
        map.lock_recover().insert(3, "c");
        assert_eq!(map.lock_recover().len(), 3);
    }

    #[test]
    fn a_poisoned_rwlock_does_not_cascade() {
        let map = RwLock::new(HashMap::from([(1u64, "a")]));
        let _ = guarded(|| {
            let mut guard = map.write_recover();
            guard.insert(2, "b");
            panic!("defeito forçado segurando o lock");
        });
        assert!(map.is_poisoned());
        assert_eq!(map.read_recover().get(&2), Some(&"b"));
        map.write_recover().insert(3, "c");
        assert_eq!(map.read_recover().len(), 3);
    }
}
