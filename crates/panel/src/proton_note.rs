//! O que dizer à pessoa sobre Proton e modo seguro do jogo escolhido, e o estado do
//! interruptor. O automático só avisa: a causa da falha foi achada e corrigida na layer (ver
//! `control_core::proton`).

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
    /// Qual Proton foi detectado, para mostrar ao lado do interruptor (`None`: jogo fechado, ou o aviso já o diz).
    pub detected: Option<String>,
    /// O aviso pede atenção (risco relatado ou pendente).
    pub attention: bool,
    /// A nota dentro do editor de definições, quando há o que avisar ali.
    pub macro_note: Option<String>,
}

/// Monta a vista a partir da avaliação, da detecção (se o jogo está aberto) e do pendente.
pub fn view(assessment: &Assessment, detection: Option<&Detection>, pending: bool) -> ProtonView {
    let detected_experimental = detection.is_some_and(|d| d.kind == Kind::Experimental);
    let (mut text, attention) = match (assessment.reason, detection) {
        (Reason::DetectedExperimental, _) | (Reason::ManualOff, Some(Detection { kind: Kind::Experimental, .. })) => (
            tr("Detected as Proton Experimental: definition changes apply live. If the game freezes after a change, turn safe mode on.").to_string(),
            true,
        ),
        (Reason::ManualOn, _) => (
            tr("Safe mode is on for this game (set by hand): changes that would rebuild the effect chain are saved now and apply on the next opening.").to_string(),
            false,
        ),
        (Reason::ManualOff, _) => (String::new(), false),
        (Reason::NotDetected, _) => (String::new(), false),
    };
    let detected = detection.filter(|d| d.kind != Kind::Experimental).map(|d| match d.kind {
        Kind::Unknown => tr("Proton not identified").to_string(),
        kind => fmt("Detected as {}.", &[&tr_dyn(kind.label())]),
    });
    if pending {
        if !text.is_empty() {
            text.push(' ');
        }
        text.push_str(tr("A change is pending and will apply on the next opening."));
    }
    let macro_note = if assessment.active {
        Some(tr("Safe mode: changing definitions is saved now and applies on the next opening of the game.").to_string())
    } else if detected_experimental {
        Some(tr("Detected as Proton Experimental: if the game freezes after a change here, turn safe mode on.").to_string())
    } else {
        None
    };
    ProtonView { setting: assessment.setting, active: assessment.active, pending, text, detected, attention: attention || pending, macro_note }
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
    fn automatic_warns_about_experimental_without_deferring_and_manual_on_defers() {
        let d = detection(Kind::Experimental);
        let v = view(&assess(SafeMode::Auto, &d), Some(&d), false);
        assert!(!v.active && v.attention);
        assert!(v.text.contains("Detected as Proton Experimental") && v.text.contains("apply live"), "{}", v.text);
        assert!(v.macro_note.as_deref().is_some_and(|n| n.contains("turn safe mode on")), "{:?}", v.macro_note);
        let on = view(&assess(SafeMode::On, &d), Some(&d), false);
        assert!(on.active && on.macro_note.as_deref().is_some_and(|n| n.contains("next opening")), "{on:?}");
        let pending = view(&assess(SafeMode::On, &d), Some(&d), true);
        assert!(pending.pending && pending.text.contains("pending"), "{}", pending.text);
    }

    #[test]
    fn manual_off_on_experimental_still_warns_and_unknown_just_says_so() {
        let d = detection(Kind::Experimental);
        let v = view(&assess(SafeMode::Off, &d), Some(&d), false);
        assert!(!v.active && v.attention && v.text.contains("apply live"), "{}", v.text);
        assert!(v.macro_note.is_some());
        let unknown = detection(Kind::Unknown);
        let v = view(&assess(SafeMode::Auto, &unknown), Some(&unknown), false);
        assert!(!v.active && v.text.is_empty() && v.detected.as_deref() == Some(tr("Proton not identified")), "{v:?}");
        let ge = detection(Kind::Ge);
        let v = view(&assess(SafeMode::Auto, &ge), Some(&ge), false);
        assert!(!v.active && !v.attention && v.macro_note.is_none(), "{v:?}");
        assert!(v.text.is_empty() && v.detected.as_deref().is_some_and(|d| d.contains("GE-Proton")), "nada a avisar: só ao lado do interruptor: {v:?}");
        // Jogo fechado e automático: nada a dizer, mas o interruptor continua existindo.
        let v = view(&assess(SafeMode::Auto, &unknown), None, false);
        assert!(v.text.is_empty() && v.detected.is_none() && v.setting == SafeMode::Auto);
    }
}
