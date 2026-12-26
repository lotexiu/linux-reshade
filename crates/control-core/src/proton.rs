//! O modo seguro do Proton Experimental: quando ele vale para um jogo aberto.
//!
//! Em novembro de 2026, trocar definições/macros ao vivo num jogo no Proton Experimental podia
//! derrubar a GPU segundos depois (Xid 69 da NVIDIA) — a troca recria a cadeia de efeitos. Em
//! 25/12/2026 a mesma falha apareceu num jogo nativo, sem Proton: vinha de a layer reenviar
//! comandos gravados uma vez, e ela passou a gravá-los a cada quadro (ver "Xid 69" em
//! `docs/arquitetura/depth.md`). O modo seguro foi feito antes disso, como mitigação, e continua
//! ligando sozinho até a correção ter mais tempo de uso: com ele ativo, o vigia não publica plano
//! que recriaria a cadeia com o jogo aberto; a mudança fica gravada no preset e vale na próxima
//! abertura. Ajuste que não recria a cadeia (só valores de uniform, mesma lista de etapas)
//! continua valendo ao vivo.
//!
//! Quem decide: o interruptor manual por jogo (`safe_mode` no `game.ini`) manda; no
//! automático, vale a detecção da layer ([`ipc::proton`]) quando ela diz Proton Experimental
//! com confiança média para cima. Detecção desconhecida não liga nada — quem sabe que usa
//! Experimental liga na mão.

use ipc::proton::{Confidence, Detection, Kind};
use ipc::LiveLayer;
use preset::game::SafeMode;
use std::path::Path;

/// Por que o modo seguro está como está (para o painel e o log dizerem a verdade).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reason {
    /// A pessoa ligou na mão (`safe_mode=on`).
    ManualOn,
    /// A pessoa desligou na mão (`safe_mode=off`), mesmo detectado como Experimental.
    ManualOff,
    /// Automático e detectado como Proton Experimental com confiança suficiente.
    DetectedExperimental,
    /// Automático e não detectado como Experimental (inclui desconhecido).
    NotDetected,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Assessment {
    pub setting: SafeMode,
    pub active: bool,
    pub reason: Reason,
}

/// A decisão pura: interruptor manual × detecção.
pub fn assess(setting: SafeMode, detection: &Detection) -> Assessment {
    let (active, reason) = match setting {
        SafeMode::On => (true, Reason::ManualOn),
        SafeMode::Off => (false, Reason::ManualOff),
        SafeMode::Auto if detection.kind == Kind::Experimental && detection.confidence >= Confidence::Medium => (true, Reason::DetectedExperimental),
        SafeMode::Auto => (false, Reason::NotDetected),
    };
    Assessment { setting, active, reason }
}

/// A detecção de um jogo aberto: a que a layer publicou no status; sem ela (layer antiga), a
/// reserva por `/proc/<pid>` com guarda de identidade pelo executável. Quem chama a cada
/// olhada deve guardar o resultado por layer: ler maps de outro processo não é de graça.
pub fn detection_of(layer: &LiveLayer) -> Detection {
    if let Some(detection) = &layer.status.proton {
        return detection.clone();
    }
    match crate::layers::pid_of(&layer.id).and_then(|pid| pid.parse::<u32>().ok()) {
        Some(pid) => ipc::proton::detect_pid(pid, Some(layer.status.game_id())),
        None => Detection::unknown(vec!["sem detecção da layer e sem pid no id".into()]),
    }
}

/// A avaliação completa de um jogo aberto: interruptor do `game.ini` × detecção.
pub fn assess_layer(presets_dir: &Path, layer: &LiveLayer, detection: &Detection) -> Assessment {
    assess(preset::game::safe_mode(presets_dir, layer.status.game_id()), detection)
}

/// O jogo está aberto com o modo seguro valendo? Então o que refaz a cadeia fica para a próxima abertura, e quem pediu a mudança precisa saber.
pub fn defers_changes(presets_dir: &Path, layers: &[LiveLayer], game: &str) -> bool {
    layers.iter().any(|layer| layer.status.game_id().eq_ignore_ascii_case(game) && assess_layer(presets_dir, layer, &detection_of(layer)).active)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn detection(kind: Kind, confidence: Confidence) -> Detection {
        Detection { kind, confidence, detail: String::new(), evidence: Vec::new() }
    }

    #[test]
    fn the_manual_switch_wins_over_detection_both_ways() {
        let experimental = detection(Kind::Experimental, Confidence::High);
        let ge = detection(Kind::Ge, Confidence::High);
        assert_eq!(assess(SafeMode::On, &ge), Assessment { setting: SafeMode::On, active: true, reason: Reason::ManualOn });
        assert_eq!(assess(SafeMode::Off, &experimental), Assessment { setting: SafeMode::Off, active: false, reason: Reason::ManualOff });
    }

    #[test]
    fn automatic_needs_experimental_with_enough_confidence() {
        assert!(assess(SafeMode::Auto, &detection(Kind::Experimental, Confidence::Medium)).active);
        assert!(assess(SafeMode::Auto, &detection(Kind::Experimental, Confidence::High)).active);
        // Confiança baixa, outro Proton, GE, Wine, nativo e desconhecido não ligam nada.
        for d in [
            detection(Kind::Experimental, Confidence::Low),
            detection(Kind::OtherProton, Confidence::High),
            detection(Kind::Ge, Confidence::High),
            detection(Kind::Wine, Confidence::High),
            detection(Kind::Native, Confidence::Medium),
            detection(Kind::Unknown, Confidence::Low),
        ] {
            let a = assess(SafeMode::Auto, &d);
            assert!(!a.active && a.reason == Reason::NotDetected, "{d:?}");
        }
    }

    #[test]
    fn a_change_is_deferred_only_for_an_open_game_in_safe_mode() {
        let presets = std::env::temp_dir().join(format!("lr-proton-defers-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&presets);
        let open = |app: &str, kind: Kind| {
            let mut status = ipc::LayerStatus { app: app.into(), ..Default::default() };
            status.proton = Some(detection(kind, Confidence::High));
            LiveLayer { id: format!("layer-{app}"), status }
        };
        let layers = [open("Jogo", Kind::Experimental), open("Outro", Kind::Ge)];
        assert!(defers_changes(&presets, &layers, "jogo"));
        assert!(!defers_changes(&presets, &layers, "Outro"));
        assert!(!defers_changes(&presets, &layers, "Fechado"), "sem o jogo aberto não há o que adiar");
        preset::game::set_safe_mode(&presets, "Jogo", SafeMode::Off).unwrap();
        assert!(!defers_changes(&presets, &layers, "Jogo"));
        let _ = std::fs::remove_dir_all(&presets);
    }
}
