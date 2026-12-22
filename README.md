# linux-reshade (nome provisório)

Pós-processamento de jogos **nativo no Linux**, com uso quase idêntico ao ReShade do Windows:
efeitos `.fx` da comunidade, presets `.ini` no formato do ReShade, vários efeitos em cadeia,
ajuste ao vivo num painel fora do jogo — e acesso ao **depth buffer**, o ponto que as
alternativas atuais no Linux não cobrem bem.

> **Estado honesto (2026-12-22):** o programa funciona de ponta a ponta e é usado pelo autor
> em jogos reais, mas ainda **não há release publicada** para baixar: nome definitivo, licença
> do código próprio e versão de lançamento são decisões pendentes (o `Cargo.toml` está em
> `0.0.1` e não há arquivo `LICENSE`). Hoje o caminho é compilar do fonte ou montar o
> AppImage localmente, como abaixo. Não é um projeto oficial nem afiliado ao ReShade
> (ver `packaging/ICON-NOTICE.md`).

## O que já funciona

- **Layer Vulkan implícita** (Rust) que aplica a cadeia de efeitos no `vkQueuePresentKHR`,
  sem frame de atraso. Só carrega com `LINUX_RESHADE=1` no ambiente do jogo
  (`LINUX_RESHADE_DISABLE=1` desliga mesmo com ela instalada).
- **Presets por jogo no formato do ReShade** (`.ini`: `Techniques`, `TechniqueSorting`,
  `PreprocessorDefinitions`, `Key<técnica>`, valores por efeito), vários presets por jogo,
  cadeia de técnicas em ordem, macros em três níveis (global < preset < efeito) que
  **recompilam** ao mudar, atalho por técnica e atalhos de próximo/anterior preset.
- **Painel gráfico GTK4** (`lrpanel`) por jogo: técnicas, parâmetros ao vivo, escolha de
  preset, pastas, atalhos, capturas, desempenho, idioma (inglês e pt-BR, troca ao vivo).
  A linha de comando (`lrctl`) faz o mesmo sem janela.
- **Depth buffer**: escolha automática da candidata/passe/limpeza com escolha manual por
  jogo no painel e no `lrctl depth pick`, macro `RESHADE_DEPTH_INPUT_IS_REVERSED` deduzida
  do jogo (a do usuário no preset vence), MSAA com resolve. É **opt-in por jogo**: o jogo
  precisa abrir armado (`LINUX_RESHADE_DEPTH=1`, ou o marcador que o controle cria quando o
  preset usa profundidade). Efeitos que amostram depth rodam; não são recusados.
- **Compilador FX → bundle** (`tools/fx2spv`, C++ separado, nunca dentro do jogo) com
  compute, mipmaps e texturas PNG/JPEG. Efeitos básicos próprios vêm junto
  (`effects/`: nitidez, vibração, vinheta, LUT, contador de FPS como efeito).
- **Capturas** PNG com e sem efeitos, **custo de GPU por efeito** na aba Desempenho,
  atalho global pelo portal XDG GlobalShortcuts (de fábrica **Ctrl+Shift+F10**,
  configurável), suporte guiado a jogos **Flatpak** e **AppImage** que instala a layer
  do usuário e sobe o daemon ao abrir.

O que **não** existe ainda: OpenGL nativo (sem layer; Proton/D3D já cai em Vulkan),
add-ons/plugins, modo de desempenho estilo ReShade, transição suave entre presets,
fontes de mouse/teclado nos efeitos (a layer não recebe entrada; ficam no valor padrão e
são listadas como ignoradas), layer de 32 bits. Detalhe opção a opção em
[`docs/usuario/reshade-opcoes.md`](docs/usuario/reshade-opcoes.md).

## Usar: AppImage (montado localmente, por enquanto)

Sem release publicada, o AppImage se monta na sua máquina:

```sh
scripts/dev.sh setup     # dependências de sistema + Rust (pede sudo se faltar pacote)
scripts/appimage.sh      # monta dist/linux-reshade-<versão>-x86_64.AppImage
./dist/linux-reshade-*.AppImage
```

Ao abrir, o AppImage cria a pasta de dados (`~/.local/share/linux-reshade`, com Shaders,
Textures, Presets e `config.ini`), instala a layer do usuário
(manifesto em `~/.local/share/vulkan/implicit_layer.d`) e inicia o daemon se não houver um.
Num jogo da Steam, nas opções de lançamento: `LINUX_RESHADE=1 %command%` (o painel tem um
botão que copia isso). Para jogo Flatpak, use o fluxo guiado do painel
(**Jogo ▸ Adicionar jogo Flatpak…**). Detalhes, desinstalação e limites em
[`docs/usuario/instalacao.md`](docs/usuario/instalacao.md).

**Aviso de glibc:** o AppImage só abre em distro com glibc **pelo menos tão nova** quanto a
da máquina que o montou. O script confere os tetos (`scripts/check-glibc.sh`): a layer falha
acima de `GLIBC_2.34` (runtime `soldier` da Steam) e avisa acima de `2.31`
(`sniper`/Steam Deck); os binários só têm teto se você declarar `LINUX_RESHADE_GLIBC_MAX` —
sem ele, os máximos são impressos para a decisão do piso ser consciente.

## Usar: compilar do fonte

Requisitos: Linux x86_64 com Vulkan e glibc, `git`, compilador C/C++ e GTK4 ≥ 4.10
(só para o painel). Rust ≥ 1.89 (painel ≥ 1.92, pela pilha do GTK4); a versão de
desenvolvimento está em `.tool-versions`.

```sh
git clone https://github.com/lotexiu/linux-reshade.git && cd linux-reshade
scripts/dev.sh setup        # Rust (asdf ou rustup) + pacotes de sistema
scripts/dev.sh doctor       # confere o ambiente e diz o que falta
scripts/dev.sh fx-tool      # baixa as dependências fixadas do fx2spv e o compila
scripts/dev.sh install      # compila a layer e instala o manifesto do usuário
cargo build --release       # lrctl e lrpanel em target/release/
```

Primeiro uso:

```sh
LINUX_RESHADE=1 vkcube --wsi wayland     # a layer só carrega com LINUX_RESHADE=1
lrctl daemon &                           # atalho global + compila os efeitos por janela
lrctl use Sepia && lrctl on              # escolhe um efeito e liga
lrpanel                                  # a interface gráfica
```

Uso do dia a dia: `lrctl on|off|toggle|status`, `lrctl layers` (jogos com a layer ativa),
`lrctl effects`, `lrctl preset show --game <id>`, `lrctl config`. A lista completa está em
`lrctl --help`. Variáveis úteis: `LINUX_RESHADE_DATA` (pasta de dados),
`LINUX_RESHADE_EFFECTS`, `LINUX_RESHADE_CACHE`, `LINUX_RESHADE_LOG`.

## Limites (leia antes de abrir um chamado)

- **Só x86_64, só glibc.** Não há layer de 32 bits nem build ARM64/musl: um jogo de 32 bits
  (Proton/Wine 32, nativo antigo), ARM64 ou musl (Alpine) **roda sem efeito e sem erro** —
  o loader simplesmente não carrega uma layer de outra arquitetura/libc. O
  `scripts/dev.sh doctor` diz isso e confere a arquitetura da layer instalada.
- **glibc é o piso de distribuição** (acima). Montar numa distro nova e rodar numa velha
  falha com `version 'GLIBC_2.xx' not found`, sem abrir.
- **Painel pede GTK ≥ 4.10** ao compilar; no AppImage o GTK vai junto, mas a glibc do
  host continua sendo o piso.
- **Atalho global depende do portal** XDG GlobalShortcuts (GNOME/KDE recentes). Sem ele
  (wlroots/Sway, COSMIC, X11), o daemon espaça as tentativas (5 s até 300 s) e o resto
  funciona: ligue pelo painel, `lrctl toggle` ou um bind do compositor.
- **Proton Experimental:** há relato de falha de GPU (Xid 69) segundos depois de trocar
  definições/macros ao vivo (o que recria a cadeia) nesse Proton; no GE-Proton não
  acontecia. A causa é desconhecida e a direção não está provada — pode ter sido uma
  mudança do próprio linux-reshade ou uma atualização do Experimental (que se atualiza
  sozinho ao abrir o jogo), e pode nem ocorrer mais; o reteste com registro de build e
  commit está pendente. Como mitigação (hipótese, não correção), o painel detecta o
  Proton do jogo aberto e, detectado como Experimental, o **modo seguro** adia trocas que
  recriariam a cadeia para a próxima abertura (ajuste só de uniform continua ao vivo);
  dá para ligar/desligar na mão por jogo, no painel ou com `lrctl proton`. Para ajustar
  ao vivo, a recomendação documentada continua sendo GE-Proton. (Relato de novembro de
  2026; ver `docs/arquitetura/depth.md` e `docs/usuario/presets.md`.)
- **Anti-cheat:** nenhuma garantia. A layer roda dentro do processo do jogo, não lê input
  e o depth é opt-in, mas isso não é uma whitelist. Leia
  [`docs/usuario/anti-cheat.md`](docs/usuario/anti-cheat.md) e, na dúvida, só offline.
- Ambientes **não verificados** além da máquina do autor (Fedora KDE e, antes, Ubuntu com
  GNOME/Wayland e NVIDIA): outras distros/GPUs, Flatpak e pressure-vessel fora dela,
  Steam Deck. A CI (`.github/workflows/ci.yml`) cobre build e testes em containers de
  várias distros com lavapipe, mas CI não prova portal, GPU real nem jogo real.

## Mapa do repositório

| Caminho | O quê |
|---|---|
| `crates/vk-layer` | base de qualquer layer Vulkan: dispatch, cadeia de create-info, negociação com o loader |
| `crates/layer` | a layer (`liblinux_reshade_layer.so`): present, swapchain, efeitos, depth, canais com o controle |
| `crates/postfx` | executa um efeito (passes, compute, texturas, uniforms) em Vulkan; testado em GPU de software |
| `crates/fx-bundle` | formato do bundle (`docs/arquitetura/bundle-format.md`): leitor, uniforms, ids |
| `crates/ipc` | memória compartilhada entre controle e layer (`docs/arquitetura/ipc.md`) |
| `crates/ini`, `crates/paths`, `crates/config` | `.ini` que preserva comentários; pastas XDG; pasta de dados e `config.ini` |
| `crates/control-core` | a lógica do controle, sem interface: compilador, vigia, presets, Flatpak, instalação |
| `crates/control` | `lrctl` (linha de comando e daemon) |
| `crates/shortcuts`, `crates/shortcuts-portal` | atalho global (trait + backend do portal XDG GlobalShortcuts) |
| `crates/panel`, `crates/gui` | modelo da interface e o `lrpanel` (GTK4) |
| `crates/i18n`, `crates/image-file` | traduções (en/pt-BR) e decodificação PNG/JPEG das texturas |
| `tools/fx2spv` | compilador FX → bundle (C++, separado; baixa o `reshadefx` BSD-3 para `third_party/`) |
| `effects/` | efeitos próprios que vêm com o programa |
| `scripts/` | `dev.sh` (setup/doctor/build/smokes), `appimage.sh`, `check-glibc.sh`, `ci/` |
| `dev/gnome-placement` | extensão do GNOME para posicionar janelas de teste (**desativada**: já derrubou o GNOME) |

## Testes

```sh
cargo test --workspace                 # unitários e integração (GPU de software: lavapipe)
scripts/dev.sh smoke                   # vkcube real + layer: liga/desliga, parâmetros, troca
scripts/dev.sh validate                # o mesmo com a validation layer (sem mensagens)
scripts/dev.sh smoke-dynamic           # dynamic rendering + depth, com validation
scripts/dev.sh ui-smoke                # a interface gráfica de ponta a ponta
scripts/dev.sh fx-test                 # compila efeitos da comunidade e valida o SPIR-V
```

Sem lavapipe, parte dos testes de GPU **passa vazia** (eles avisam `teste ignorado`):
um verde sem lavapipe não prova a GPU. A CI exige lavapipe e falha se algum teste
for ignorado por falta dele. Os `smoke-*` abrem janelas: evite mexer nelas até terminarem.

## Documentação

| Arquivo | Conteúdo |
|---|---|
| [`docs/README.md`](docs/README.md) | índice da documentação (usuário, arquitetura, projeto) |
| [`docs/usuario/instalacao.md`](docs/usuario/instalacao.md) | AppImage, Flatpak, desinstalar, limites |
| [`docs/usuario/anti-cheat.md`](docs/usuario/anti-cheat.md) | o que a layer faz e não faz; política de uso |
| [`docs/usuario/presets.md`](docs/usuario/presets.md) | presets, shaders, jogos e cadeia de efeitos |
| [`docs/usuario/reshade-opcoes.md`](docs/usuario/reshade-opcoes.md) | opções do ReShade original × aqui |
| [`docs/projeto/CONTINUAR.md`](docs/projeto/CONTINUAR.md) | ponto de retomada de quem desenvolve |
| [`ROADMAP.md`](ROADMAP.md) | fila de próximos passos |

## Por que existe, e decisões tomadas

O ReShade depende de hook binário e de DLLs do Windows e não roda nativamente no Linux.
No Linux o caminho oficial é outro: **layers Vulkan**. Como DXVK (D3D9/10/11) e
VKD3D-Proton (D3D12) traduzem D3D para Vulkan, uma layer Vulkan vê jogos Vulkan nativos
**e** jogos Windows no Proton, sem injeção de DLL.

| Decisão | Motivo |
|---|---|
| Linux nativo primeiro | O Windows exigiria hooks por API (D3D11/12), muito mais trabalho. |
| **Layer Vulkan implícita**, sem hook binário | Mecanismo oficial do loader (manifesto JSON + `vkNegotiateLoaderLayerInterfaceVersion`). |
| Linguagem principal: **Rust** | A layer roda dentro do jogo: crash e data race derrubam o jogo. |
| **C++ só no front-end de FX**, ferramenta separada | Compatibilidade com os `.fx` depende do compilador do ReShade (BSD-3). Nunca linkado na layer. |
| Layer lê **bundle pronto** (SPIR-V + manifesto), não compila FX | Menos código no processo do jogo; recompilação feita de fora. |
| **Efeitos rodam na layer; controle e UI fora** | Passes no mesmo command buffer, antes do present: zero frame de atraso. |
| Controle por processo separado, memória compartilhada em `/dev/shm` | Leitura por frame sem lock nem syscall; `/dev/shm` porque o pressure-vessel da Steam o expõe. |
| **A layer não toca em input** | Reduz a superfície no processo do jogo (anti-cheat). Atalhos ficam no controle. |
| **Wayland é o alvo** | Atalho global pelo portal XDG GlobalShortcuts. |
| Interface em **GTK4**, lógica independente de toolkit | Melhor comportamento no GNOME/Wayland (medido em `docs/arquitetura/dependencias.md`). |
| **Nada na pasta do jogo** | Reinstalar o jogo ou formatar a máquina não perde shaders nem presets. |
| **Preset no formato do ReShade** | Presets da comunidade funcionam sem conversão. |
| **Depth é opt-in por jogo**, desligado por padrão | É a feature mais sensível para anti-cheat. |
| OpenGL nativo **fica para depois** | Não há mecanismo de layer; exigiria `LD_PRELOAD` ou Zink. |
| Anti-cheat: **só jogos offline** nos testes | Rocket League apenas em modo offline. Nada de testar em partida online. |

```
 fx2spv (C++, separado)           layer Vulkan (Rust, dentro do jogo)         controle (Rust, outro processo)
 .fx ──▶ bundle (SPIR-V +  ─────▶ lê o bundle, roda os passes no present ◀──▶ lrctl / lrpanel / daemon
         manifest.json)            lê escolha e parâmetros da memória          escolhe, ajusta, compila por
                                   compartilhada (global e por jogo)            resolução, atalho global
```

## Perguntas em aberto

- Nome definitivo do projeto, licença do código próprio e versão da primeira release
  (o `reshadefx` que o `fx2spv` usa é BSD-3; os efeitos de terceiros têm licenças próprias).
- Causa do Xid relatado no Proton Experimental ao trocar definições ao vivo (acima): reteste e bisseção pendentes; o modo seguro é mitigação por hipótese, não correção provada.
- Driver além do NVIDIA do autor (Mesa/AMD/Intel) em jogo real: não verificado.
