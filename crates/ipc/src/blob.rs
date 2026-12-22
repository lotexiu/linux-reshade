//! Bloco de bytes publicado por um escritor e lido sem bloqueio por leitores (um *seqlock*). Serve
//! aos canais do app de controle para a layer:
//!
//! - [`Params`]: a imagem do buffer de uniforms de um efeito, copiada pela layer a cada frame;
//! - [`Selection`]: o caminho do bundle que a layer deve carregar;
//! - o plano do jogo e o texto de status de cada layer.
//!
//! É um *seqlock*: o contador `seq` é ímpar enquanto alguém escreve e par quando o conteúdo é
//! consistente. O leitor só aceita uma cópia se `seq` era par e não mudou durante a leitura, então
//! nunca vê dados "rasgados", e nunca bloqueia nem faz syscall. Os dados ficam em palavras atômicas
//! (acessos `Relaxed`) para que a leitura concorrente não seja uma corrida de dados.
//!
//! Cada bloco leva uma etiqueta (`tag`): nos parâmetros, o `bundle_id` do efeito a que pertencem (a
//! layer só aplica um bloco do efeito que ela mesma carregou, então valores de outro efeito nunca
//! vazam para este); na seleção, uma constante.
//!
//! Um escritor que segura `seq` ímpar por mais de [`STUCK_WRITER`] é considerado morto e outro toma
//! o lugar dele. Para o escritor lento que só estava preemptado não estragar o bloco ao retomar, o
//! `seq` ímpar é um *token de posse* único de quem escreve: quem rouba grava um token ímpar novo
//! (não o par seguinte), quem foi roubado confere o token antes de cada palavra e só fecha com um
//! CAS do seu token para o par seguinte. Ao perceber que perdeu a posse, ele para de escrever,
//! invalida o bloco (se ninguém está escrevendo) e devolve [`PublishError::Superseded`]: perde-se
//! uma publicação, nunca se aceita um rasgo. A palavra que porventura já tiver sido gravada depois
//! do roubo (entre a conferência do token e a gravação) é detectada pelo `checksum` de 64 bits do
//! cabeçalho, que o leitor confere sobre etiqueta, tamanho e dados antes de aceitar a cópia.

use std::hint::spin_loop;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering, fence};
use std::time::{Duration, Instant};
use i18n::{fmt, tr};

/// Tamanho máximo dos parâmetros: o mínimo que o Vulkan garante para um buffer de uniforms.
pub const MAX_PARAM_BYTES: usize = 16384;
/// Tamanho máximo do caminho do bundle selecionado.
pub const MAX_SELECTION_BYTES: usize = 1024;

/// Um escritor que não termina em tanto tempo é considerado morto no meio da escrita.
const STUCK_WRITER: Duration = Duration::from_millis(50);
const READ_ATTEMPTS: usize = 16;

#[repr(C)]
pub(crate) struct Blob<const WORDS: usize> {
    seq: AtomicU32,
    len: AtomicU32,
    tag: AtomicU64,
    /// FNV-1a de 64 bits sobre etiqueta, tamanho e dados publicados (0 só no bloco nunca publicado).
    checksum: AtomicU64,
    words: [AtomicU32; WORDS],
}

pub(crate) type Params = Blob<{ MAX_PARAM_BYTES / 4 }>;
pub(crate) type Selection = Blob<{ MAX_SELECTION_BYTES / 4 }>;
pub(crate) type PlanBlob = Blob<{ crate::plan::MAX_PLAN_BYTES / 4 }>;

/// Resultado de uma tentativa de leitura.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Snapshot {
    /// Cópia consistente de `len` bytes (pode ser 0: bloco vazio ou nunca publicado).
    Consistent { len: usize },
    /// O bloco publicado tem outra etiqueta; nada foi copiado.
    Mismatch,
    /// A leitura caiu no meio de uma escrita; tente de novo depois.
    Torn,
}

#[derive(Debug, PartialEq, Eq)]
pub enum PublishError {
    /// Os dados não cabem no bloco.
    TooLarge { len: usize, max: usize },
    /// Outro escritor tomou o bloco (este demorou demais e foi dado como morto): nada foi publicado.
    Superseded,
}

impl std::fmt::Display for PublishError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PublishError::TooLarge { len, max } => write!(f, "{}", fmt("{} bytes (maximum {})", &[&len, &max])),
            PublishError::Superseded => write!(f, "{}", tr("publication superseded by another writer")),
        }
    }
}

impl std::error::Error for PublishError {}

/// FNV-1a de 64 bits sobre a etiqueta, o tamanho e os dados: detecta a palavra que um escritor
/// roubado gravou por cima do bloco de quem roubou. Não é criptográfico (quem escreve no bloco é o
/// próprio usuário); só precisa não colidir por acidente.
fn checksum(tag: u64, data: &[u8]) -> u64 {
    let mut hash = 0xCBF2_9CE4_8422_2325u64;
    let mut feed = |bytes: &[u8]| {
        for &b in bytes {
            hash = (hash ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01B3);
        }
    };
    feed(&tag.to_le_bytes());
    feed(&(data.len() as u32).to_le_bytes());
    feed(data);
    hash
}

impl<const WORDS: usize> Blob<WORDS> {
    const MAX_BYTES: usize = WORDS * 4;

    /// Publica `data` com a etiqueta `tag`. Vários escritores se revezam.
    pub(crate) fn publish(&self, tag: u64, data: &[u8]) -> Result<(), PublishError> {
        self.publish_hooked(tag, data, &mut || {})
    }

    /// Como [`Blob::publish`], mas chama `hook` uma vez no meio da escrita (só os testes usam, para
    /// forçar o interleaving de um escritor lento que é roubado e retoma).
    pub(crate) fn publish_hooked(&self, tag: u64, data: &[u8], hook: &mut dyn FnMut()) -> Result<(), PublishError> {
        if data.len() > Self::MAX_BYTES {
            return Err(PublishError::TooLarge { len: data.len(), max: Self::MAX_BYTES });
        }
        // Toma a posse: o token é o `seq` ímpar gravado. Roubar um escritor dado como morto grava
        // outro ímpar (o dele + 2), nunca um par: o bloco continua "escrevendo" para os leitores e
        // o token do roubado deixa de valer.
        let started = Instant::now();
        let mut spins = 0u32;
        let token = loop {
            let s = self.seq.load(Ordering::Relaxed);
            let claim = if s.is_multiple_of(2) {
                Some(s.wrapping_add(1))
            } else if started.elapsed() > STUCK_WRITER {
                Some(s.wrapping_add(2))
            } else {
                None
            };
            if let Some(token) = claim
                && self.seq.compare_exchange(s, token, Ordering::Acquire, Ordering::Relaxed).is_ok()
            {
                break token;
            }
            // Quem espera não pode roubar a CPU de quem escreve (senão o dono passa do prazo e é
            // roubado à toa): gira um pouco e depois dorme em fatias curtas.
            spins += 1;
            if spins < 64 {
                spin_loop();
            } else {
                std::thread::sleep(Duration::from_micros(50));
            }
        };
        fence(Ordering::Release); // o token precisa ser visível antes dos dados
        let half = data.len().div_ceil(8);
        for (i, chunk) in data.chunks(4).enumerate() {
            if self.seq.load(Ordering::Relaxed) != token {
                return Err(self.superseded());
            }
            if i == half {
                hook();
            }
            let mut word = [0u8; 4];
            word[..chunk.len()].copy_from_slice(chunk);
            self.words[i].store(u32::from_le_bytes(word), Ordering::Relaxed);
        }
        if self.seq.load(Ordering::Relaxed) != token {
            return Err(self.superseded());
        }
        self.len.store(data.len() as u32, Ordering::Relaxed);
        self.tag.store(tag, Ordering::Relaxed);
        self.checksum.store(checksum(tag, data), Ordering::Relaxed);
        // Fecha só se ainda é o dono: se foi roubado no meio, o `seq` é de outro e o CAS falha.
        match self.seq.compare_exchange(token, token.wrapping_add(1), Ordering::Release, Ordering::Relaxed) {
            Ok(_) => Ok(()),
            Err(_) => Err(self.superseded()),
        }
    }

    /// Perdeu a posse: para de escrever e, se ninguém está escrevendo agora, invalida o bloco (a
    /// palavra gravada depois do roubo pode ter rasgado a publicação de quem roubou). O próximo
    /// escritor assume depois do prazo de sempre, como se um escritor tivesse morrido.
    fn superseded(&self) -> PublishError {
        for _ in 0..READ_ATTEMPTS {
            let s = self.seq.load(Ordering::Relaxed);
            if s % 2 == 1 {
                break; // outro escritor está no meio: o bloco é dele, não mexer
            }
            if self.seq.compare_exchange(s, s.wrapping_add(1), Ordering::AcqRel, Ordering::Relaxed).is_ok() {
                break;
            }
        }
        PublishError::Superseded
    }

    /// Tenta copiar para `out` o bloco publicado com a etiqueta `tag` (no máximo `out.len()` bytes).
    pub(crate) fn snapshot(&self, tag: u64, out: &mut [u8]) -> Snapshot {
        for _ in 0..READ_ATTEMPTS {
            let s1 = self.seq.load(Ordering::Acquire);
            if s1 % 2 == 1 {
                spin_loop();
                continue;
            }
            let published_tag = self.tag.load(Ordering::Relaxed);
            if published_tag != tag {
                // Etiqueta diferente só é definitiva se o bloco não estava mudando: no meio de uma
                // escrita ela confunde rasgo com "outro efeito" e reseta os parâmetros à toa.
                fence(Ordering::Acquire);
                if self.seq.load(Ordering::Relaxed) == s1 {
                    return Snapshot::Mismatch;
                }
                continue;
            }
            let len = self.len.load(Ordering::Relaxed) as usize;
            let stored = self.checksum.load(Ordering::Relaxed);
            if len > Self::MAX_BYTES {
                spin_loop();
                continue;
            }
            // Copia o prefixo que cabe e confere o checksum do bloco inteiro (mesmo o que não coube).
            let n = len.min(out.len());
            let mut hash = 0xCBF2_9CE4_8422_2325u64;
            let mut feed = |bytes: &[u8]| {
                for &b in bytes {
                    hash = (hash ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01B3);
                }
            };
            feed(&tag.to_le_bytes());
            feed(&(len as u32).to_le_bytes());
            for (i, word) in self.words.iter().enumerate().take(len.div_ceil(4)) {
                let bytes = word.load(Ordering::Relaxed).to_le_bytes();
                let take = (len - i * 4).min(4);
                feed(&bytes[..take]);
                let copied = n.saturating_sub(i * 4).min(take);
                out[i * 4..i * 4 + copied].copy_from_slice(&bytes[..copied]);
            }
            fence(Ordering::Acquire);
            if self.seq.load(Ordering::Relaxed) != s1 {
                continue;
            }
            // O bloco nunca publicado (tudo zero) é o vazio consistente; qualquer outro precisa do
            // checksum bater, senão é rasgo de um escritor roubado e não se aceita.
            if hash == stored || (len == 0 && tag == 0 && stored == 0) {
                return Snapshot::Consistent { len: n };
            }
            spin_loop();
        }
        Snapshot::Torn
    }

    /// Copia para `out` o bloco com a etiqueta `tag`. `None` se não há bloco dessa etiqueta, se está
    /// vazio ou se a leitura não conseguiu uma cópia consistente (o chamador tenta no próximo frame).
    /// Devolve quantos bytes foram copiados (no máximo `out.len()`).
    pub(crate) fn read(&self, tag: u64, out: &mut [u8]) -> Option<usize> {
        match self.snapshot(tag, out) {
            Snapshot::Consistent { len } if len > 0 => Some(len),
            _ => None,
        }
    }

    /// Número da publicação atual: muda a cada `publish`. Uma leitura barata para saber se algo mudou.
    pub(crate) fn generation(&self) -> u32 {
        self.seq.load(Ordering::Acquire) / 2
    }

    /// Etiqueta do bloco publicado (0 se nunca foi publicado).
    pub(crate) fn published_tag(&self) -> u64 {
        self.tag.load(Ordering::Relaxed)
    }

    /// Volta ao bloco nunca publicado. Só na (re)inicialização do arquivo: conteúdo de um layout
    /// anterior não pode voltar a valer com o cabeçalho novo.
    pub(crate) fn reset(&self) {
        self.len.store(0, Ordering::Relaxed);
        self.tag.store(0, Ordering::Relaxed);
        self.checksum.store(0, Ordering::Relaxed);
        self.seq.store(0, Ordering::Release);
    }

    #[cfg(test)]
    pub(crate) fn force_seq(&self, value: u32) {
        self.seq.store(value, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::thread;

    fn params() -> Arc<Params> {
        // SAFETY: atomics com todos os bits em zero são valores válidos.
        Arc::from(unsafe { Box::<Params>::new_zeroed().assume_init() })
    }

    #[test]
    fn a_published_block_is_read_back_exactly() {
        let p = params();
        p.publish(7, &[1, 2, 3, 4, 5, 6, 7]).unwrap();
        let mut out = [0u8; 16];
        assert_eq!(p.read(7, &mut out), Some(7));
        assert_eq!(&out[..7], &[1, 2, 3, 4, 5, 6, 7]);
        assert_eq!(&out[7..], &[0u8; 9], "não escreve além do que foi publicado");
    }

    #[test]
    fn another_effects_block_is_never_returned() {
        let p = params();
        p.publish(7, &[9; 8]).unwrap();
        let mut out = [0u8; 8];
        assert_eq!(p.read(8, &mut out), None);
        assert_eq!(out, [0u8; 8], "nada é copiado");
        assert_eq!(p.published_tag(), 7);
    }

    #[test]
    fn nothing_published_reads_as_none() {
        let p = params();
        assert_eq!(p.read(0, &mut [0u8; 4]), None, "bloco vazio");
        assert_eq!(p.read(5, &mut [0u8; 4]), None);
    }

    #[test]
    fn a_shorter_destination_gets_a_prefix() {
        let p = params();
        p.publish(1, &[1, 2, 3, 4, 5, 6, 7, 8]).unwrap();
        let mut out = [0u8; 5];
        assert_eq!(p.read(1, &mut out), Some(5));
        assert_eq!(out, [1, 2, 3, 4, 5]);
    }

    #[test]
    fn oversized_blocks_are_refused_and_leave_the_old_one() {
        let p = params();
        p.publish(1, &[1; 8]).unwrap();
        assert_eq!(p.publish(1, &vec![0u8; MAX_PARAM_BYTES + 1]), Err(PublishError::TooLarge { len: MAX_PARAM_BYTES + 1, max: MAX_PARAM_BYTES }));
        let mut out = [0u8; 8];
        assert_eq!(p.read(1, &mut out), Some(8));
        assert_eq!(out, [1; 8]);
        assert!(p.publish(1, &vec![0u8; MAX_PARAM_BYTES]).is_ok(), "o limite exato cabe");
    }

    #[test]
    fn a_writer_that_died_mid_write_does_not_block_the_next_one() {
        let p = params();
        p.publish(1, &[1; 4]).unwrap();
        p.force_seq(3); // contador ímpar: simula um escritor que morreu escrevendo
        // O leitor não vê um bloco consistente enquanto o contador está ímpar...
        assert_eq!(p.read(1, &mut [0u8; 4]), None);
        // ...e o próximo escritor assume depois do prazo e deixa tudo consistente de novo.
        let started = Instant::now();
        p.publish(1, &[2; 4]).unwrap();
        assert!(started.elapsed() >= STUCK_WRITER, "esperou o prazo antes de assumir");
        let mut out = [0u8; 4];
        assert_eq!(p.read(1, &mut out), Some(4));
        assert_eq!(out, [2; 4]);
    }

    /// O leitor nunca pode ver um bloco misturado de duas publicações. Cada bloco tem todos os bytes
    /// iguais; qualquer leitura bem-sucedida tem de ter todos iguais, com escrita e leitura concorrentes.
    ///
    /// O escritor descansa entre as publicações: um seqlock deixa o leitor sem vez se o escritor nunca
    /// para (as leituras são recusadas, nunca erradas). Na prática um humano mexendo num slider escreve
    /// centenas de vezes por segundo, no máximo, e o leitor só tenta de novo no frame seguinte.
    #[test]
    fn readers_never_see_a_torn_block() {
        let p = params();
        let writer = {
            let p = p.clone();
            thread::spawn(move || {
                let end = Instant::now() + Duration::from_millis(300);
                let mut i = 0u32;
                while Instant::now() < end {
                    p.publish(42, &[(i % 251) as u8; 1024]).unwrap();
                    i += 1;
                    thread::sleep(Duration::from_micros(50));
                }
                i
            })
        };
        let readers: Vec<_> = (0..3)
            .map(|_| {
                let p = p.clone();
                thread::spawn(move || {
                    let end = Instant::now() + Duration::from_millis(300);
                    let (mut ok, mut torn) = (0u32, 0u32);
                    let mut out = vec![0u8; 1024];
                    while Instant::now() < end {
                        if let Some(n) = p.read(42, &mut out) {
                            ok += 1;
                            if out[..n].iter().any(|&b| b != out[0]) {
                                torn += 1;
                            }
                        }
                    }
                    (ok, torn)
                })
            })
            .collect();
        let writes = writer.join().unwrap();
        for r in readers {
            let (ok, torn) = r.join().unwrap();
            assert_eq!(torn, 0, "leitura rasgada");
            assert!(ok > 100, "o leitor quase não conseguiu ler ({ok}) durante {writes} escritas");
        }
    }

    #[test]
    fn two_writers_take_turns_without_corrupting_the_block() {
        let p = params();
        let spawn = |value: u8| {
            let p = p.clone();
            thread::spawn(move || {
                for _ in 0..2000 {
                    // Perder uma publicação para o outro escritor é aceitável; rasgar, não.
                    match p.publish(1, &[value; 256]) {
                        Ok(()) | Err(PublishError::Superseded) => {}
                        Err(e) => panic!("{e}"),
                    }
                }
            })
        };
        let (a, b) = (spawn(0xAA), spawn(0x55));
        a.join().unwrap();
        b.join().unwrap();
        let mut out = [0u8; 256];
        assert_eq!(p.read(1, &mut out), Some(256));
        assert!(out.iter().all(|&x| x == out[0]) && (out[0] == 0xAA || out[0] == 0x55), "o bloco final é de um dos escritores, inteiro");
    }

    #[test]
    fn generation_changes_on_every_publication_and_only_then() {
        let p = params();
        let g0 = p.generation();
        let mut out = [0u8; 4];
        p.read(1, &mut out);
        assert_eq!(p.generation(), g0, "ler não muda a geração");
        p.publish(1, &[1; 4]).unwrap();
        let g1 = p.generation();
        assert_ne!(g0, g1);
        p.publish(1, &[1; 4]).unwrap();
        assert_ne!(g1, p.generation(), "mesmo conteúdo publicado de novo é outra publicação");
    }

    #[test]
    fn snapshot_tells_empty_apart_from_mismatched() {
        let p = params();
        let mut out = [0u8; 8];
        assert_eq!(p.snapshot(0, &mut out), Snapshot::Consistent { len: 0 }, "nunca publicado");
        p.publish(4, &[]).unwrap();
        assert_eq!(p.snapshot(4, &mut out), Snapshot::Consistent { len: 0 }, "publicado vazio (limpo)");
        assert_eq!(p.snapshot(5, &mut out), Snapshot::Mismatch);
        p.force_seq(1);
        assert_eq!(p.snapshot(4, &mut out), Snapshot::Torn);
    }

    #[test]
    fn a_selection_blob_is_smaller_and_enforces_its_own_limit() {
        // SAFETY: atomics com todos os bits em zero são valores válidos.
        let s: Box<Selection> = unsafe { Box::<Selection>::new_zeroed().assume_init() };
        assert!(s.publish(1, &vec![b'x'; MAX_SELECTION_BYTES]).is_ok());
        assert_eq!(
            s.publish(1, &vec![b'x'; MAX_SELECTION_BYTES + 1]),
            Err(PublishError::TooLarge { len: MAX_SELECTION_BYTES + 1, max: MAX_SELECTION_BYTES })
        );
    }
    /// Reprodução do A6: B escreve metade e pausa; C rouba (passou o prazo) e publica inteiro;
    /// B retoma. O leitor nunca pode aceitar a mistura (primeiro byte de C, último de B).
    #[test]
    fn a_stolen_slow_writer_never_tears_the_block() {
        let p = params();
        p.publish(1, &[0xAA; 256]).unwrap();
        let thief = p.clone();
        let mut hook = move || {
            thread::sleep(STUCK_WRITER + Duration::from_millis(20));
            thief.publish(1, &[0xCC; 256]).unwrap();
        };
        assert_eq!(p.publish_hooked(1, &[0xBB; 256], &mut hook), Err(PublishError::Superseded), "quem foi roubado perde a publicação");
        let mut out = [0u8; 256];
        if let Some(n) = p.read(1, &mut out) {
            assert!(out[..n].iter().all(|&b| b == out[0]), "bloco rasgado aceito: first={:#x} last={:#x}", out[0], out[n - 1]);
        }
        // E o bloco se recupera na publicação seguinte.
        p.publish(1, &[0xDD; 256]).unwrap();
        assert_eq!(p.read(1, &mut out), Some(256));
        assert!(out.iter().all(|&b| b == 0xDD));
    }
    /// Com um terceiro escritor: B é roubado por C, C é roubado por D. Nenhum dos roubados fecha o
    /// bloco por cima, e o leitor só aceita um bloco inteiro (o de D) ou nenhum.
    #[test]
    fn a_third_writer_stealing_again_never_tears_the_block() {
        let p = params();
        p.publish(1, &[0xAA; 256]).unwrap();
        let (second, third) = (p.clone(), p.clone());
        let mut hook_b = move || {
            thread::sleep(STUCK_WRITER + Duration::from_millis(20));
            let third = third.clone();
            let mut hook_c = move || {
                thread::sleep(STUCK_WRITER + Duration::from_millis(20));
                third.publish(1, &[0xDD; 256]).unwrap();
            };
            assert_eq!(second.publish_hooked(1, &[0xCC; 256], &mut hook_c), Err(PublishError::Superseded));
        };
        assert_eq!(p.publish_hooked(1, &[0xBB; 256], &mut hook_b), Err(PublishError::Superseded));
        let mut out = [0u8; 256];
        if let Some(n) = p.read(1, &mut out) {
            assert!(out[..n].iter().all(|&b| b == 0xDD), "só o bloco inteiro do último escritor: first={:#x} last={:#x}", out[0], out[n - 1]);
        }
        p.publish(1, &[0xEE; 256]).unwrap();
        assert_eq!(p.read(1, &mut out), Some(256));
        assert!(out.iter().all(|&b| b == 0xEE), "o bloco se recupera");
    }

    #[test]
    fn a_word_written_over_a_published_block_is_detected() {
        let p = params();
        p.publish(1, &[0xCC; 256]).unwrap();
        // A palavra que um escritor roubado grava depois do fechamento de quem roubou.
        p.words[50].store(u32::from_le_bytes([0xBB; 4]), Ordering::Relaxed);
        assert_eq!(p.read(1, &mut [0u8; 256]), None, "checksum não bate: rasgo recusado");
        assert_eq!(p.snapshot(1, &mut [0u8; 256]), Snapshot::Torn);
    }

    #[test]
    fn a_different_tag_mid_write_is_torn_not_mismatched() {
        let p = params();
        p.publish(4, &[1; 8]).unwrap();
        p.force_seq(3); // escrevendo: a etiqueta pode ainda ser a da publicação anterior
        assert_eq!(p.snapshot(5, &mut [0u8; 8]), Snapshot::Torn);
    }
}
