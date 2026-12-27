# Desenvolver o linux-reshade

Como o código está organizado, como se testa e por que as coisas são assim. Para usar o programa, veja o [`README`](../../README.md).

## Compilar do fonte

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

### Gerar os pacotes

```sh
scripts/package.sh       # AppImage, .deb, .rpm, .tar.gz e extensão Flatpak em dist/release/ (precisa de podman ou docker)
scripts/package-test.sh  # instala os pacotes de dist/release em 7 distros limpas (contêineres) e aplica efeitos num programa Vulkan
scripts/appimage.sh      # só um AppImage, desta máquina e para esta máquina
```

**Lançar uma versão:** suba `version` no `Cargo.toml`, escreva `packaging/notas/v<versão>.md` e envie a tag `v<versão>`. A CI monta os
pacotes, instala-os em três distros limpas e publica a release com essas notas. Se algo falhar, nada é publicado.

O `package.sh` compila em contêineres, porque um programa só abre em distro com glibc pelo menos tão nova quanto a de quem o compilou: a
layer sai do Debian 11 (`GLIBC_2.31`, a do runtime da Steam) e o resto do Ubuntu 24.04 (`GLIBC_2.39`). Ele leva só os efeitos que podem ser
redistribuídos. O `appimage.sh` sem `--strict` inclui tudo o que estiver em `third_party/`: é para uso próprio, não para distribuir.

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
| `scripts/` | `dev.sh` (setup/doctor/build/smokes), `package.sh`, `package-test.sh`, `appimage.sh`, `check-glibc.sh`, `ci/` |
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

## Decisões tomadas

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
