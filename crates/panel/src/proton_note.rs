//! O que dizer à pessoa sobre Proton e modo seguro do jogo escolhido, e o estado do
//! interruptor. Nenhum texto afirma causa: é "detectado como" e "há relato", porque a causa
//! da falha relatada ao trocar definições ao vivo no Proton Experimental é desconhecida
//! (ver `control_core::proton`).

use control_core::i18n::{fmt, tr, tr_dyn};
use control_core::proton::{Assessment, Reason};
use ipc::proton::{Detection, Kind};
use preset::game::SafeMode;

/// O estado do modo seguro do jogo escolhido, para a tela.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProtonView {
    /// O interruptor gravado no `game.ini`.
    pub setting: SafeMode,
    /// O modo seguro vale agora (manual ou detecção).
    pub active: bool,
    /// Há mudança gravada esperando a próxima abertura.
    pub pending: bool,
    /// O aviso do cabeçalho do jogo (vazio: nada a dizer).
    pub text: String,
    /// O aviso pede atenção (risco relatado ou pendente).
    pub attention: bool,
    /// A nota dentro do editor de definições, quando há o que avisar ali.
    pub macro_note: Option<String>,
}

/// Monta a vista a partir da avaliação, da detecção (se o jogo está aberto) e do pendente.
pub fn view(assessment: &Assessment, detection: Option<&Detection>, pending: bool) -> ProtonView {
    let detected_experimental = detection.is_some_and(|d| d.kind == Kind::Experimental);
    let (mut text, attention) = match (assessment.reason, detection) {
        (Reason::DetectedExperimental, _) => (
            tr("Detected as Proton Experimental. There is a report of a GPU failure when changing definitions live in this Proton; safe mode defers changes that would rebuild the effect chain until the next opening. For live tweaking, GE-Proton is the documented recommendation.").to_string(),
            true,
        ),
        (Reason::ManualOn, _) => (
            tr("Safe mode is on for this game (set by hand): changes that would rebuild the effect chain are saved now and apply on the next opening.").to_string(),
            false,
        ),
        (Reason::ManualOff, _) if detected_experimental => (
            tr("Detected as Proton Experimental, but safe mode is off for this game (set by hand): definition changes apply live. There is a report of a GPU failure when changing definitions live in this Proton.").to_string(),
            true,
        ),
        (Reason::ManualOff, _) => (String::new(), false),
        (Reason::NotDetected, Some(d)) if d.kind == Kind::Unknown => (
            tr("Could not detect which Proton this game uses. If it is Proton Experimental, turn safe mode on here: there is a report of a GPU failure when changing definitions live in that Proton.").to_string(),
            false,
        ),
        (Reason::NotDetected, Some(d)) => (fmt("Detected as {}.", &[&tr_dyn(d.kind.label())]), false),
        (Reason::NotDetected, None) => (String::new(), false),
    };
    if pending {
        if !text.is_empty() {
            text.push(' ');
        }
        text.push_str(tr("A change is pending and will apply on the next opening."));
    }
    let macro_note = if assessment.active {
        Some(tr("Safe mode: changing definitions is saved now and applies on the next opening of the game.").to_string())
    } else if detected_experimental {
        Some(tr("Detected as Proton Experimental: there is a report of a GPU failure when changing definitions live.").to_string())
    } else {
        None
    };
    ProtonView { setting: assessment.setting, active: assessment.active, pending, text, attention: attention || pending, macro_note }
}

#[cfg(test)]
mod tests {
    use super::*;
    use control_core::proton::assess;
    use ipc::proton::Confidence;

    fn detection(kind: Kind) -> Detection {
        Detection { kind, confidence: Confidence::High, detail: String::new(), evidence: Vec::new() }
    }

    #[test]
    fn the_warning_says_detected_as_and_report_never_a_cause() {
        let d = detection(Kind::Experimental);
        let v = view(&assess(SafeMode::Auto, &d), Some(&d), false);
        assert!(v.active && v.attention);
        assert!(v.text.contains("Detected as Proton Experimental"), "{}", v.text);
        assert!(v.text.contains("report of a GPU failure"), "{}", v.text);
        assert!(v.macro_note.as_deref().is_some_and(|n| n.contains("next opening")), "{:?}", v.macro_note);
        let pending = view(&assess(SafeMode::Auto, &d), Some(&d), true);
        assert!(pending.pending && pending.text.contains("pending"), "{}", pending.text);
    }

    #[test]
    fn manual_off_on_experimental_still_warns_and_unknown_asks_for_the_switch() {
        let d = detection(Kind::Experimental);
        let v = view(&assess(SafeMode::Off, &d), Some(&d), false);
        assert!(!v.active && v.attention && v.text.contains("safe mode is off"), "{}", v.text);
        assert!(v.macro_note.is_some());
        let unknown = detection(Kind::Unknown);
        let v = view(&assess(SafeMode::Auto, &unknown), Some(&unknown), false);
        assert!(!v.active && v.text.contains("Could not detect"), "{}", v.text);
        let ge = detection(Kind::Ge);
        let v = view(&assess(SafeMode::Auto, &ge), Some(&ge), false);
        assert!(!v.active && !v.attention && v.text.contains("GE-Proton") && v.macro_note.is_none(), "{v:?}");
        // Jogo fechado e automático: nada a dizer, mas o interruptor continua existindo.
        let v = view(&assess(SafeMode::Auto, &unknown), None, false);
        assert!(v.text.is_empty() && v.setting == SafeMode::Auto);
    }
}
