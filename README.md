# linux-reshade

Efeitos do ReShade em jogos no Linux: nitidez, cor, oclusão, iluminação, desfoque, o que você já usa em `.fx`, com um painel para ajustar
tudo **com o jogo aberto**. Funciona em jogos Vulkan nativos e em jogos do Windows pelo Proton.

*English: [README.en.md](README.en.md)*

![O painel com um jogo aberto](docs/imagens/painel.png)

> **Versão de testes.** Funciona e é usada no dia a dia pelo autor, mas em uma máquina só (Fedora com NVIDIA). Se algo falhar na sua,
> [conte para nós](#deu-problema): é para isso que ela está aqui. Não é um projeto oficial do ReShade nem afiliado a ele.

## Baixar

Os arquivos estão na página de [**Releases**](https://github.com/lotexiu/linux-reshade/releases).

| Arquivo | Para quem |
|---|---|
| `linux-reshade-…-x86_64.AppImage` | **qualquer distro.** Dê permissão de execução e abra com dois cliques |
| `linux-reshade_…_amd64.deb` | Ubuntu 24.04+, Debian 13+, Mint 22+: `sudo apt install ./linux-reshade_*.deb` |
| `linux-reshade-….x86_64.rpm` | Fedora: `sudo dnf install ./linux-reshade-*.rpm` |
| `linux-reshade-…-x86_64.tar.gz` | sem instalar nada: extraia e abra `bin/lrpanel` |
| `linux-reshade-…-flatpak-layer-….flatpak` | só para quem quer instalar à mão a parte dos **jogos** Flatpak. O painel já faz isso sozinho |

Precisa de Linux x86_64 com glibc 2.39 ou mais nova (as distros de 2024 em diante) e uma placa com Vulkan.
Confira o arquivo com `sha256sum -c SHA256SUMS --ignore-missing`.

## Usar

1. **Abra o painel.** Na primeira vez ele prepara tudo sozinho, sem pedir senha, e baixa os efeitos do
   [repositório oficial do ReShade](https://github.com/crosire/reshade-shaders).
2. **Na Steam**, nas opções de inicialização do jogo, ponha `LINUX_RESHADE=1 %command%` (o painel tem um botão que copia isso).
3. **Abra o jogo**, escolha-o no painel e clique em **Adicionar efeito**. Os ajustes valem na hora.

`Ctrl+Shift+F10` liga e desliga os efeitos (dá para trocar nas configurações). Em jogo Flatpak, como o Roblox pelo Sober, use
**Jogo ▸ Adicionar jogo Flatpak…** no lugar do passo 2.

Qualquer outro pacote de efeitos `.fx` funciona: [copie para a pasta](docs/usuario/instalacao.md#mais-efeitos) ou aponte para a que você já
tem. Presets `.ini` do ReShade funcionam sem conversão.

## O que já faz

- Vários efeitos em cadeia, presets por jogo, macros, atalhos por efeito e por preset.
- **Profundidade** (para oclusão, desfoque, iluminação): escolhida sozinha em cada jogo, com ajuste manual se precisar.
- Custo de cada efeito em milissegundos, contador de FPS, capturas com e sem efeitos.
- Interface em português e inglês, e tudo também pela linha de comando (`lrctl`).
- Nada na pasta do jogo, nenhuma DLL injetada: é uma layer Vulkan, o caminho oficial no Linux.

**Ainda não faz:** OpenGL nativo, jogos de 32 bits, add-ons, efeitos que leem mouse e teclado.
[Opção a opção, comparado ao ReShade](docs/usuario/reshade-opcoes.md).

## Testado em

| Jogo | Como roda | Situação |
|---|---|---|
| Haste | nativo | efeitos e profundidade certos |
| Slime Rancher 2 | Proton | efeitos e profundidade certos |
| ATLYSS | Proton | efeitos e profundidade certos, com e sem anti-aliasing |
| A Hat in Time | Proton | efeitos e profundidade certos |
| Rocket League | Proton | efeitos e profundidade certos (testes automáticos só em replay, sem internet) |
| Roblox (Sober) | Flatpak | efeitos e profundidade certos |

Tudo a 1080p, numa RTX 3060. AMD e Intel ainda não foram testadas num jogo de verdade.

As últimas semanas foram só de estabilidade. Cada caso abaixo foi repetido com e sem a correção:

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/imagens/estabilidade-escuro.svg">
  <img alt="Tentativas que derrubavam o jogo. Trocar um ajuste com o jogo aberto, no Haste: 10 de 20 antes, 0 de 20 depois. Recriar a janela, num teste próprio: 35 de 40 antes, 0 de 40 depois. Entrar no menu do ATLYSS: 10 de 10 antes, 0 de 5 depois." src="docs/imagens/estabilidade-claro.svg">
</picture>

## Cuidado com anti-cheat

Nenhum anti-cheat aprovou este programa, e **um jogo online pode banir quem carrega uma layer**. Na dúvida, use só offline.
[O que a layer faz e o que não faz](docs/usuario/anti-cheat.md).

## Deu problema?

Rode isto e anexe o arquivo numa [issue](https://github.com/lotexiu/linux-reshade/issues/new/choose), dizendo o jogo e o que aconteceu:

```sh
lrctl doctor export relatorio.txt --yes
./linux-reshade-*.AppImage --lrctl doctor export relatorio.txt --yes    # no AppImage
```

O relatório não leva o seu nome de usuário nem os seus arquivos. Sem o `--yes`, ele só mostra o que seria gravado.

## Mais

[Instalar, atualizar e desinstalar](docs/usuario/instalacao.md) · [Presets e efeitos](docs/usuario/presets.md) ·
[Toda a documentação](docs/README.md) · [Desenvolver](docs/projeto/desenvolvimento.md) · [Próximos passos](ROADMAP.md)
