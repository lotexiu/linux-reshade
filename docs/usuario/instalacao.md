# Instalar, atualizar e desinstalar

Os arquivos estão na página de [Releases](https://github.com/lotexiu/linux-reshade/releases). Todos têm o mesmo programa; escolha um só.

| Arquivo | Instalar | Tirar |
|---|---|---|
| AppImage | `chmod +x linux-reshade-*.AppImage` e abrir com dois cliques | apagar o arquivo |
| `.deb` (Ubuntu 24.04+, Debian 13+, Mint 22+) | `sudo apt install ./linux-reshade_*.deb` | `sudo apt remove linux-reshade` |
| `.rpm` (Fedora) | `sudo dnf install ./linux-reshade-*.rpm` | `sudo dnf remove linux-reshade` |
| `.tar.gz` | extrair em qualquer pasta e abrir `bin/lrpanel` | apagar a pasta |

Antes de tirar, veja [Desinstalar](#desinstalar): a camada do Vulkan fica na sua pasta pessoal, e não no pacote.

Para conferir o que você baixou, ponha o `SHA256SUMS` na mesma pasta e rode `sha256sum -c SHA256SUMS --ignore-missing`.

## O que acontece na primeira vez

Ao abrir o painel:
1. ele cria a pasta de dados (`~/.local/share/linux-reshade`, com Shaders, Textures, Presets e `config.ini`) e copia os efeitos que vêm junto,
   se ela ainda não existe. Depois baixa os [do ReShade](#mais-efeitos);
2. instala a camada do Vulkan para o seu usuário (a biblioteca vai para `~/.local/share/linux-reshade/lib` e um manifesto em
   `~/.local/share/vulkan/implicit_layer.d` a anuncia). Nada disso pede senha;
3. inicia o daemon se não há um rodando: é ele que compila os efeitos e cuida dos atalhos.

Quem só usa a linha de comando faz o passo 2 com `lrctl setup`.

Para um jogo que **não** é Flatpak, ligue a camada com `LINUX_RESHADE=1` nas opções de lançamento (Steam: `LINUX_RESHADE=1 %command%`).

**Atualizar** é trocar o arquivo (ou instalar o pacote novo) e abrir o painel: ele troca sozinho o daemon e a camada pelos da versão nova.
Feche os jogos antes. A aba **Sistema** das Configurações mostra o estado de cada item e liga o início do daemon com a sessão.

No AppImage, a linha de comando é `./linux-reshade-*.AppImage --lrctl <comando>`.

## Mais efeitos

Os pacotes levam os efeitos do projeto (nitidez, cor, vinheta, LUT, contador de FPS, iluminação). Os do
[repositório oficial do ReShade](https://github.com/crosire/reshade-shaders) têm licenças próprias, e várias não deixam que outro programa os
distribua. Por isso o painel os **baixa de lá na primeira vez que abre** (uns 20 MB), para `Shaders/reshade-shaders` na pasta de dados. O
rodapé mostra quando está baixando.

- **Sem internet**, o painel abre com os efeitos do projeto e tenta de novo na próxima vez. À mão: `lrctl effects download`.
- **Quem já tem uma coleção** (uma pasta de efeitos com o `ReShadeUI.fxh`) não recebe nada. Aponte para ela em **Configurações ▸ Pastas**.
- **Para não os ter**, apague o que está dentro de `Shaders/reshade-shaders` e deixe a pasta: eles não voltam.

Qualquer outro pacote de `.fx` funciona igual: `.fx` e `.fxh` em `Shaders`, imagens em `Textures`, em subpastas se quiser.

## Jogos Flatpak
Um app Flatpak roda numa caixa que não vê a camada do sistema. O painel faz o que o Flatseal faria, e mais:
- **Jogo ▸ "＋ Adicionar jogo Flatpak…"** (último item da lista de jogos): lista os apps instalados. **Ativar** instala a extensão da camada
  para o runtime do app (`org.freedesktop.Platform.VulkanLayer.linux_reshade`, uma por versão) e dá ao app a memória compartilhada, a
  leitura da pasta dos efeitos compilados e as variáveis `LINUX_RESHADE*`. Vale na próxima vez que o app abrir.
- **Remover alterações…** (no app ligado) avisa o que será desfeito e desfaz só as permissões e variáveis deste app.
- Quando o jogo escolhido na lista é um app Flatpak ligado, aparece o botão **Flatpak…** ao lado dele.
- **Configurações ▸ Flatpak ▸ Aplicar a todos os apps Flatpak**: liga na configuração global (como a "todos os aplicativos" do Flatseal).
  Para tirar um app só, use "Desligar neste app" ou, no Flatseal, a variável `LINUX_RESHADE=0` nele.

Pela linha de comando: `lrctl flatpak list`, `lrctl flatpak enable|disable <app-id>`, `lrctl flatpak global on|off`.

## Limites desta instalação

- **Só x86_64 com glibc.** Jogo de 32 bits, ARM64 ou musl (Alpine) roda **sem efeito e sem erro**:
  não há layer dessa arquitetura/libc para o loader carregar. `scripts/dev.sh doctor` confere a
  arquitetura da layer instalada e avisa.
- **glibc 2.39 ou mais nova** (Ubuntu 24.04, Debian 13, Fedora 40, Arch...). Numa distro mais velha o programa não abre e o
  terminal mostra `version 'GLIBC_2.39' not found`.
- **Atalho global** precisa do portal XDG GlobalShortcuts; sem ele, o daemon espaça as tentativas
  (5 s até 300 s) e o resto funciona pelo painel/`lrctl toggle`.
- Flatpak e pressure-vessel (Steam) foram validados na máquina do autor; fora dela, trate como
  não verificado e reporte com o log (`scripts/dev.sh logs`).

## Desinstalar

A saída limpa é, nesta ordem (no AppImage, troque `lrctl` por `./linux-reshade-*.AppImage --lrctl`):

1. Pare o daemon: `lrctl daemon-stop`.
2. Tire a layer do usuário: `lrctl setup --remove`
   (remove o manifesto em `~/.local/share/vulkan/implicit_layer.d` e a cópia da biblioteca).
   De um clone: `scripts/dev.sh uninstall` remove só o manifesto de desenvolvimento.
3. Desfaça o Flatpak, se ligou: `lrctl flatpak global off` e, por app,
   `lrctl flatpak disable <app-id>` (ou **Remover alterações…** no painel).
4. Desligue o início com a sessão na aba **Sistema** (remove
   `~/.config/autostart/linux-reshade-daemon.desktop`) e apague, se quiser, o atalho
   `~/.local/share/applications/dev.lotexiu.LinuxReshade.desktop`.
5. Tire o pacote (ou apague o AppImage). A pasta de dados (`~/.local/share/linux-reshade`, com seus presets e
   shaders) e o cache (`~/.cache/linux-reshade`) ficam de propósito: apague-os à mão se não
   quiser guardar nada. Tire também `LINUX_RESHADE=1` das opções de lançamento dos jogos.
