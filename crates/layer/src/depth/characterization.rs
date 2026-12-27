//! Caracterização permanente da decisão ATUAL de depth (fase 4): cada cenário do planejamento
//! registra o comportamento de hoje — inclusive onde ele erra — conferindo escolha/estado pelo
//! mesmo caminho que o diagnóstico estruturado publica (`FrameStats::candidates`, `scene_depth`,
//! `scene_pass`, `sticky_step`). Nenhum teste aqui "corrige" a decisão: onde o atual diverge do
//! desejado, o comentário marca `esperado-atual` × `desejado-fase5`, e a fase 5 (shadow mode
//! primeiro) é quem muda, com estes testes como rede de paridade.

#[cfg(test)]
mod tests {
    use super::super::observe::*;
    use std::collections::HashMap;

    fn info(w: u32, h: u32, format: i32, samples: u32) -> ImageInfo {
        ImageInfo { width: w, height: h, format, samples, sampled: true, usage: 32, mip_levels: 1, array_layers: 1 }
    }

    fn pass(image: u64, draws: u32, vertices: u64) -> PassRecord {
        PassRecord { image, draws, vertices, area: (1920, 1080), ..PassRecord::default() }
    }

    fn frame(passes: &[PassRecord], infos: &[(u64, ImageInfo)], screen: (u32, u32)) -> Vec<Candidate> {
        let infos: HashMap<u64, ImageInfo> = infos.iter().copied().collect();
        let mut stats = FrameStats::default();
        stats.merge(passes, &infos);
        stats.candidates(screen, &HashMap::new())
    }

    /// A regra da limpeza sobre `(desenhos antes, dá para partir)`, todas apagando a profundidade.
    fn scene_clear(events: &[(u32, bool)]) -> Option<u32> {
        let events: Vec<ClearEvent> = events.iter().map(|&(draws_before, splittable)| ClearEvent { draws_before, splittable, depth: true, whole: true }).collect();
        match scene_depth(&events) {
            SceneDepth::Before(n) => Some(n),
            _ => None,
        }
    }

    fn chosen(candidates: &[Candidate]) -> Option<&Candidate> {
        candidates.iter().find(|c| c.chosen)
    }

    /// Sober: duas imagens do mesmo tamanho alternando a vitória.
    /// esperado-atual: a automática troca a cada quadro; o sticky segura a incumbente por 120.
    /// desejado-fase5: score com histerese por evidência, sem depender só de contagem.
    #[test]
    fn characterization_sober_same_size_alternating() {
        let infos = [(1, info(1920, 1080, 129, 1)), (2, info(1920, 1080, 129, 1))];
        let a_wins = frame(&[pass(1, 100, 9000), pass(2, 90, 8000)], &infos, (1920, 1080));
        let b_wins = frame(&[pass(1, 90, 8000), pass(2, 100, 9000)], &infos, (1920, 1080));
        assert_eq!(chosen(&a_wins).unwrap().image, 1);
        assert_eq!(chosen(&b_wins).unwrap().image, 2, "esperado-atual: a automática alterna junto");
        assert_eq!(a_wins[0].signature.occurrence, 1);
        assert_eq!(a_wins[1].signature.occurrence, 2, "idênticas desempatam pela ocorrência");
        let (held, _) = sticky_step((Some(a_wins[0].signature), None, 0), Some(b_wins[1].signature), true, 120);
        assert_eq!(held, Some(a_wins[0].signature), "o sticky segura a incumbente");
    }

    /// FSR/resolução dinâmica: 66% serve, 50% é rejeitada pela regra de proporção/tamanho.
    /// esperado-atual: 50% fica `unusable` mesmo sendo a cena. desejado-fase5: área como sinal
    /// suave, não veto (D1).
    #[test]
    fn characterization_fsr_dynamic_resolution() {
        let at_66 = frame(&[pass(1, 200, 50_000)], &[(1, info(1267, 713, 129, 1))], (1920, 1080));
        assert!(chosen(&at_66).is_some(), "66% é escolhida");
        let at_50 = frame(&[pass(1, 200, 50_000)], &[(1, info(960, 540, 129, 1))], (1920, 1080));
        assert!(chosen(&at_50).is_none(), "esperado-atual: 50% é rejeitada");
        assert_eq!(at_50[0].unusable, Some("different aspect ratio than the screen"));
    }

    /// Atlas de sombras: quadrado perde pela proporção; do tamanho da tela, vence pelos vértices.
    /// esperado-atual: atlas 16:9 com mais vértices vira a cena. desejado-fase5: sinais de
    /// estrutura (viewport por cascata, anexos de cor, clear) rebaixam o atlas.
    #[test]
    fn characterization_shadow_atlas() {
        let infos = [(1, info(2048, 2048, 126, 1)), (2, info(1920, 1080, 129, 1))];
        let c = frame(&[pass(1, 500, 900_000), pass(2, 200, 100_000)], &infos, (1920, 1080));
        assert_eq!(chosen(&c).unwrap().image, 2);
        let infos = [(1, info(1920, 1080, 126, 1)), (2, info(1920, 1080, 129, 1))];
        let c = frame(&[pass(1, 500, 900_000), pass(2, 200, 100_000)], &infos, (1920, 1080));
        assert_eq!(chosen(&c).unwrap().image, 1, "esperado-atual: atlas do tamanho da tela vence");
    }

    /// Deferred clássico: pré-passe e cena na mesma imagem, ou imagens separadas.
    /// esperado-atual: com imagens separadas, a de mais vértices (o pré-passe) vence.
    /// desejado-fase5: segmento pontuado reconhece o pré-passe como parte da cena, não rival.
    #[test]
    fn characterization_deferred_prepass() {
        let mut prepass = pass(1, 300, 200_000);
        prepass.load = LoadOp::Clear;
        let mut scene = pass(1, 200, 150_000);
        scene.load = LoadOp::Load;
        assert_eq!(scene_pass(&[prepass, scene]), None, "mesma imagem sem recomeço: vale inteira");
        let infos = [(1, info(1920, 1080, 129, 1)), (2, info(1920, 1080, 129, 1))];
        let c = frame(&[pass(1, 300, 200_000), pass(2, 200, 150_000)], &infos, (1920, 1080));
        assert_eq!(chosen(&c).unwrap().image, 1, "esperado-atual: o pré-passe vence a cena");
    }

    /// A Hat in Time: muitas limpezas pequenas, a da cena é a primeira relevante (a 2).
    #[test]
    fn characterization_a_hat_in_time_clears() {
        let events: Vec<(u32, bool)> = [0, 333, 2, 13, 2, 2, 1143].iter().map(|d| (*d, true)).collect();
        assert_eq!(scene_clear(&events), Some(2));
    }

    /// A limpeza da cena apaga a profundidade e não dá para partir (consulta aberta): vale a do começo
    /// do quadro, com um quadro de atraso declarado pela idade da foto. O Rocket League era o exemplo,
    /// até a coleta da fase 4 mostrar que a dele só apaga o estêncil (ver os testes de `scene_depth`).
    #[test]
    fn characterization_unsplittable_scene_clear() {
        assert_eq!(scene_clear(&[(0, true), (276, false)]), Some(1));
        assert_eq!(scene_clear(&[(276, false)]), None, "sem limpeza partível antes: nenhuma regra");
    }

    /// MSAA D24/D16: candidata amostrável serve; sem SAMPLED, bloqueia.
    #[test]
    fn characterization_msaa_d24_d16() {
        for format in [129, 124] {
            let c = frame(&[pass(1, 200, 50_000)], &[(1, info(1920, 1080, format, 4))], (1920, 1080));
            assert!(chosen(&c).is_some(), "MSAA amostrável serve (formato {format})");
            let mut no_sampled = info(1920, 1080, format, 4);
            no_sampled.sampled = false;
            let c = frame(&[pass(1, 200, 50_000)], &[(1, no_sampled)], (1920, 1080));
            assert!(chosen(&c).is_none() && c[0].unusable.is_some_and(is_blocking));
        }
    }

    /// Compare dinâmico: votos de pipeline decidem o reversed; empate vira "normal" em silêncio.
    /// esperado-atual: empate = Some(false). desejado-fase5: empate abstém ("não sei").
    #[test]
    fn characterization_dynamic_compare_and_tie() {
        let infos = [(1, info(1920, 1080, 129, 1))];
        let mut p = pass(1, 100, 10_000);
        p.greater = 60;
        p.less = 40;
        assert_eq!(frame(&[p], &infos, (1920, 1080))[0].reversed, Some(true));
        p.greater = 50;
        p.less = 50;
        assert_eq!(frame(&[p], &infos, (1920, 1080))[0].reversed, Some(false), "esperado-atual: empate silencioso");
        p.greater = 0;
        p.less = 0;
        p.clear_depth = Some(0.5);
        assert_eq!(frame(&[p], &infos, (1920, 1080))[0].reversed, None, "sem voto e clear no meio: não sei");
    }

    /// Clear parcial/só-stencil: registrados como eventos certos, mas o conjunto que a regra
    /// atual enxerga ainda os inclui. esperado-atual: uma parcial grande pode delimitar a cena.
    /// desejado-fase5: só limpeza que apaga a cena delimita segmento (D10).
    #[test]
    fn characterization_partial_clear_still_counts_today() {
        let infos: HashMap<u64, ImageInfo> = [(1, info(1920, 1080, 129, 1))].into_iter().collect();
        let mut stats = FrameStats::default();
        stats.merge(&[pass(1, 100, 10_000)], &infos);
        stats.merge_clears(
            &[ClearRecord { image: 1, kind: ClearKind::Attachments, depth: true, partial: true, counted: true, draws_before: 500, splittable: true, ..Default::default() }],
            &infos,
        );
        let c = &stats.candidates((1920, 1080), &HashMap::new())[0];
        assert_eq!((c.partial_clears, c.scene_clears), (1, 0), "o evento certo separa parcial de cena");
        assert_eq!(scene_clear(&[(0, true), (500, true)]), Some(2), "esperado-atual: a regra ainda a enxerga");
    }

    /// Resize: a assinatura muda com o tamanho; incumbente some e a troca é imediata.
    /// esperado-atual: sem casamento de assinatura, sticky não segura. desejado-fase5: idem,
    /// mas com a decisão registrada e a idade da foto declarada na transição.
    #[test]
    fn characterization_resize_changes_signature() {
        let before = frame(&[pass(1, 100, 9000)], &[(1, info(1920, 1080, 129, 1))], (1920, 1080));
        let after = frame(&[pass(7, 100, 9000)], &[(7, info(1280, 720, 129, 1))], (1280, 720));
        assert_ne!(before[0].signature, after[0].signature);
        let (held, _) = sticky_step((Some(before[0].signature), None, 0), Some(after[0].signature), false, 120);
        assert_eq!(held, Some(after[0].signature), "incumbente sumida: troca na hora");
    }

    /// Menu → cena: o menu recomeça a imagem e a regra de passe copia o menu.
    /// esperado-atual: `scene_pass` aponta o passe do menu. desejado-fase5: segmento pontuado
    /// escolhe o segmento da cena, não o primeiro antes do recomeço.
    #[test]
    fn characterization_menu_then_scene() {
        let mut menu = pass(1, 10, 1000);
        menu.load = LoadOp::Clear;
        let mut scene = pass(1, 300, 100_000);
        scene.load = LoadOp::Clear;
        assert_eq!(scene_pass(&[menu, scene]), Some(1), "esperado-atual: copia depois do menu");
        // Cena com menos de 32 desenhos: nenhuma limpeza delimita (esperado-atual).
        assert_eq!(scene_clear(&[(0, true), (20, true)]), None);
    }

    /// Custo de CPU da coleta/agregação (não roda na suíte; `cargo test -- --ignored coleta`).
    /// Quadro sintético pesado: 60 passes, 6 limpezas, 6 transferências, 3000 desenhos.
    #[test]
    #[ignore = "benchmark manual da coleta"]
    fn coleta_cpu_cost_benchmark() {
        let infos: HashMap<u64, ImageInfo> = (1..=6).map(|i| (i, info(1920, 1080, 129, 1))).collect();
        let passes: Vec<PassRecord> = (0..60).map(|i| pass(1 + i % 6, 50, 5000)).collect();
        let clears: Vec<ClearRecord> = (0..6).map(|i| ClearRecord { image: 1 + i, kind: ClearKind::Attachments, depth: true, counted: true, draws_before: 100, splittable: true, seq: i as u32, ..Default::default() }).collect();
        let transfers: Vec<TransferRecord> = (0..6).map(|_| TransferRecord { kind: "blit", dst: 2, dst_to_screen: true, ..Default::default() }).collect();
        let frames = 20_000;
        let start = std::time::Instant::now();
        let mut total = 0usize;
        for _ in 0..frames {
            let mut stats = FrameStats::default();
            stats.merge_submitted(&passes, &clears, &transfers, &infos);
            total += stats.candidates((1920, 1080), &HashMap::new()).len();
        }
        let elapsed = start.elapsed();
        eprintln!("coleta: {frames} quadros em {elapsed:?} = {:?}/quadro, {:?}/desenho (candidatas {total})", elapsed / frames, elapsed / (frames * 3000));
    }
}
