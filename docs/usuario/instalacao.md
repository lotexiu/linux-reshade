# Instalar e usar sem comandos

## AppImage
`scripts/appimage.sh` monta `dist/linux-reshade-<versão>-x86_64.AppImage` (painel, `lrctl`, a camada do Vulkan, o compilador de efeitos
e os efeitos que vêm com o programa). Ele baixa o `linuxdeploy` (com o plugin do GTK) e o `appimagetool` para `dist/tools` na primeira
vez. `scripts/appimage.sh --appdir-only` monta só a pasta `dist/AppDir`, sem baixar nada, para testar o `AppRun`.

A distribuição que roda o AppImage precisa ter a glibc pelo menos tão nova quanto a da máquina que o montou.

Ao abrir o AppImage (duplo clique):
1. cria a pasta de dados (`~/.local/share/linux-reshade`, com Shaders, Textures, Presets e `config.ini`) e copia os efeitos que vêm junto,
   se ela ainda não existe;
2. instala a camada do Vulkan para o seu usuário (a biblioteca vai para `~/.local/share/linux-reshade/lib`, uma pasta fixa, e um manifesto
   em `~/.local/share/vulkan/implicit_layer.d` a anuncia: o AppImage monta noutra pasta a cada execução);
3. inicia o daemon se não há um rodando (um só: ele segura a trava `daemon.lock`).

Ao abrir, o painel confere o daemon: um daemon de **outra build** (por exemplo o que sobrou de um AppImage anterior) é trocado pelo desta
build. O daemon publica na trava (`daemon.lock`) o carimbo do próprio executável, e `lrctl daemon-ensure` (que o `scripts/dev.sh panel` usa)
faz a mesma conferência; `lrctl daemon-stop` o encerra. A camada do Vulkan também é copiada de novo quando difere da que acompanha o programa.

A aba **Sistema** das Configurações mostra o estado de cada item e liga o início do daemon com a sessão. A linha de comando continua
disponível: `./linux-reshade.AppImage setup`, `... --lrctl flatpak list`, `... --daemon`.

Para um jogo que **não** é Flatpak, ligue a camada com `LINUX_RESHADE=1` nas opções de lançamento (Steam: `LINUX_RESHADE=1 %command%`).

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
- **glibc do host é o piso do AppImage** (ver README): montar numa distro nova e rodar numa velha
  não abre. A layer tem teto conferido no build (`GLIBC_2.34`; aviso acima de `2.31`).
- **Atalho global** precisa do portal XDG GlobalShortcuts; sem ele, o daemon espaça as tentativas
  (5 s até 300 s) e o resto funciona pelo painel/`lrctl toggle`.
- Flatpak e pressure-vessel (Steam) foram validados na máquina do autor; fora dela, trate como
  não verificado e reporte com o log (`scripts/dev.sh logs`).

## Desinstalar

Não há um desinstalador único ainda; a saída limpa é, nesta ordem:

1. Pare o daemon: `./linux-reshade.AppImage --lrctl daemon-stop` (ou `lrctl daemon-stop`).
2. Tire a layer do usuário: `./linux-reshade.AppImage --lrctl setup --remove`
   (remove o manifesto em `~/.local/share/vulkan/implicit_layer.d` e a cópia da biblioteca).
   De um clone: `scripts/dev.sh uninstall` remove só o manifesto de desenvolvimento.
3. Desfaça o Flatpak, se ligou: `lrctl flatpak global off` e, por app,
   `lrctl flatpak disable <app-id>` (ou **Remover alterações…** no painel).
4. Desligue o início com a sessão na aba **Sistema** (remove
   `~/.config/autostart/linux-reshade-daemon.desktop`) e apague, se quiser, o atalho
   `~/.local/share/applications/dev.lotexiu.LinuxReshade.desktop`.
5. Apague o AppImage. A pasta de dados (`~/.local/share/linux-reshade`, com seus presets e
   shaders) e o cache (`~/.cache/linux-reshade`) ficam de propósito: apague-os à mão se não
   quiser guardar nada. Tire também `LINUX_RESHADE=1` das opções de lançamento dos jogos.

## Conferir um download (quando houver release)

Ainda não há release publicada. Quando houver, cada artefato vem com um arquivo
`<artefato>.sha256` ao lado; confira antes de executar:

```sh
sha256sum -c linux-reshade-<versão>-x86_64.AppImage.sha256
```

Quem monta localmente gera o mesmo arquivo com `scripts/release-checksum.sh <artefato>`.
