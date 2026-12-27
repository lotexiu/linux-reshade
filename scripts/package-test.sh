#!/usr/bin/env bash
# Instala os pacotes de dist/release em distros limpas (contêineres) e faz o caminho de quem baixou: abrir o painel, receber os efeitos,
# abrir um programa Vulkan com a layer e aplicar um efeito nele. Sem placa de vídeo (lavapipe) e sem tela (Xvfb): não prova GPU nem jogo real.
#
# Uso: scripts/package-test.sh [distro...]   (padrão: todas; ver a lista em `case` abaixo). Deixa os registros em dist/package-test/.
# LINUX_RESHADE_RELEASE=<pasta>: testa os pacotes daí, em vez dos de dist/release.
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
if [ "${1:-}" = "--dentro" ]; then
  kind="$2"; export DEBIAN_FRONTEND=noninteractive HOME=/root XDG_RUNTIME_DIR=/tmp/run LANG=C.UTF-8 LR_LANG=pt_BR; mkdir -p -m 700 /tmp/run
  fail=0; ok() { if eval "$2"; then echo "  ok     $1"; else echo "  FALHOU $1"; fail=1; fi; }
  . /etc/os-release; echo "== $PRETTY_NAME, $kind, glibc $(ldd --version 2>&1 | head -1 | grep -oE '[0-9.]+$')"
  # O que uma máquina com ambiente gráfico já tem, e o contêiner não: Vulkan, uma tela e um D-Bus.
  cd /pacotes
  case "$kind" in
    deb) apt-get update -qq; apt-get install -y -qq ./linux-reshade_*_amd64.deb >/tmp/inst.log 2>&1 || { tail -5 /tmp/inst.log; exit 1; }
         apt-get install -y -qq mesa-vulkan-drivers vulkan-tools xvfb xauth dbus curl ca-certificates >>/tmp/inst.log 2>&1 ;;
    rpm) if command -v dnf >/dev/null; then dnf install -y -q ./linux-reshade-*.rpm mesa-vulkan-drivers vulkan-tools xorg-x11-server-Xvfb xorg-x11-xauth dbus-daemon procps-ng >/tmp/inst.log 2>&1
         else zypper -q -n --no-gpg-checks install --allow-unsigned-rpm ./linux-reshade-*.rpm Mesa-vulkan-device-select libvulkan_lvp vulkan-tools xvfb-run xauth dbus-1-daemon curl tar gzip procps >/tmp/inst.log 2>&1; fi || { tail -8 /tmp/inst.log; exit 1; } ;;
    appimage|tar) pacman -Syu --noconfirm --needed vulkan-swrast vulkan-tools xorg-server-xvfb xorg-xauth dbus fontconfig ttf-dejavu >/tmp/inst.log 2>&1 || { tail -5 /tmp/inst.log; exit 1; }
         pacman -S --noconfirm --needed flatpak >>/tmp/inst.log 2>&1
         [ "$kind" = appimage ] || { pacman -S --noconfirm --needed gtk4 >>/tmp/inst.log 2>&1; mkdir -p /opt/lr; tar -xzf linux-reshade-*-x86_64.tar.gz -C /opt/lr --strip-components=1; } ;;
  esac
  export APPIMAGE_EXTRACT_AND_RUN=1
  case "$kind" in
    appimage) cp linux-reshade-*-x86_64.AppImage /root/lr.AppImage; chmod +x /root/lr.AppImage; panel() { /root/lr.AppImage "$@"; }; lrctl() { /root/lr.AppImage --lrctl "$@"; } ;;
    tar) panel() { /opt/lr/bin/lrpanel "$@"; }; lrctl() { /opt/lr/bin/lrctl "$@"; } ;;
    *) panel() { command lrpanel "$@"; }; lrctl() { command lrctl "$@"; } ;;
  esac
  export VK_DRIVER_FILES="$(ls /usr/share/vulkan/icd.d/lvp_icd*.json | head -1)"
  Xvfb :7 -screen 0 1280x900x24 >/tmp/xvfb.log 2>&1 & export DISPLAY=:7; sleep 1
  eval "$(dbus-daemon --session --fork --print-address 1 --print-pid 1 | sed -n '1s/^/export DBUS_SESSION_BUS_ADDRESS=/p')"
  data=/root/.local/share/linux-reshade
  # O painel como a pessoa o abre: sem argumentos. Ele prepara as pastas, instala a layer, inicia o daemon e baixa os efeitos.
  (panel >/tmp/painel.log 2>&1 &); for _ in $(seq 60); do [ -f $data/Shaders/reshade-shaders/ReShadeUI.fxh ] && break; sleep 1; done; sleep 2
  ok "o painel abriu e segue aberto" 'pgrep -x lrpanel >/dev/null'
  ok "instalou a layer" '[ -f $data/lib/liblinux_reshade_layer.so ] && ls /root/.local/share/vulkan/implicit_layer.d/*linux_reshade.json >/dev/null'
  ok "iniciou o daemon" 'pgrep -f "lrctl daemon" >/dev/null'
  ok "baixou os efeitos do ReShade" '[ "$(ls $data/Shaders/reshade-shaders/*.fx | wc -l)" -ge 20 ]'
  ok "lista os efeitos do projeto e os baixados" 'lrctl effects >/tmp/efeitos.txt; grep -q "^BasicSharpen " /tmp/efeitos.txt && grep -q "^LR_GI " /tmp/efeitos.txt && grep -q "^Deband " /tmp/efeitos.txt'
  ok "a ajuda e o doctor respondem" 'lrctl doctor >/tmp/doctor.txt 2>&1; [ "$(wc -l </tmp/doctor.txt)" -ge 5 ]'
  # O flatpak do sistema usa as bibliotecas do sistema: com as do AppImage no caminho ele nem abre, e o painel diz que não há Flatpak.
  ! command -v flatpak >/dev/null || ok "enxerga o Flatpak do sistema" 'lrctl flatpak list >/tmp/flatpak.txt 2>&1 && ! grep -qiE "não está instalado|not installed" /tmp/flatpak.txt'
  game() { LINUX_RESHADE=1 LINUX_RESHADE_LOG=/tmp/layer$1.log vkcube >/tmp/vkcube.log 2>&1 & game=$!; sleep 3; }
  applied() { for _ in $(seq 40); do lrctl layers | grep -qE "^vkcube .* pronto" && grep -q "bundle carregado: .*/$1-" /tmp/layer$2.log && return; sleep 0.5; done; return 1; }
  game 1
  ok "a layer entrou no programa" 'lrctl layers | grep -qi vkcube'
  lrctl on >/dev/null; lrctl use BasicSharpen >/dev/null
  ok "aplicou o BasicSharpen (compilado aqui)" 'applied BasicSharpen 1'
  # O Deband lê a profundidade: escolhido com o programa aberto, passa a valer quando ele é reaberto (o painel avisa isso).
  lrctl use Deband >/dev/null; sleep 2; kill $game; wait $game 2>/dev/null || true; sleep 4; game 2
  ok "aplicou o Deband, baixado e com profundidade, ao reabrir" 'applied Deband 2'
  ok "nenhum pânico" '! grep -hE "panicked|PÂNICO|SINAL [0-9]" /tmp/painel.log /tmp/layer[12].log'
  panel --wait 2500 --screenshot /saida/painel-$kind-$ID$VERSION_ID.png >/tmp/foto.log 2>&1 || true
  ok "o painel desenha a janela" '[ -s /saida/painel-$kind-$ID$VERSION_ID.png ]'
  lrctl daemon-stop >/dev/null; lrctl setup --remove >/dev/null
  ok "sai limpo" '[ ! -e $data/lib/liblinux_reshade_layer.so ] && ! ls /root/.local/share/vulkan/implicit_layer.d/*linux_reshade.json 2>/dev/null'
  [ $fail = 0 ] || { echo "--- painel"; tail -8 /tmp/painel.log; echo "--- layer"; tail -8 /tmp/layer2.log; echo "--- foto"; tail -5 /tmp/foto.log; echo "--- layers"; lrctl layers; }
  exit $fail
fi
ENGINE="${ENGINE:-$(command -v podman || command -v docker)}"; OUT="$ROOT/dist/package-test"; mkdir -p "$OUT"
[ $# -gt 0 ] || set -- debian13 ubuntu2404 ubuntu2604 fedora44 tumbleweed arch-appimage arch-tar
pids=()
for distro in "$@"; do
  case "$distro" in
    debian13) image=docker.io/library/debian:13 kind=deb ;;
    ubuntu2404) image=docker.io/library/ubuntu:24.04 kind=deb ;;
    ubuntu2604) image=docker.io/library/ubuntu:26.04 kind=deb ;;
    fedora44) image=docker.io/library/fedora:44 kind=rpm ;;
    tumbleweed) image=registry.opensuse.org/opensuse/tumbleweed:latest kind=rpm ;;
    arch-appimage) image=docker.io/library/archlinux:latest kind=appimage ;;
    arch-tar) image=docker.io/library/archlinux:latest kind=tar ;;
    *) echo "distro desconhecida: $distro" >&2; exit 2 ;;
  esac
  "$ENGINE" run --rm --init --security-opt label=disable -v "${LINUX_RESHADE_RELEASE:-$ROOT/dist/release}:/pacotes:ro" -v "$OUT:/saida" -v "$ROOT/scripts:/scripts:ro" "$image" \
    timeout 420 bash /scripts/package-test.sh --dentro "$kind" >"$OUT/$distro.log" 2>&1 & pids+=($!)
done
code=0; for pid in "${pids[@]}"; do wait "$pid" || code=1; done
for distro in "$@"; do cat "$OUT/$distro.log"; done
exit $code
