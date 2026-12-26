//! Teto das linhas de log que saem "a cada mudança".

/// Uma linha por mudança, com teto: depois das [`FREE`](Self::FREE) primeiras, no máximo uma a cada `EVERY` quadros. Numa cena em que a
/// escolha oscila de quadro em quadro, uma linha por mudança são megabytes por minuto. O que o teto segurou não se perde: a diferença para a
/// última linha escrita continua devida e sai quando o prazo passa.
#[derive(Debug)]
pub(crate) struct ChangeLog<K, const EVERY: u64 = 120> {
    last: Option<K>,
    at: u64,
    lines: u32,
}

impl<K, const EVERY: u64> Default for ChangeLog<K, EVERY> {
    fn default() -> Self {
        Self { last: None, at: 0, lines: 0 }
    }
}

impl<K: PartialEq + Clone, const EVERY: u64> ChangeLog<K, EVERY> {
    pub(crate) const FREE: u32 = 20;

    /// É hora de escrever `key`? Se sim, passa a ser a última linha escrita.
    pub(crate) fn due(&mut self, key: &K, frame: u64) -> bool {
        if self.last.as_ref() == Some(key) || (self.lines >= Self::FREE && frame.saturating_sub(self.at) < EVERY) {
            return false;
        }
        *self = Self { last: Some(key.clone()), at: frame, lines: self.lines.saturating_add(1) };
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const EVERY: u64 = 120;

    #[test]
    fn a_choice_that_flips_every_frame_does_not_flood_the_log() {
        let mut log: ChangeLog<u64> = ChangeLog::default();
        let lines = (0..3600u64).filter(|&frame| log.due(&(frame % 2), frame)).count() as u64;
        assert!(lines <= u64::from(ChangeLog::<u64>::FREE) + 3600 / EVERY, "{lines} linhas em 3600 quadros");
    }

    /// O resumo dos passes tem contadores, então muda sempre: numa sessão longa são poucas linhas, e não uma a cada 90 quadros.
    #[test]
    fn a_line_that_always_changes_thins_out_in_a_long_session() {
        let mut log: ChangeLog<u64, 3600> = ChangeLog::default();
        let lines: Vec<u64> = (1..=52_259u64).filter(|frame| frame % 90 == 1).filter(|frame| log.due(frame, *frame)).collect();
        assert_eq!(lines[..20], (0..20).map(|n| 90 * n + 1).collect::<Vec<_>>(), "o começo sai inteiro");
        assert_eq!(lines.len(), 34, "eram 581: {lines:?}");
    }

    #[test]
    fn the_first_changes_are_all_written_and_the_last_one_is_never_lost() {
        let mut log: ChangeLog<u64> = ChangeLog::default();
        for frame in 0..u64::from(ChangeLog::<u64>::FREE) {
            assert!(log.due(&frame, frame), "quadro {frame}");
        }
        let settled = 1000;
        let written: Vec<u64> = (20..400).filter(|&frame| log.due(&settled, frame)).collect();
        assert_eq!(written, [19 + EVERY], "a mudança segurada sai uma vez, no prazo");
    }
}
