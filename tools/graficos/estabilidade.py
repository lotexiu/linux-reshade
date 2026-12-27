#!/usr/bin/env python3
"""Desenha docs/imagens/estabilidade-{claro,escuro}.svg: tentativas que derrubavam o jogo, antes e depois das correções (docs/arquitetura/depth.md).
As contagens são de testes repetidos em 25 e 26/12/2026, numa RTX 3060 com o driver 620.85.02."""
import pathlib

CASES = [
    ("Trocar um ajuste com o jogo aberto (Haste)", (10, 20), (0, 20)),
    ("Recriar a janela do jogo (teste próprio, 20 vezes por execução)", (35, 40), (0, 40)),
    ("Passar da abertura para o menu (ATLYSS)", (10, 10), (0, 5)),
]
THEMES = {
    "claro": dict(ink="#1f2328", soft="#59636e", axis="#d1d9e0", before="#d9622b", after="#2a78d6"),
    "escuro": dict(ink="#f0f6fc", soft="#9198a1", axis="#3d444d", before="#e07a45", after="#4c94e8"),
}
WIDTH, LEFT, SCALE, ROW, TOP = 760, 78, 520, 78, 62

def svg(t):
    height = TOP + ROW * len(CASES) + 6
    out = [f'<svg xmlns="http://www.w3.org/2000/svg" width="{WIDTH}" height="{height}" viewBox="0 0 {WIDTH} {height}" font-family="system-ui, -apple-system, Segoe UI, Noto Sans, sans-serif" font-size="14">']
    text = lambda x, y, s, fill, extra="": out.append(f'<text x="{x}" y="{y}" fill="{fill}" {extra}>{s}</text>')
    text(0, 18, "Tentativas em que o jogo caía", t["ink"], 'font-size="16" font-weight="600"')
    text(0, 38, "Antes e depois das correções; barra cheia = todas as tentativas", t["soft"], 'font-size="13"')
    for i, (name, before, after) in enumerate(CASES):
        y = TOP + ROW * i
        text(0, y + 10, name, t["ink"])
        for j, (label, (bad, total), color) in enumerate((("antes", before, t["before"]), ("depois", after, t["after"]))):
            top = y + 20 + j * 20
            width = SCALE * bad / total
            text(LEFT - 12, top + 12, label, t["soft"], 'text-anchor="end" font-size="13"')
            if width:
                out.append(f'<path d="M{LEFT} {top}h{width - 4:.1f}a4 4 0 0 1 4 4v6a4 4 0 0 1 -4 4h-{width - 4:.1f}z" fill="{color}"/>')
            else:
                out.append(f'<rect x="{LEFT}" y="{top}" width="3" height="14" fill="{color}"/>')
            text(LEFT + max(width, 3) + 8, top + 12, f"{bad} de {total}", t["ink"], 'font-size="13" font-weight="600"')
        out.append(f'<path d="M{LEFT - .5} {y + 17}v40" stroke="{t["axis"]}" stroke-width="1"/>')
    return "\n".join(out + ["</svg>", ""])

folder = pathlib.Path(__file__).resolve().parents[2] / "docs/imagens"
for name, theme in THEMES.items():
    (folder / f"estabilidade-{name}.svg").write_text(svg(theme))
