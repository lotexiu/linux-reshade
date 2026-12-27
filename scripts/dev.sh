#!/usr/bin/env bash
# Utilitário de desenvolvimento. Idempotente; serve para trocar de máquina sem esforço.
# Uso: scripts/dev.sh <setup|doctor|build|install|uninstall|run|smoke|validate|smoke-steam|smoke-auto|smoke-layer|smoke-preset|smoke-depth|smoke-depth-effect|smoke-compute|smoke-dynamic|smoke-resize|flatpak-layer|daemon|panel|panel-smoke|ui-smoke|hotkey|game-options|fx-tool|fx-compile|fx-test|fx-survey|fx-golden|xid|xid-watch|placement|logs> [args]
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
LAYER_NAME="VK_LAYER_LOTEXIU_linux_reshade"
LAYER_LIB="liblinux_reshade_layer.so"
ENABLE_VAR="LINUX_RESHADE"
DATA_HOME="${XDG_DATA_HOME:-$HOME/.local/share}"
MANIFEST_DIR="$DATA_HOME/vulkan/implicit_layer.d"
MANIFEST="$MANIFEST_DIR/${LAYER_NAME}.json"
# O log fica no $HOME porque os containers da Steam compartilham o $HOME, mas não o /run/user.
LOG_FILE="${LINUX_RESHADE_LOG:-${XDG_STATE_HOME:-$HOME/.local/state}/linux-reshade/layer.log}"
mkdir -p "$(dirname "$LOG_FILE")"
STEAM_SOLDIER="${STEAM_ROOT:-$HOME/.local/share/Steam}/steamapps/common/SteamLinuxRuntime_soldier/run-in-soldier"

# Rust vem do asdf (versão fixada em .tool-versions); sem asdf, cai no rustup.
# shellcheck disable=SC1091
[ -f "$HOME/.asdf/asdf.sh" ] && . "$HOME/.asdf/asdf.sh"
export PATH="$HOME/.cargo/bin:$PATH"

say() { printf '\033[1;36m==>\033[0m %s\n' "$*"; }
warn() { printf '\033[1;33m!!\033[0m %s\n' "$*" >&2; }
have() { command -v "$1" >/dev/null 2>&1; }

# Pacotes de sistema por gerenciador. Rust não entra aqui (asdf/rustup, sem root).
# A lista é a mesma em todos: compilador C e C++ (o fx2spv compila com g++), make, pkg-config,
# vkcube/vulkaninfo, a validation layer, glslangValidator, spirv-val/spirv-opt, o GTK4 de
# desenvolvimento (painel), git (o fx-tool baixa as dependências) e curl (rustup/AppImage).
# No Fedora, gcc+make NÃO trazem o g++: sem gcc-c++ o setup passava e o fx-tool quebrava.
pkg_cmd() {
  if have apt-get; then
    echo "sudo apt-get install -y build-essential pkg-config vulkan-tools vulkan-validationlayers glslang-tools spirv-tools libgtk-4-dev git curl"
  elif have pacman; then
    echo "sudo pacman -S --needed base-devel pkgconf vulkan-tools vulkan-validation-layers glslang spirv-tools gtk4 git curl"
  elif have dnf; then
    echo "sudo dnf install -y gcc gcc-c++ make pkgconf-pkg-config vulkan-tools vulkan-validation-layers glslang spirv-tools gtk4-devel git curl"
  elif have zypper; then
    echo "sudo zypper install -y gcc gcc-c++ make pkg-config vulkan-tools vulkan-validationlayers glslang spirv-tools gtk4-devel git curl"
  elif have apk; then
    echo "sudo apk add build-base pkgconf vulkan-tools vulkan-validation-layers glslang spirv-tools gtk4.0-dev git curl"
  else
    echo ""
  fi
}

# As dependências de sistema já estão todas aqui? (o que o setup/doctor conferem)
system_deps_present() {
  have cc && have g++ && have git && have curl && have vkcube && pkg-config --exists gtk4 2>/dev/null
}

cmd_setup() {
  if have asdf; then
    say "Rust via asdf (.tool-versions)"
    asdf plugin list | grep -qx rust || asdf plugin add rust
    (cd "$ROOT" && asdf install rust)
  elif ! have rustc; then
    if ! have curl; then
      warn "Sem asdf, sem rustc e sem curl: instale o curl (e os pacotes de sistema abaixo) e rode de novo."
      local missing_curl_cmd; missing_curl_cmd="$(pkg_cmd)"
      [ -n "$missing_curl_cmd" ] && echo "    $missing_curl_cmd" >&2
      return 1
    fi
    say "asdf ausente; instalando Rust via rustup (usuário, sem root)"
    curl -sSf https://sh.rustup.rs | sh -s -- -y --profile minimal --no-modify-path
  fi
  local cmd; cmd="$(pkg_cmd)"
  if system_deps_present; then
    say "Dependências de sistema já presentes"
  elif [ -z "$cmd" ]; then
    # Sem gerenciador conhecido não há o que rodar: lista tudo o que falta e sai limpo (sem
    # fingir que o setup deu certo), para a pessoa instalar pelos meios da distro dela.
    warn "Gerenciador de pacotes não reconhecido (conhecidos: apt-get, pacman, dnf, zypper, apk)."
    warn "Instale manualmente: compilador C e C++ (gcc/g++), make, pkg-config, vulkan-tools (vkcube/vulkaninfo),"
    warn "  a validation layer do Vulkan, glslang (glslangValidator), spirv-tools (spirv-val/spirv-opt),"
    warn "  o GTK4 de desenvolvimento (>= 4.10, para o painel), git e curl. Depois rode de novo: scripts/dev.sh setup"
    cmd_doctor
    return 1
  else
    say "Faltam pacotes de sistema (precisa de root):"
    echo "    $cmd"
    if [ -t 0 ] && [ "${1:-}" != "--no-install" ]; then
      read -r -p "Rodar agora? [s/N] " ans
      [[ "$ans" =~ ^[sSyY]$ ]] && eval "$cmd"
    fi
  fi
  cmd_doctor
}

# version_ge <versão> <mínimo>: verdadeiro se versão >= mínimo (2.9 < 2.34, não é texto).
version_ge() { [ "$(printf '%s\n%s\n' "$1" "$2" | sort -V | tail -n 1)" = "$1" ]; }

# Diagnóstico do ambiente: o que um usuário de outra distro roda antes de abrir um chamado.
# Não é gate (sai sempre 0, o setup o chama no fim): conta os problemas e diz o que fazer.
cmd_doctor() {
  local problems=0
  say "Ambiente"
  printf '  sessão:      %s (%s)\n' "${XDG_SESSION_TYPE:-?}" "${XDG_CURRENT_DESKTOP:-?}"
  printf '  distro:      %s\n' "$(. /etc/os-release 2>/dev/null && echo "${PRETTY_NAME:-?}")"
  printf '  kernel:      %s\n' "$(uname -r)"
  local arch; arch="$(uname -m)"
  if [ "$arch" = "x86_64" ]; then
    printf '  arquitetura: %s\n' "$arch"
  else
    printf '  arquitetura: %s \033[1;33m(layer e AppImage hoje são x86_64; jogo %s roda sem efeito)\033[0m\n' "$arch" "$arch"
    problems=$((problems + 1))
  fi
  # Limite que não aparece como erro: não há layer de 32 bits/ARM64/musl, então jogo dessa
  # arquitetura/libc roda sem efeito e sem mensagem (o loader não carrega layer de outra
  # arquitetura). Dizer aqui é o aviso barato e seguro; detectar o jogo seria frágil.
  printf '  limites:     layer só x86_64/glibc; jogo 32 bits, ARM64 ou musl roda sem efeito e sem erro\n'
  printf '  gpu:         %s\n' "$(lspci 2>/dev/null | grep -iE 'vga|3d' | sed 's/.*: //' | paste -sd';' || true)"
  # A glibc da máquina é o teto do que ela monta: AppImage/layer compilados aqui só abrem em
  # distro com glibc >= os símbolos deles (scripts/check-glibc.sh confere os artefatos).
  local libc; libc="$(getconf GNU_LIBC_VERSION 2>/dev/null || true)"
  if [ -n "$libc" ]; then
    printf '  glibc:       %s\n' "$libc"
  else
    printf '  glibc:       \033[1;33mnão é glibc\033[0m (%s; binário/AppImage glibc não abre aqui, ex.: musl/Alpine)\n' "$(ldd --version 2>&1 | head -n 1 || echo '?')"
    problems=$((problems + 1))
  fi
  if pkg-config --exists gtk4 2>/dev/null; then
    local gtk_version; gtk_version="$(pkg-config --modversion gtk4)"
    if version_ge "$gtk_version" 4.10; then
      printf '  %-12s ok (%s)\n' gtk4 "$gtk_version"
    else
      printf '  %-12s \033[1;31mVELHO\033[0m (%s; o painel pede >= 4.10)\n' gtk4 "$gtk_version"
      problems=$((problems + 1))
    fi
  else
    printf '  %-12s \033[1;31mFALTA\033[0m (pacote de desenvolvimento do GTK4)\n' gtk4
    problems=$((problems + 1))
  fi
  for t in cargo cc g++ git curl vkcube vulkaninfo glslangValidator spirv-val; do
    if have "$t"; then printf '  %-12s ok\n' "$t"; else printf '  %-12s \033[1;31mFALTA\033[0m\n' "$t"; problems=$((problems + 1)); fi
  done
  if have spirv-opt; then printf '  %-12s ok\n' spirv-opt; else printf '  %-12s ausente (opcional: otimiza os shaders)\n' spirv-opt; fi
  if have rustc; then
    local rust_version; rust_version="$(rustc --version | awk '{print $2}' | cut -d- -f1)"
    # Mínimo do workspace (rust-version no Cargo.toml; o painel pede 1.92 pela pilha do GTK4).
    if version_ge "$rust_version" 1.89; then
      printf '  %-12s ok (%s)\n' rustc "$rust_version"
    else
      printf '  %-12s \033[1;31mVELHO\033[0m (%s; o projeto pede >= 1.89, painel >= 1.92)\n' rustc "$rust_version"
      problems=$((problems + 1))
    fi
  else
    printf '  %-12s \033[1;31mFALTA\033[0m\n' rustc
    problems=$((problems + 1))
  fi
  # Loader Vulkan: a biblioteca e pelo menos um ICD (driver). Sem ICD, nenhum jogo Vulkan abre.
  local icds=0 d
  for d in /usr/share/vulkan/icd.d /etc/vulkan/icd.d "$DATA_HOME/vulkan/icd.d"; do
    [ -d "$d" ] && icds=$((icds + $(find "$d" -maxdepth 1 -name '*.json' 2>/dev/null | wc -l)))
  done
  # Sem grep -q: com pipefail, o ldconfig morre de SIGPIPE quando o grep sai cedo e o loader "some".
  if ldconfig -p 2>/dev/null | grep 'libvulkan\.so\.1' >/dev/null || ls /usr/lib*/libvulkan.so.1 /usr/lib/*/libvulkan.so.1 >/dev/null 2>&1; then
    printf '  loader:      libvulkan.so.1 presente, %s ICD(s)\n' "$icds"
    [ "$icds" -gt 0 ] || { printf '               \033[1;31msem ICD: instale o driver Vulkan da GPU (ou mesa-vulkan-drivers)\033[0m\n'; problems=$((problems + 1)); }
  else
    printf '  loader:      \033[1;31mFALTA\033[0m libvulkan.so.1 (pacote vulkan-loader)\n'
    problems=$((problems + 1))
  fi
  # Atalho global: sem a interface GlobalShortcuts do portal (Sway/wlroots, COSMIC, GNOME
  # antigo, X11) o atalho não existe e o daemon só espaça as tentativas; o resto funciona.
  if [ -z "${DBUS_SESSION_BUS_ADDRESS:-}" ] && [ ! -S "${XDG_RUNTIME_DIR:-/nonexistent}/bus" ]; then
    printf '  portal:      não verificado (sem barramento de sessão nesta shell)\n'
  elif have busctl && busctl --user get-property org.freedesktop.portal.Desktop /org/freedesktop/portal/desktop org.freedesktop.portal.GlobalShortcuts version >/dev/null 2>&1; then
    printf '  portal:      GlobalShortcuts presente (atalho global ok)\n'
  elif have gdbus && gdbus call --session --dest org.freedesktop.portal.Desktop --object-path /org/freedesktop/portal/desktop --method org.freedesktop.DBus.Properties.Get org.freedesktop.portal.GlobalShortcuts version >/dev/null 2>&1; then
    printf '  portal:      GlobalShortcuts presente (atalho global ok)\n'
  else
    printf '  portal:      \033[1;33msem GlobalShortcuts\033[0m (atalho global indisponível; use o painel, lrctl toggle ou um bind do compositor)\n'
  fi
  if [ -f "$MANIFEST" ]; then
    local lib; lib="$(sed -n 's/.*"library_path"[[:space:]]*:[[:space:]]*"\([^"]*\)".*/\1/p' "$MANIFEST" | head -n 1)"
    if [ -n "$lib" ] && [ -f "$lib" ]; then
      local elf_class; elf_class="$(readelf -h "$lib" 2>/dev/null | sed -n 's/.*Class:[[:space:]]*//p' || true)"
      printf '  manifesto:   instalado, layer em %s (%s, %s)\n' "$lib" "$(readelf -h "$lib" 2>/dev/null | sed -n 's/.*Machine:[[:space:]]*//p' || echo 'arquitetura ?')" "${elf_class:-classe ?}"
      if [ "$elf_class" != "ELF64" ]; then
        printf '               \033[1;33ma layer instalada não é ELF64: jogo 64 bits não a carrega\033[0m\n'
        problems=$((problems + 1))
      fi
    else
      printf '  manifesto:   \033[1;31minstalado mas a layer sumiu\033[0m (%s; rode scripts/dev.sh install)\n' "${lib:-sem library_path}"
      problems=$((problems + 1))
    fi
  else
    printf '  manifesto:   não instalado (scripts/dev.sh install, ou instale pelo painel/AppImage)\n'
  fi
  if [ "$problems" -eq 0 ]; then
    say "Nenhum problema encontrado"
  else
    warn "$problems problema(s) acima; scripts/dev.sh setup instala os pacotes de sistema"
  fi
}

cmd_build() { (cd "$ROOT" && cargo build --release "$@"); }

cmd_install() {
  cmd_build -p linux-reshade-layer
  local lib="$ROOT/target/release/$LAYER_LIB"
  [ -f "$lib" ] || { warn "não achei $lib"; exit 1; }
  # Após um travamento do PC o .so pode ficar zerado e o Cargo não o refaz; o loader só diz "invalid ELF header".
  if [ "$(head -c 4 "$lib" | tail -c 3)" != "ELF" ]; then
    warn "$lib está corrompido; refazendo"
    (cd "$ROOT" && cargo clean -p linux-reshade-layer --release) && cmd_build -p linux-reshade-layer
  fi
  mkdir -p "$MANIFEST_DIR"
  cat >"$MANIFEST" <<EOF
{
  "file_format_version": "1.2.0",
  "layer": {
    "name": "$LAYER_NAME",
    "type": "GLOBAL",
    "library_path": "$lib",
    "api_version": "1.3.0",
    "implementation_version": "1",
    "description": "linux-reshade (desenvolvimento)",
    "functions": {
      "vkNegotiateLoaderLayerInterfaceVersion": "vkNegotiateLoaderLayerInterfaceVersion"
    },
    "enable_environment": { "$ENABLE_VAR": "1" },
    "disable_environment": { "${ENABLE_VAR}_DISABLE": "1" }
  }
}
EOF
  say "Manifesto instalado em $MANIFEST"
}

cmd_uninstall() { rm -f "$MANIFEST"; say "Manifesto removido"; }

cmd_run() {
  have vkcube || { warn "vkcube não instalado (rode: scripts/dev.sh setup)"; exit 1; }
  [ $# -gt 0 ] || set -- --c 600   # sem argumentos: encerra o vkcube após 600 frames
  : >"$LOG_FILE"
  say "vkcube com a layer ativa; log em $LOG_FILE"
  env "$ENABLE_VAR=1" LINUX_RESHADE_LOG="$LOG_FILE" timeout 60 vkcube "$@" >/dev/null 2>&1 || true
  cat "$LOG_FILE"
}

# Build + instala + roda o vkcube (comando em "$@"); liga e desliga a flag com o lrctl no meio da
# execução e confere que a layer foi carregada, viu os presents e reagiu às duas mudanças.
# Compila dois efeitos para a janela de 500x500 do vkcube (o Sépia, com um parâmetro, e a Inversão).
SMOKE_BUNDLE="$ROOT/build/bundles/Sepia-500x500"
SMOKE_BUNDLE_2="$ROOT/build/bundles/Invert-500x500"
prepare_smoke_bundle() {
  [ -x "$ROOT/build/fx2spv/fx2spv" ] || cmd_fx_tool >&2
  "$ROOT/tools/fx2spv/compile.sh" Sepia 500 500 >/dev/null
  "$ROOT/tools/fx2spv/compile.sh" "$ROOT/crates/postfx/tests/fx/Invert.fx" 500 500 >/dev/null
}

# Deixa o canal com a layer como estava antes do teste: nenhum efeito escolhido e efeitos desligados.
smoke_cleanup() {
  local lrctl="$ROOT/target/release/lrctl"
  [ -x "$lrctl" ] || return 0
  "$lrctl" use none >/dev/null 2>&1 || true
  "$lrctl" off >/dev/null 2>&1 || true
}

# smoke_with <rótulo> <exige-término-limpo 0|1> <timeout-s> <comando...>
smoke_with() {
  local label="$1" strict="$2" limit="$3"; shift 3
  say "smoke ($label): o vkcube abre na tela em foco por ~20 s; evite mexer em janelas até terminar"
  cmd_install
  cmd_build -p linux-reshade-control
  prepare_smoke_bundle
  local lrctl="$ROOT/target/release/lrctl"
  # Sempre deixa o canal limpo ao sair (inclusive em falha): uma escolha esquecida valeria para os jogos de verdade.
  trap smoke_cleanup EXIT
  "$lrctl" off >/dev/null
  "$lrctl" use none >/dev/null
  : >"$LOG_FILE"
  # SMOKE_VALIDATE=1 liga a validation layer do Vulkan; a saída do vkcube fica em $LOG_FILE.out.
  # O bundle NÃO vai pelo ambiente: quem escolhe o efeito é o app de controle (lrctl use).
  local validate_env=()
  [ "${SMOKE_VALIDATE:-0}" = 1 ] && validate_env=("VK_LOADER_LAYERS_ENABLE=*validation*")
  env -u LINUX_RESHADE_BUNDLE "$ENABLE_VAR=1" LINUX_RESHADE_LOG="$LOG_FILE" "${validate_env[@]}" timeout "$limit" "$@" --c 2400 >"$LOG_FILE.out" 2>&1 &
  local pid=$!
  # espera o primeiro present (até ~15 s) antes de mexer no canal
  for _ in $(seq 1 150); do grep -q "vkQueuePresentKHR #1$" "$LOG_FILE" 2>/dev/null && break; sleep 0.1; done
  "$lrctl" use "$SMOKE_BUNDLE" >/dev/null
  # publica um parâmetro antes de ligar: a layer precisa aplicá-lo ao criar o efeito
  "$lrctl" set Strength 0.5 >/dev/null
  # liga, desliga, liga de novo (reaproveita os recursos já criados) e desliga
  sleep 1; "$lrctl" on >/dev/null
  sleep 1.5; "$lrctl" off >/dev/null
  sleep 1; "$lrctl" on >/dev/null
  # troca de efeito com ele ligado: a layer descarta o Sépia e constrói a Inversão
  sleep 1.5; "$lrctl" use "$SMOKE_BUNDLE_2" >/dev/null
  sleep 2; "$lrctl" off >/dev/null
  local rc=0; wait "$pid" || rc=$?
  "$lrctl" use "$SMOKE_BUNDLE" >/dev/null && "$lrctl" reset >/dev/null   # limpa o parâmetro do Sépia
  [ "$rc" = 0 ] || warn "o vkcube terminou com código $rc (124 = estourou o timeout; 143/137 = morto por sinal)"
  local ok=1 patterns=("vkCreateInstance ok" "vkCreateDevice ok" "vkQueuePresentKHR #1$" \
             "estado compartilhado aberto" "efeitos LIGADOS" "efeitos DESLIGADOS" "efeito criado"
             "parâmetros do app de controle aplicados" "o bundle mudou" "Invert-500x500")
  [ "$strict" = 1 ] && patterns+=("vkDestroyInstance")
  if [ "${SMOKE_VALIDATE:-0}" = 1 ]; then
    local issues; issues=$(grep -ciE "VUID|Validation (Error|Warning)" "$LOG_FILE.out" || true)
    if [ "$issues" = 0 ]; then printf '  ok     validation sem mensagens\n'; else
      printf '  FALHOU validation: %s mensagens (veja %s)\n' "$issues" "$LOG_FILE.out"; ok=0; fi
  fi
  # dois efeitos precisam ter sido construídos: o Sépia e, depois da troca, a Inversão
  local built; built=$(grep -c "efeito criado" "$LOG_FILE" || true)
  if [ "$built" -ge 2 ]; then printf '  ok     efeitos construídos: %s\n' "$built"; else printf '  FALHOU efeitos construídos: %s (esperava 2 ou mais)\n' "$built"; ok=0; fi
  for pat in "${patterns[@]}"; do
    if grep -q "$pat" "$LOG_FILE"; then printf '  ok     %s\n' "$pat"; else printf '  FALHOU %s\n' "$pat"; ok=0; fi
  done
  [ "$ok" = 1 ] && say "smoke ($label): passou" || { warn "smoke ($label): falhou (log em $LOG_FILE)"; exit 1; }
}

# --wsi wayland explícito: o caminho XWayland (--wsi xcb) trava nesta máquina mesmo sem a layer.
cmd_smoke() { smoke_with "host" 1 60 vkcube --wsi wayland --width 500 --height 500; }

# O mesmo, com a validation layer: falha se ela acusar qualquer uso incorreto da API.
cmd_validate() { SMOKE_VALIDATE=1 smoke_with "host + validation" 1 60 vkcube --wsi wayland --width 500 --height 500; }

# Encerra o que o smoke-auto abriu e deixa o canal limpo.
# Isola um teste da máquina de quem o roda: os efeitos são os do clone (efeitos próprios e a coleção clássica) e
# os presets vêm de uma pasta vazia, então a pasta de dados e os presets reais do usuário não interferem.
smoke_isolate() { # smoke_isolate <pasta temporária>
  local legacy="$ROOT/third_party/reshade-shaders-legacy/Shaders" slim="$ROOT/third_party/reshade-shaders-slim/Shaders"
  [ -d "$legacy" ] || cmd_fx_tool
  mkdir -p "$1/Presets" "$1/config/linux-reshade" "$1/dados"
  # A configuração também é do teste: com o contador de FPS ligado no config.ini de quem roda, cada plano ganhava uma etapa a mais e
  # as conferências de "cadeia de N etapa(s)" reprovavam (smoke-preset, smoke-depth-effect e smoke-compute).
  printf 'data_dir=%s\n' "$1/dados" >"$1/config/linux-reshade/location.ini"
  export XDG_CONFIG_HOME="$1/config"
  # Estado compartilhado só deste teste: o daemon do usuário (se estiver rodando) não enxerga nem mexe nos jogos dele.
  export LINUX_RESHADE_STATE_DIR="$1/state"
  export LINUX_RESHADE_CACHE="$1/cache" LINUX_RESHADE_PRESETS="$1/Presets"
  export LINUX_RESHADE_EFFECTS="$ROOT/effects:$legacy" LINUX_RESHADE_INCLUDES="$slim:$legacy"
}

smoke_auto_cleanup() {
  [ "${#SMOKE_PIDS[@]}" -gt 0 ] && kill "${SMOKE_PIDS[@]}" 2>/dev/null || true
  smoke_cleanup
}

# Teste da compilação automática. O efeito é escolhido POR NOME com um vkcube de 500x500 aberto (o próprio
# `lrctl use` compila essa resolução); depois abre-se um de 320x240, que só o vigia pode atender, e as
# duas layers precisam ficar prontas. Usa um cache isolado.
cmd_smoke_auto() {
  say "smoke (auto): abre dois vkcube (500x500 e depois 320x240) por ~25 s; evite mexer em janelas até terminar"
  cmd_install
  cmd_build -p linux-reshade-control
  local lrctl="$ROOT/target/release/lrctl" cache; cache="$(mktemp -d)"
  smoke_isolate "$cache"
  # Os PIDs ficam numa variável global: o trap EXIT roda depois desta função terminar, quando as locais já não existem.
  SMOKE_PIDS=()
  trap smoke_auto_cleanup EXIT
  "$lrctl" off >/dev/null; "$lrctl" use none >/dev/null
  : >"$LOG_FILE"
  "$lrctl" watch >"$cache/watch.log" 2>&1 &
  SMOKE_PIDS+=($!)
  local cube_env=(env -u LINUX_RESHADE_BUNDLE "$ENABLE_VAR=1" LINUX_RESHADE_LOG="$LOG_FILE")

  # wait_layers <resolução> <texto>: espera (até ~20 s) uma linha de `lrctl layers` com os dois
  wait_layers() {
    for _ in $(seq 1 200); do "$lrctl" layers | grep "$1" | grep -q "$2" && return 0; sleep 0.1; done
    return 1
  }
  local ok=1
  check() { # check <descrição> <comando de teste>
    if eval "$2"; then printf '  ok     %s\n' "$1"; else printf '  FALHOU %s\n' "$1"; ok=0; fi
  }

  # 1. um jogo de 500x500, sem efeito; escolhe-se o Sépia por nome (o `use` compila 500x500)
  "${cube_env[@]}" timeout 60 vkcube --wsi wayland --width 500 --height 500 --c 1800 >/dev/null 2>&1 &
  local cube1=$!; SMOKE_PIDS+=("$cube1")
  wait_layers 500x500 "nenhum efeito" || true
  "$lrctl" use Sepia
  check "500x500 ficou pronto" 'wait_layers 500x500 pronto'

  # 2. um jogo de OUTRA resolução aparece depois: só o vigia pode compilá-la
  "${cube_env[@]}" timeout 60 vkcube --wsi wayland --width 320 --height 240 --c 1500 >/dev/null 2>&1 &
  local cube2=$!; SMOKE_PIDS+=("$cube2")
  check "320x240 ficou pronto (compilado pelo vigia)" 'wait_layers 320x240 pronto'
  "$lrctl" layers

  # 3. um parâmetro ajustado com o efeito escolhido POR NOME vale para as duas resoluções (cada uma tem um bundle
  #    de id diferente; os parâmetros são identificados pelo efeito e pelo layout, não pelo bundle)
  check "ajustar um parâmetro com a escolha por nome" '"$lrctl" set Strength 0.5 >/dev/null'
  "$lrctl" on >/dev/null; sleep 2; "$lrctl" off >/dev/null
  wait "$cube1" "$cube2" 2>/dev/null || true

  check "o parâmetro foi aplicado nos DOIS jogos" '[ "$(grep "parâmetros do app de controle aplicados" "$LOG_FILE" | grep -o "pid=[0-9]*" | sort -u | wc -l)" -ge 2 ]'
  check "o vigia compilou 320x240" 'grep -q "compilado Sepia para 320x240" "$cache/watch.log"'
  check "bundle 500x500 no cache" '[ -f "$cache/cache/Sepia-500x500/manifest.json" ]'
  check "bundle 320x240 no cache" '[ -f "$cache/cache/Sepia-320x240/manifest.json" ]'
  check "o efeito foi construído nos dois jogos" '[ "$(grep -c "efeito criado" "$LOG_FILE")" -ge 2 ]'
  check "a layer de 320x240 esperou o bundle antes de ele existir" 'grep -q "swapchain 320x240: ainda não há bundle, esperando" "$LOG_FILE"'
  "$lrctl" reset >/dev/null; "$lrctl" use none >/dev/null   # não deixa o Strength ajustado no estado de quem usa a máquina
  [ "$ok" = 1 ] && say "smoke (auto): passou" || { warn "smoke (auto): falhou (logs: $LOG_FILE e $cache/watch.log)"; exit 1; }
}

# Teste da escolha por jogo. Dois vkcube idênticos abertos juntos: o efeito é escolhido para UM deles
# (`--layer <pid>`) e só ele pode ficar pronto; depois a escolha de todos não passa por cima da do jogo, `none`
# tira o efeito só de um, `inherit` o devolve, e um parâmetro ajustado num jogo não chega ao outro.
cmd_smoke_layer() {
  say "smoke (por jogo): abre dois vkcube (400x300) por ~30 s; evite mexer em janelas até terminar"
  cmd_install
  cmd_build -p linux-reshade-control
  local lrctl="$ROOT/target/release/lrctl" cache; cache="$(mktemp -d)"
  smoke_isolate "$cache"
  SMOKE_PIDS=()
  trap smoke_auto_cleanup EXIT
  "$lrctl" off >/dev/null
  # parte de um estado conhecido: o parâmetro de todos nos padrões do efeito
  "$lrctl" use Sepia >/dev/null; "$lrctl" reset >/dev/null; "$lrctl" use none >/dev/null
  : >"$LOG_FILE"
  "$lrctl" watch >"$cache/watch.log" 2>&1 &
  SMOKE_PIDS+=($!)
  local cube_env=(env -u LINUX_RESHADE_BUNDLE "$ENABLE_VAR=1" LINUX_RESHADE_LOG="$LOG_FILE")
  for _ in 1 2; do
    "${cube_env[@]}" timeout 90 vkcube --wsi wayland --width 400 --height 300 --c 4000 >/dev/null 2>&1 &
    SMOKE_PIDS+=($!)
  done

  local ok=1
  check() { if eval "$2"; then printf '  ok     %s\n' "$1"; else printf '  FALHOU %s\n' "$1"; ok=0; fi; }
  # state_of <pid> <texto>: o jogo <pid> mostra <texto> em `lrctl layers`
  state_of() { "$lrctl" layers | awk -v p="$1" '$2==p' | grep -q "$2"; }
  wait_state() { for _ in $(seq 1 200); do state_of "$1" "$2" && return 0; sleep 0.1; done; return 1; }
  for _ in $(seq 1 150); do [ "$("$lrctl" layers | awk 'NR>1 && $2 ~ /^[0-9]+$/' | wc -l)" -ge 2 ] && break; sleep 0.1; done
  local pids; pids=($("$lrctl" layers | awk 'NR>1 && $2 ~ /^[0-9]+$/ {print $2}' | sort -n))
  local A=${pids[0]:-0} B=${pids[1]:-0}
  check "dois jogos com a layer (pids $A e $B)" '[ "$A" != 0 ] && [ "$B" != 0 ] && [ "$A" != "$B" ]'
  "$lrctl" on >/dev/null

  # 1. efeito só para A
  "$lrctl" use Sepia --layer "$A" >/dev/null
  check "A ficou pronto" 'wait_state "$A" pronto'
  sleep 1
  check "B continua sem efeito" 'state_of "$B" "nenhum efeito"'

  # 2. escolha de todos: B passa a seguir; A mantém a sua
  "$lrctl" use Sepia >/dev/null
  check "B passou a seguir a escolha de todos" 'wait_state "$B" pronto'
  check "A segue pronto" 'state_of "$A" pronto'

  # 3. sem efeito só em B
  "$lrctl" use none --layer "$B" >/dev/null
  check "B ficou sem efeito (escolha de todos continua valendo)" 'wait_state "$B" "nenhum efeito"'
  check "A segue pronto" 'state_of "$A" pronto'
  check "o 'current' do jogo diz que é escolha própria" '"$lrctl" current --layer "$B" | grep -q "sem efeito"'

  # 4. herdar de volta
  "$lrctl" use inherit --layer "$B" >/dev/null
  check "B voltou a seguir todos" 'wait_state "$B" pronto'

  # 5. parâmetros por jogo: o ajuste de A não muda o valor de todos nem o de B
  "$lrctl" set Strength 0.5 --layer "$A" >/dev/null
  sleep 2
  check "o parâmetro do jogo A foi aplicado em A" 'grep "parâmetros do app de controle aplicados" "$LOG_FILE" | grep -q "pid=$A"'
  check "A vale 0.5" '[ "$("$lrctl" get Strength --layer "$A")" = 0.5 ]'
  check "B e todos seguem no padrão do efeito (1)" '[ "$("$lrctl" get Strength --layer "$B")" = 1 ] && [ "$("$lrctl" get Strength)" = 1 ]'
  # um ajuste global chega a B (que herda) mas não passa por cima do de A
  "$lrctl" set Strength 0.2 >/dev/null
  check "ajuste de todos chega a B e não muda A" '[ "$("$lrctl" get Strength --layer "$B")" = 0.2 ] && [ "$("$lrctl" get Strength --layer "$A")" = 0.5 ]'

  "$lrctl" reset --layer "$A" >/dev/null; "$lrctl" reset >/dev/null; "$lrctl" use none >/dev/null; "$lrctl" off >/dev/null
  [ "$ok" = 1 ] && say "smoke (por jogo): passou" || { warn "smoke (por jogo): falhou (logs: $LOG_FILE e $cache/watch.log)"; "$lrctl" layers; exit 1; }
}

# Teste do preset por jogo. Um vkcube com a layer e o preset dele (Presets/vkcube) de DUAS técnicas (Sépia e Colourfulness):
# o vigia publica o plano, a layer constrói a cadeia de 2 etapas; editar o preset muda a cadeia, mudar só um
# valor não a reconstrói, e apagar o preset volta à escolha única. Pastas de efeitos e de presets isoladas.
cmd_smoke_preset() {
  say "smoke (preset): abre um vkcube (400x300) por ~25 s; evite mexer em janelas até terminar"
  cmd_install
  cmd_build -p linux-reshade-control
  local lrctl="$ROOT/target/release/lrctl" tmp; tmp="$(mktemp -d)"
  smoke_isolate "$tmp"
  SMOKE_PIDS=()
  trap smoke_auto_cleanup EXIT
  "$lrctl" off >/dev/null; "$lrctl" use none >/dev/null
  : >"$LOG_FILE"
  # o preset é do jogo: Presets/vkcube/game.ini aponta para Noturno.ini (o id é o nome do executável)
  mkdir -p "$tmp/Presets/vkcube"; printf 'preset=Noturno.ini\n' >"$tmp/Presets/vkcube/game.ini"
  local preset="$tmp/Presets/vkcube/Noturno.ini"
  printf 'Techniques=Sepia@Sepia.fx,Colourfulness@Colourfulness.fx\n\n[Sepia.fx]\nStrength=0.5\n' >"$preset"
  "$lrctl" watch >"$tmp/watch.log" 2>&1 &
  SMOKE_PIDS+=($!)
  env -u LINUX_RESHADE_BUNDLE "$ENABLE_VAR=1" LINUX_RESHADE_LOG="$LOG_FILE" timeout 60 vkcube --wsi wayland --width 400 --height 300 --c 3000 >/dev/null 2>&1 &
  SMOKE_PIDS+=($!)

  local ok=1
  check() { if eval "$2"; then printf '  ok     %s\n' "$1"; else printf '  FALHOU %s\n' "$1"; ok=0; fi; }
  waitfor() { for _ in $(seq 1 250); do eval "$1" && return 0; sleep 0.1; done; return 1; }
  chains() { grep -c "cadeia de $1 etapa(s) criada" "$LOG_FILE"; }
  "$lrctl" on >/dev/null

  check "o vigia publicou o plano de 2 etapas" 'waitfor "grep -q \"(2 etapa\|: 2 etapa\" \"$tmp/watch.log\""'
  check "a layer recebeu o plano de 2 etapas" 'waitfor "grep -q \"plano do jogo: 2 etapa\" \"$LOG_FILE\""'
  check "a cadeia de 2 etapas foi construída" 'waitfor "[ \$(chains 2) -ge 1 ]"'
  check "o jogo aparece como pronto" '"$lrctl" layers | grep -q pronto'
  check "a layer contou ao app de controle que as 2 técnicas foram aplicadas" 'waitfor "[ \$(\"$lrctl\" layers | grep -c aplicada) = 2 ]"'
  check "os dois efeitos foram compilados" '[ -f "$tmp/cache/Sepia-400x300/manifest.json" ] && [ -f "$tmp/cache/Colourfulness-400x300/manifest.json" ]'

  # editar o preset: uma técnica só
  sleep 1.2
  printf 'Techniques=Colourfulness@Colourfulness.fx\n' >"$preset"
  check "a layer recebeu o plano de 1 etapa" 'waitfor "grep -q \"plano do jogo: 1 etapa\" \"$LOG_FILE\""'
  check "a cadeia foi reconstruída com 1 etapa" 'waitfor "[ \$(chains 1) -ge 1 ]"'

  # mudar só um valor de uniform: o plano muda, a cadeia não é reconstruída. Quando outra janela tira o foco, o vkcube recria o swapchain e a
  # cadeia é refeita com razão ("primeira escolha" do swapchain novo): essas não contam.
  rebuilds() { grep "reconstrução pedida" "$LOG_FILE" | grep -vc "motivo=primeira escolha" || true; }
  sleep 1.2
  local before; before="$(rebuilds)"
  printf 'Techniques=Colourfulness@Colourfulness.fx\n\n[Colourfulness.fx]\ncolourfulness=0.5\n' >"$preset"
  sleep 2
  check "só um valor mudou: a cadeia não foi reconstruída" '[ "$(rebuilds)" = "$before" ]'

  # uma macro do preset: recompila o efeito (outro bundle, com o nome da variante) e a layer reconstrói a cadeia
  sleep 1.2
  local before_macro; before_macro="$(grep -c "etapa(s) criada" "$LOG_FILE")"
  printf 'PreprocessorDefinitions=SMOKE_Q=2\nTechniques=Colourfulness@Colourfulness.fx\n' >"$preset"
  check "a macro recompilou o efeito (bundle da variante)" 'waitfor "ls \"$tmp\"/cache | grep -q \"^Colourfulness\\.m.*-400x300\$\""'
  check "a layer carregou o bundle da variante" 'waitfor "grep -q \"bundle carregado: .*Colourfulness\\.m\" \"$LOG_FILE\""'
  check "a layer reconstruiu a cadeia com o bundle novo" 'waitfor "[ \$(grep -c \"etapa(s) criada\" \"$LOG_FILE\") -gt $before_macro ]"'

  # apagar o preset: volta à escolha única
  rm -f "$preset"
  check "sem preset a layer volta à escolha única" 'waitfor "grep -q \"sem plano do jogo\" \"$LOG_FILE\""'

  "$lrctl" off >/dev/null; "$lrctl" use none >/dev/null
  [ "$ok" = 1 ] && say "smoke (preset): passou" || { warn "smoke (preset): falhou (logs: $LOG_FILE e $tmp/watch.log)"; "$lrctl" layers; exit 1; }
}

# Teste da observação de profundidade (D1): um vkcube com a layer e a observação ligada; `lrctl layers` precisa listar a
# imagem de profundidade do cubo como candidata escolhida, com desenhos, e a validation layer não pode reclamar de nada.
cmd_smoke_depth() {
  say "smoke (profundidade): abre um vkcube (400x300) por ~15 s; evite mexer em janelas até terminar"
  cmd_install
  cmd_build -p linux-reshade-control
  local lrctl="$ROOT/target/release/lrctl" out; out="$(mktemp -d)"
  : >"$LOG_FILE"
  env -u LINUX_RESHADE_BUNDLE "$ENABLE_VAR=1" LINUX_RESHADE_DEPTH_OBSERVE=1 LINUX_RESHADE_LOG="$LOG_FILE" VK_LOADER_LAYERS_ENABLE='*validation*' \
    timeout 40 vkcube --wsi wayland --width 400 --height 300 --c 700 >"$out/vkcube.txt" 2>&1 &
  SMOKE_PIDS=($!)
  trap smoke_auto_cleanup EXIT
  local ok=1
  check() { if eval "$2"; then printf '  ok     %s\n' "$1"; else printf '  FALHOU %s\n' "$1"; ok=0; fi; }
  waitfor() { for _ in $(seq 1 150); do eval "$1" && return 0; sleep 0.1; done; return 1; }
  check "a layer listou uma candidata de profundidade escolhida" 'waitfor "\"$lrctl\" layers | grep -qE \"^  \\* \\[[0-9]+\\] 400x300\""'
  check "a candidata tem desenhos e vértices" '"$lrctl" layers | grep -E "^  \* \[[0-9]+\] 400x300" | grep -qE "[1-9][0-9]* desenhos, [1-9][0-9]* vértices"'
  check "o passe do jogo limpa a profundidade ao começar" '"$lrctl" layers | grep -E "^  \* \[[0-9]+\] 400x300" | grep -q "clear ->"'
  check "o log da layer registrou a escolha" 'grep -q "profundidade escolhida: 400x300" "$LOG_FILE"'
  wait "${SMOKE_PIDS[0]}" 2>/dev/null || true
  check "a validation layer não reclamou de nada" '! grep -qE "VUID|Validation Error" "$out/vkcube.txt"'
  [ "$ok" = 1 ] && say "smoke (profundidade): passou" || { warn "smoke (profundidade): falhou ($out)"; "$lrctl" layers; exit 1; }
}

# Teste do efeito que usa a profundidade (D2a): um vkcube com a layer ARMADA (acrescenta SAMPLED à profundidade) e a
# gravação forçada da profundidade (o vkcube a descarta), um preset com o DepthView e o vigia. A técnica precisa
# ficar "aplicada" (a layer amostrou a imagem original) e a validation layer não pode reclamar de nada.
cmd_smoke_depth_effect() {
  say "smoke (efeito de profundidade): abre um vkcube (400x300) por ~25 s; evite mexer em janelas até terminar"
  cmd_install
  cmd_build -p linux-reshade-control
  local lrctl="$ROOT/target/release/lrctl" tmp; tmp="$(mktemp -d)"
  smoke_isolate "$tmp"
  mkdir -p "$tmp/Presets/vkcube"
  printf 'preset=Prof.ini\n' >"$tmp/Presets/vkcube/game.ini"
  printf 'Techniques=DepthView@DepthView.fx\n' >"$tmp/Presets/vkcube/Prof.ini"
  SMOKE_PIDS=()
  trap smoke_auto_cleanup EXIT
  "$lrctl" off >/dev/null; "$lrctl" use none >/dev/null
  : >"$LOG_FILE"
  "$lrctl" watch >"$tmp/watch.log" 2>&1 &
  SMOKE_PIDS+=($!)
  env -u LINUX_RESHADE_BUNDLE "$ENABLE_VAR=1" LINUX_RESHADE_DEPTH=1 LINUX_RESHADE_DEPTH_FORCE_STORE=1 LINUX_RESHADE_LOG="$LOG_FILE" \
    VK_LOADER_LAYERS_ENABLE='*validation*' timeout 60 vkcube --wsi wayland --width 400 --height 300 --c 1500 >"$tmp/vkcube.txt" 2>&1 &
  SMOKE_PIDS+=($!)
  local ok=1
  check() { if eval "$2"; then printf '  ok     %s\n' "$1"; else printf '  FALHOU %s\n' "$1"; ok=0; fi; }
  waitfor() { for _ in $(seq 1 250); do eval "$1" && return 0; sleep 0.1; done; return 1; }
  "$lrctl" on >/dev/null
  check "a profundidade do vkcube ficou amostrável" 'waitfor "\"$lrctl\" layers | grep -E \"^  \\* \\[[0-9]+\\] 400x300\" | grep -q amostrável"'
  check "a técnica de profundidade foi aplicada" 'waitfor "\"$lrctl\" layers | grep -q \"DepthView  aplicada\""'
  check "a cadeia foi construída com a profundidade" 'grep -q "cadeia de 1 etapa(s) criada" "$LOG_FILE"'
  # a foto da profundidade depois do 1º passe (cópia dentro do command buffer do jogo) também é amostrada
  "$lrctl" depth pick pass 1 >/dev/null
  check "a layer recebeu o pedido de passe" 'waitfor "grep -q \"pedido para a profundidade:.*candidata None, passe Some(1), limpeza None\" \"$LOG_FILE\""'
  sleep 2
  check "a técnica continua aplicada com a foto do passe" '"$lrctl" layers | grep -q "DepthView  aplicada"'
  "$lrctl" depth pick auto >/dev/null
  check "a layer voltou à escolha automática" 'waitfor "grep -q \"pedido para a profundidade:.*candidata None, passe None, limpeza None\" \"$LOG_FILE\""'
  sleep 2
  "$lrctl" off >/dev/null
  wait "${SMOKE_PIDS[1]}" 2>/dev/null || true
  check "a validation layer não reclamou de nada" '! grep -qE "VUID|Validation Error" "$tmp/vkcube.txt"'
  [ "$ok" = 1 ] && say "smoke (efeito de profundidade): passou" || { warn "smoke (efeito de profundidade): falhou ($tmp, $LOG_FILE)"; "$lrctl" layers; grep -E "pulada|profundidade|cadeia" "$LOG_FILE" | tail -8; exit 1; }
}

cmd_smoke_compute() {
  say "smoke (compute): abre um vkcube (400x300) por ~25 s; evite mexer em janelas até terminar"
  cmd_install
  cmd_build -p linux-reshade-control
  local lrctl="$ROOT/target/release/lrctl" tmp; tmp="$(mktemp -d)"
  smoke_isolate "$tmp"
  mkdir -p "$tmp/Presets/vkcube"
  printf 'preset=Compute.ini\n' >"$tmp/Presets/vkcube/game.ini"
  printf 'Techniques=ComputeInvert@ComputeInvert.fx\n' >"$tmp/Presets/vkcube/Compute.ini"
  SMOKE_PIDS=()
  trap smoke_auto_cleanup EXIT
  "$lrctl" off >/dev/null; "$lrctl" use none >/dev/null
  : >"$LOG_FILE"
  "$lrctl" watch >"$tmp/watch.log" 2>&1 &
  SMOKE_PIDS+=($!)
  env -u LINUX_RESHADE_BUNDLE "$ENABLE_VAR=1" LINUX_RESHADE_LOG="$LOG_FILE" \
    VK_LOADER_LAYERS_ENABLE='*validation*' timeout 60 vkcube --wsi wayland --width 400 --height 300 --c 1500 >"$tmp/vkcube.txt" 2>&1 &
  SMOKE_PIDS+=($!)
  local ok=1
  check() { if eval "$2"; then printf '  ok     %s\n' "$1"; else printf '  FALHOU %s\n' "$1"; ok=0; fi; }
  waitfor() { for _ in $(seq 1 250); do eval "$1" && return 0; sleep 0.1; done; return 1; }
  "$lrctl" on >/dev/null
  check "a técnica de compute foi aplicada" 'waitfor "\"$lrctl\" layers | grep -q \"ComputeInvert  aplicada\""'
  check "a cadeia de compute foi construída" 'grep -q "cadeia de 1 etapa(s) criada" "$LOG_FILE"'
  sleep 3
  "$lrctl" off >/dev/null
  wait "${SMOKE_PIDS[1]}" 2>/dev/null || true
  check "a validation layer não reclamou de nada" '! grep -qE "VUID|Validation Error" "$tmp/vkcube.txt"'
  [ "$ok" = 1 ] && say "smoke (compute): passou" || { warn "smoke (compute): falhou ($tmp, $LOG_FILE)"; "$lrctl" layers; grep -E "pulada|cadeia" "$LOG_FILE" | tail -8; exit 1; }
}

# Prepara a layer para um app Flatpak (por exemplo o Sober, que roda o Roblox). O app roda dentro de um sandbox e (medido com o
# Sober) o Roblox só carrega layers Vulkan que vêm de uma EXTENSÃO do runtime (`org.freedesktop.Platform.VulkanLayer.*`, montada
# em /usr/lib/extensions/vulkan): uma layer em pasta comum (home, /tmp, dados do app) derruba o jogo ao carregar. Então este comando
# empacota a layer como uma extensão local do usuário, instala e libera o resto (memória compartilhada, cache de bundles, variáveis).
#   scripts/dev.sh flatpak-layer [app-id] [--apply|--undo]     (padrão: org.vinegarhq.Sober; sem opção só mostra o que faria)
cmd_flatpak_layer() {
  local app="org.vinegarhq.Sober" mode="show" arg
  for arg in "$@"; do
    case "$arg" in
      --apply) mode="apply" ;;
      --undo) mode="undo" ;;
      -*) warn "opção desconhecida: $arg"; exit 2 ;;
      *) app="$arg" ;;
    esac
  done
  command -v flatpak >/dev/null || { warn "flatpak não está instalado"; exit 1; }
  local id="org.freedesktop.Platform.VulkanLayer.linux_reshade" name="linux_reshade"
  local base="${XDG_DATA_HOME:-$HOME/.local/share}/linux-reshade/flatpak" cache="${XDG_CACHE_HOME:-$HOME/.cache}/linux-reshade"
  # O runtime do app e a versão do ponto de extensão VulkanLayer dele.
  local runtime version
  runtime="$(flatpak info "$app" 2>/dev/null | awk '/Runtime:/{print $2}')"
  [ -n "$runtime" ] || { warn "não achei o app $app (instalado?)"; exit 1; }
  version="$(flatpak info --show-metadata "$runtime" 2>/dev/null | awk '/^\[Extension org.freedesktop.Platform.VulkanLayer\]/{f=1;next} /^\[/{f=0} f&&/^version *=/{gsub(/ /,"");sub(/version=/,"");print;exit}')"
  [ -n "$version" ] || { warn "o runtime $runtime não tem o ponto de extensão VulkanLayer"; exit 1; }
  local -a grant=(--device=shm "--filesystem=$cache:ro" "--env=$ENABLE_VAR=1" "--env=LINUX_RESHADE_DEPTH=1" "--env=LINUX_RESHADE_LOG=/tmp/linux-reshade-flatpak.log" --env=LINUX_RESHADE_SIGNALS=1)
  local -a revoke=(--nodevice=shm "--nofilesystem=$cache" "--unset-env=$ENABLE_VAR" --unset-env=LINUX_RESHADE_DEPTH --unset-env=LINUX_RESHADE_LOG --unset-env=LINUX_RESHADE_SIGNALS)
  if [ "$mode" = "undo" ]; then
    flatpak override --user "${revoke[@]}" "$app"
    flatpak --user uninstall -y "$id" >/dev/null 2>&1 || true
    say "removido de $app (extensão e permissões)"
    return
  fi
  cmd_install >/dev/null
  rm -rf "$base/ext"; mkdir -p "$base/ext/files/lib" "$base/ext/files/share/vulkan/implicit_layer.d"
  cp -f "$ROOT/target/release/$LAYER_LIB" "$base/ext/files/lib/$LAYER_LIB"
  cat >"$base/ext/metadata" <<EOF
[Runtime]
name=$id
runtime=org.freedesktop.Platform/x86_64/$version
sdk=org.freedesktop.Sdk/x86_64/$version

[ExtensionOf]
ref=runtime/org.freedesktop.Platform/x86_64/$version
EOF
  sed "s|\"library_path\": \"[^\"]*\"|\"library_path\": \"/usr/lib/extensions/vulkan/$name/lib/$LAYER_LIB\"|" "$MANIFEST" >"$base/ext/files/share/vulkan/implicit_layer.d/$(basename "$MANIFEST")"
  # Repositório novo a cada vez: reaproveitar o antigo deixava o flatpak instalando o commit velho ("nada a atualizar").
  flatpak --user uninstall -y "$id//$version" >/dev/null 2>&1 || true
  flatpak --user remote-delete --force lr-local >/dev/null 2>&1 || true
  rm -rf "$base/repo"
  flatpak build-export --runtime "$base/repo" "$base/ext" "$version" >/dev/null || { warn "build-export falhou"; exit 1; }
  say "extensão $id//$version empacotada (refaça este comando depois de recompilar a layer)"
  case "$mode" in
    apply)
      flatpak --user remote-add --no-gpg-verify lr-local "$base/repo" || { warn "não consegui registrar o repositório local"; exit 1; }
      flatpak --user install -y lr-local "$id//$version" >/dev/null || { warn "não consegui instalar a extensão"; exit 1; }
      flatpak override --user "${grant[@]}" "$app" && say "pronto para $app (desfaça com: scripts/dev.sh flatpak-layer $app --undo)" ;;
    *) echo "flatpak override --user ${grant[*]} $app"; say "para instalar a extensão e liberar o app: scripts/dev.sh flatpak-layer $app --apply" ;;
  esac
}

# Teste da escolha por limpeza de profundidade: um app de renderização dinâmica (como o DXVK) com limpezas DENTRO do passe, numa
# superfície headless, com a validation layer. Confere a foto gravada antes da limpeza escolhida e nenhum erro de validação.
cmd_smoke_dynamic() {
  say "smoke (renderização dinâmica): roda um app headless de 150 quadros na GPU de software"
  cmd_install
  cargo build --release -p linux-reshade-layer --example dynamic_clear >/dev/null 2>&1 || { warn "não compilei o exemplo"; exit 1; }
  local tmp out; tmp="$(mktemp -d)"
  out="$(LINUX_RESHADE=1 LINUX_RESHADE_DEPTH=1 LINUX_RESHADE_STATE_DIR="$tmp" LINUX_RESHADE_LOG="$tmp/log.txt" VK_LOADER_LAYERS_ENABLE='*validation*' timeout 120 "$ROOT/target/release/examples/dynamic_clear" 2>&1)"
  local ok=1
  check() { if eval "$2"; then printf '  ok     %s\n' "$1"; else printf '  FALHOU %s\n' "$1"; ok=0; fi; }
  check "o app terminou os quadros" 'grep -q "dynamic_clear: 150 quadros" <<<"$out"'
  check "a foto da profundidade foi gravada antes da limpeza 2 (a que apaga mais desenhos)" 'grep -q "foto da profundidade gravada antes da limpeza 2" "$tmp/log.txt"'
  # "Validation Error" além de VUID: erro de núcleo sem VUID no texto (ex.: aspecto errado
  # numa barreira, `InvalidImageAspect`) passava despercebido só procurando VUID.
  check "a validation layer não reclamou de nada" '! grep -qE "VUID|Validation Error" <<<"$out"'
  # Com uma consulta de oclusão aberta atravessando as limpezas, partir o passe seria inválido: a layer não parte (e avisa); o
  # `storeOp` DONT_CARE da profundidade vira STORE para a primeira metade guardar o que a segunda lê.
  local tq outq; tq="$(mktemp -d)"
  outq="$(DYN_QUERY=1 LINUX_RESHADE=1 LINUX_RESHADE_DEPTH=1 LINUX_RESHADE_STATE_DIR="$tq" LINUX_RESHADE_LOG="$tq/log.txt" VK_LOADER_LAYERS_ENABLE='*validation*' timeout 120 "$ROOT/target/release/examples/dynamic_clear" 2>&1)"
  check "consulta aberta: o app terminou os quadros" 'grep -q "dynamic_clear: 150 quadros" <<<"$outq"'
  # A limpeza da cena (a 2, com 40 desenhos) fica num passe com consulta aberta e não é partida; a regra automática cai na última limpeza
  # que dá para partir antes dela (a 1, fora do passe): a foto sai dali, nunca de dentro do passe com a consulta.
  check "consulta aberta: a layer não partiu o passe e avisou" 'grep -q "passe não partido" "$tq/log.txt" && grep -q "foto da profundidade gravada antes da limpeza 1" "$tq/log.txt" && ! grep -q "antes da limpeza 2" "$tq/log.txt"'
  check "consulta aberta: a validation layer não reclamou de nada" '! grep -qE "VUID|Validation Error" <<<"$outq"'
  # Como no Rocket League: as limpezas só apagam o estêncil e a consulta aparece em rajadas mais curtas que a histerese da escolha. Nos quadros
  # dela a cópia no meio do passe não sai, e os efeitos têm de receber a profundidade do quadro atual, não a foto parada.
  # (A linha "foto gravada antes da limpeza N" só sai se a primeira foto de todas vier do ponto escolhido; aqui ela pode vir da imagem viva.)
  local tb outb; tb="$(mktemp -d)"
  LINUX_RESHADE_STATE_DIR="$tb" "$ROOT/target/release/lrctl" on >/dev/null
  outb="$(DYN_QUERY=bursts DYN_STENCIL_CLEAR=1 LINUX_RESHADE=1 LINUX_RESHADE_DEPTH=1 LINUX_RESHADE_BUNDLE="$ROOT/build/bundles/DepthView-{W}x{H}" LINUX_RESHADE_STATE_DIR="$tb" LINUX_RESHADE_LOG="$tb/log.txt" VK_LOADER_LAYERS_ENABLE='*validation*' timeout 120 "$ROOT/target/release/examples/dynamic_clear" 2>&1)"
  check "consulta em rajadas: os passes sem ela são partidos na limpeza 2 e os com ela não" 'grep -q "dynamic_clear: 150 quadros" <<<"$outb" && grep -qE "limpeza escolhida: 2 de 3 .*partidos/pulados: [1-9][0-9]*/[1-9]" "$tb/log.txt"'
  check "consulta em rajadas: nenhum quadro ficou com a foto de outro" 'grep -qE "com efeito: [0-9]+/[1-9][0-9]*;.*quadros com a foto de outro quadro: 0;" <<<"$(grep "partidos/pulados" "$tb/log.txt" | tail -1)"'
  check "consulta em rajadas: a validation layer não reclamou de nada" '! grep -qE "VUID|Validation Error" <<<"$outb"'
  # O gol do Rocket League: além disso, um passe seguinte apaga a profundidade. A imagem do fim do quadro não serve mais, e a cópia tem de sair
  # no último momento antes de ela ser apagada.
  local tg outg; tg="$(mktemp -d)"
  LINUX_RESHADE_STATE_DIR="$tg" "$ROOT/target/release/lrctl" on >/dev/null
  outg="$(DYN_QUERY=bursts DYN_STENCIL_CLEAR=1 DYN_SECOND_SCENE=corner LINUX_RESHADE=1 LINUX_RESHADE_DEPTH=1 LINUX_RESHADE_BUNDLE="$ROOT/build/bundles/DepthView-{W}x{H}" LINUX_RESHADE_STATE_DIR="$tg" LINUX_RESHADE_LOG="$tg/log.txt" VK_LOADER_LAYERS_ENABLE='*validation*' timeout 120 "$ROOT/target/release/examples/dynamic_clear" 2>&1)"
  check "rajadas e a profundidade apagada depois: nenhum quadro ficou com a foto de outro" 'grep -q "dynamic_clear: 150 quadros" <<<"$outg" && grep -qE "com efeito: [0-9]+/[1-9][0-9]*;.*partidos/pulados: [1-9][0-9]*/[1-9][0-9]*; quadros com a foto de outro quadro: 0;" <<<"$(grep "partidos/pulados" "$tg/log.txt" | tail -1)"'
  check "rajadas e a profundidade apagada depois: a validation layer não reclamou de nada" '! grep -qE "VUID|Validation Error" <<<"$outg"'
  # A troca de câmera do Rocket League: por alguns quadros só há a limpeza do começo, e a cena vem depois dela. Copiar antes dessa limpeza seria
  # entregar a profundidade do quadro anterior (e o contador não veria: a cópia é deste quadro, o que ela pega é que não).
  local tn outn; tn="$(mktemp -d)"
  LINUX_RESHADE_STATE_DIR="$tn" "$ROOT/target/release/lrctl" on >/dev/null
  outn="$(DYN_LONE_CLEAR=1 DYN_STENCIL_CLEAR=1 LINUX_RESHADE=1 LINUX_RESHADE_DEPTH=1 LINUX_RESHADE_BUNDLE="$ROOT/build/bundles/DepthView-{W}x{H}" LINUX_RESHADE_STATE_DIR="$tn" LINUX_RESHADE_LOG="$tn/log.txt" VK_LOADER_LAYERS_ENABLE='*validation*' timeout 120 "$ROOT/target/release/examples/dynamic_clear" 2>&1)"
  check "só a limpeza do começo por alguns quadros: nenhum quadro ficou com a foto de outro" 'grep -q "dynamic_clear: 150 quadros" <<<"$outn" && grep -qE "com efeito: [0-9]+/[1-9][0-9]*;.*quadros com a foto de outro quadro: 0;" <<<"$(grep "partidos/pulados" "$tn/log.txt" | tail -1)"'
  check "só a limpeza do começo por alguns quadros: a cópia nunca saiu antes dela" 'grep -q "capture=clear:2" "$tn/log.txt" && ! grep -q "capture=clear:1" "$tn/log.txt"'
  check "só a limpeza do começo por alguns quadros: a validation layer não reclamou de nada" '! grep -qE "VUID|Validation Error" <<<"$outn"'
  local td outd; td="$(mktemp -d)"
  outd="$(DYN_DONTCARE=1 LINUX_RESHADE=1 LINUX_RESHADE_DEPTH=1 LINUX_RESHADE_STATE_DIR="$td" LINUX_RESHADE_LOG="$td/log.txt" VK_LOADER_LAYERS_ENABLE='*validation*' timeout 120 "$ROOT/target/release/examples/dynamic_clear" 2>&1)"
  check "storeOp DONT_CARE: o passe foi partido e a validation layer não reclamou" 'grep -q "foto da profundidade gravada antes da limpeza 2" "$td/log.txt" && ! grep -qE "VUID|Validation Error" <<<"$outd"'
  # A mesma cena com MSAA de 4 amostras (cor e profundidade): a layer resolve a profundidade numa imagem de uma amostra.
  local tmp2 out2; tmp2="$(mktemp -d)"
  out2="$(DYN_MSAA=4 LINUX_RESHADE=1 LINUX_RESHADE_DEPTH=1 LINUX_RESHADE_STATE_DIR="$tmp2" LINUX_RESHADE_LOG="$tmp2/log.txt" VK_LOADER_LAYERS_ENABLE='*validation*' timeout 120 "$ROOT/target/release/examples/dynamic_clear" 2>&1)"
  check "MSAA: o app terminou os quadros" 'grep -q "dynamic_clear: 150 quadros" <<<"$out2"'
  check "MSAA: a profundidade resolvida foi gravada" 'grep -q "foto da profundidade gravada" "$tmp2/log.txt"'
  check "MSAA: a validation layer não reclamou de nada" '! grep -qE "VUID|Validation Error" <<<"$out2"'
  # Um resolve por quadro (não um por passe): o contador do diagnóstico, lido por volta do quadro 90,
  # fica perto do número de quadros, não do número de passes.
  check "MSAA: um resolve por quadro" 'n=$(grep -o "resolves MSAA: [0-9]*" "$tmp2/log.txt" | tail -1 | grep -o "[0-9]*"); [ -n "$n" ] && [ "$n" -gt 0 ] && [ "$n" -le 120 ]'
  # Cor com `storeOp` DONT_CARE: partir o passe reabre com `LOAD`, então a layer força `STORE` nos anexos de cor do
  # passe observado; o app confere (readback) o pixel que só a primeira metade desenhou.
  local tc outc; tc="$(mktemp -d)"
  outc="$(DYN_COLOR_DONTCARE=1 LINUX_RESHADE=1 LINUX_RESHADE_DEPTH=1 LINUX_RESHADE_STATE_DIR="$tc" LINUX_RESHADE_LOG="$tc/log.txt" VK_LOADER_LAYERS_ENABLE='*validation*' timeout 120 "$ROOT/target/release/examples/dynamic_clear" 2>&1)"
  check "cor DONT_CARE: o passe foi partido, a cor final confere e a validation layer não reclamou" 'grep -q "foto da profundidade gravada antes da limpeza 2" "$tc/log.txt" && grep -q "cor final canto BGRA=\[230, 153, 51, 255\]" <<<"$outc" && ! grep -qE "VUID|Validation Error" <<<"$outc"'
  # Anexo de cor com estrutura encadeada (`VkRenderingAttachmentFlagsInfoKHR`): a layer não sabe reconstruí-la, então
  # não parte o passe e a regra cai na limpeza do começo do quadro. A validation layer desta máquina (header 275) ainda
  # não conhece a estrutura e reclama do próprio app; o que se confere é que ela não reclama de mais nada.
  local tp outp; tp="$(mktemp -d)"
  outp="$(DYN_ATTACH_PNEXT=1 LINUX_RESHADE=1 LINUX_RESHADE_DEPTH=1 LINUX_RESHADE_STATE_DIR="$tp" LINUX_RESHADE_LOG="$tp/log.txt" VK_LOADER_LAYERS_ENABLE='*validation*' timeout 120 "$ROOT/target/release/examples/dynamic_clear" 2>&1)"
  check "pNext de anexo: o passe não foi partido e a foto caiu na limpeza 1" 'grep -q "passe não partido: um anexo tem estrutura encadeada" "$tp/log.txt" && grep -q "foto da profundidade gravada antes da limpeza 1" "$tp/log.txt" && ! grep -q "antes da limpeza 2" "$tp/log.txt"'
  # O aviso de limite de repetições ("This VUID has now been reported 10 times", validation 1.4.363) não é erro novo.
  check "pNext de anexo: a validation layer só reclamou da estrutura que ela não conhece" '! grep -E "VUID|Validation Error" <<<"$outp" | grep -qvE "VUID-VkRenderingAttachmentInfo-pNext-pNext|VUID-VkDeviceCreateInfo-pNext-pNext|This VUID has now been reported"'
  # A estrutura que o DXVK 3 põe em todo anexo (`VkAttachmentFeedbackLoopInfoEXT`) a layer sabe repetir: parte o passe como sempre. Quando
  # recusava, a foto caía na limpeza do começo do quadro e os efeitos do ATLYSS liam uma profundidade vazia.
  local tl outl; tl="$(mktemp -d)"
  outl="$(DYN_FEEDBACK_LOOP=1 DYN_COLOR_DONTCARE=1 LINUX_RESHADE=1 LINUX_RESHADE_DEPTH=1 LINUX_RESHADE_STATE_DIR="$tl" LINUX_RESHADE_LOG="$tl/log.txt" VK_LOADER_LAYERS_ENABLE='*validation*' timeout 120 "$ROOT/target/release/examples/dynamic_clear" 2>&1)"
  check "anexos como os do DXVK 3: o passe foi partido, a cor final confere e a validation layer não reclamou" 'grep -q "foto da profundidade gravada antes da limpeza 2" "$tl/log.txt" && grep -q "cor final canto BGRA=\[230, 153, 51, 255\]" <<<"$outl" && ! grep -qE "VUID|Validation Error" <<<"$outl"'
  # A flag que o DXVK 3.1 põe no passe quando um alvo também pode ser lido como input attachment: descreve o passe inteiro e a layer a repete.
  # Quando recusava, os efeitos do Rocket League liam a profundidade do quadro anterior.
  local tg outg; tg="$(mktemp -d)"
  outg="$(DYN_LOCAL_READ=1 DYN_FEEDBACK_LOOP=1 DYN_COLOR_DONTCARE=1 LINUX_RESHADE=1 LINUX_RESHADE_DEPTH=1 LINUX_RESHADE_STATE_DIR="$tg" LINUX_RESHADE_LOG="$tg/log.txt" VK_LOADER_LAYERS_ENABLE='*validation*' timeout 120 "$ROOT/target/release/examples/dynamic_clear" 2>&1)"
  check "passe com a flag do DXVK 3.1: foi partido, a cor final confere e a validation layer não reclamou" 'grep -q "foto da profundidade gravada antes da limpeza 2" "$tg/log.txt" && grep -q "cor final canto BGRA=\[230, 153, 51, 255\]" <<<"$outg" && ! grep -qE "VUID|Validation Error" <<<"$outg"'
  # Cor transitória: o conteúdo não sobrevive ao fim do passe e forçar `STORE` não preserva; não partir.
  local tt outt; tt="$(mktemp -d)"
  outt="$(DYN_COLOR_TRANSIENT=1 LINUX_RESHADE=1 LINUX_RESHADE_DEPTH=1 LINUX_RESHADE_STATE_DIR="$tt" LINUX_RESHADE_LOG="$tt/log.txt" VK_LOADER_LAYERS_ENABLE='*validation*' timeout 120 "$ROOT/target/release/examples/dynamic_clear" 2>&1)"
  check "cor transitória: o passe não foi partido, a foto caiu na limpeza 1 e a validation layer não reclamou" 'grep -q "passe não partido: um anexo é transitório" "$tt/log.txt" && grep -q "foto da profundidade gravada antes da limpeza 1" "$tt/log.txt" && ! grep -qE "VUID|Validation Error" <<<"$outt"'
  # Estêncil em anexo separado com `storeOp` DONT_CARE: vira `STORE` junto com a profundidade e o passe parte.
  local ts outs; ts="$(mktemp -d)"
  outs="$(DYN_STENCIL_DONTCARE=1 LINUX_RESHADE=1 LINUX_RESHADE_DEPTH=1 LINUX_RESHADE_STATE_DIR="$ts" LINUX_RESHADE_LOG="$ts/log.txt" VK_LOADER_LAYERS_ENABLE='*validation*' timeout 120 "$ROOT/target/release/examples/dynamic_clear" 2>&1)"
  check "estêncil DONT_CARE: o passe foi partido e a validation layer não reclamou" 'grep -q "foto da profundidade gravada antes da limpeza 2" "$ts/log.txt" && ! grep -qE "VUID|Validation Error" <<<"$outs"'
  # Sem foto (`LINUX_RESHADE_DEPTH_NO_SNAPSHOT`): nenhuma cópia aconteceria, então nenhum passe é partido.
  local tn outn; tn="$(mktemp -d)"
  outn="$(LINUX_RESHADE_DEPTH_NO_SNAPSHOT=1 LINUX_RESHADE=1 LINUX_RESHADE_DEPTH=1 LINUX_RESHADE_STATE_DIR="$tn" LINUX_RESHADE_LOG="$tn/log.txt" VK_LOADER_LAYERS_ENABLE='*validation*' timeout 120 "$ROOT/target/release/examples/dynamic_clear" 2>&1)"
  check "sem foto: nenhum passe partido e a validation layer não reclamou" '! grep -q "foto da profundidade gravada antes da limpeza" "$tn/log.txt" && grep -q "passes partidos/pulados: 0/0" "$tn/log.txt" && ! grep -qE "VUID|Validation Error" <<<"$outn"'
  # Sem partição (`split=off`): a limpeza da cena, no meio do passe, não pode ser copiada; a regra automática cai na que pode (a do começo do
  # quadro) e a foto segue sendo gravada, em vez de ficar parada à espera de uma cópia que não vem.
  local tw outw; tw="$(mktemp -d)"
  outw="$(LINUX_RESHADE_DEPTH_NO_SPLIT=1 LINUX_RESHADE=1 LINUX_RESHADE_DEPTH=1 LINUX_RESHADE_STATE_DIR="$tw" LINUX_RESHADE_LOG="$tw/log.txt" VK_LOADER_LAYERS_ENABLE='*validation*' timeout 120 "$ROOT/target/release/examples/dynamic_clear" 2>&1)"
  check "sem partição: a foto sai antes da limpeza 1 e a validation layer não reclamou" 'grep -q "foto da profundidade gravada antes da limpeza 1" "$tw/log.txt" && grep -q "passes partidos/pulados: 0/0" "$tw/log.txt" && ! grep -qE "VUID|Validation Error" <<<"$outw"'
  # MSAA com profundidade D24 e D16: a foto e a view que os efeitos usam têm de ter o mesmo formato.
  for fmt in d24 d16; do
    local tf outf; tf="$(mktemp -d)"
    outf="$(DYN_MSAA=4 DYN_DEPTH_FORMAT=$fmt LINUX_RESHADE=1 LINUX_RESHADE_DEPTH=1 LINUX_RESHADE_STATE_DIR="$tf" LINUX_RESHADE_LOG="$tf/log.txt" VK_LOADER_LAYERS_ENABLE='*validation*' timeout 120 "$ROOT/target/release/examples/dynamic_clear" 2>&1)"
    check "MSAA $fmt: quadros, foto resolvida e validation limpa" 'grep -q "dynamic_clear: 150 quadros" <<<"$outf" && grep -q "foto da profundidade gravada" "$tf/log.txt" && ! grep -qE "VUID|Validation Error" <<<"$outf"'
  done
  # O DXVK não liga de novo o pipeline nem os descritores entre dois passes. Depois da cena (e da foto), o app apaga a cor e desenha sem
  # ligar nada: com o resolve MSAA por desenho no command buffer do jogo saía tudo preto (o ATLYSS com anti-aliasing).
  local kept
  for kept in DYN_MSAA=1 DYN_MSAA=4 "DYN_MSAA=4 LINUX_RESHADE_TEST_MSAA_DRAW=1"; do
    local tk outk; tk="$(mktemp -d)"
    # shellcheck disable=SC2086
    outk="$(env $kept DYN_KEEP_STATE=1 LINUX_RESHADE=1 LINUX_RESHADE_DEPTH=1 LINUX_RESHADE_STATE_DIR="$tk" LINUX_RESHADE_LOG="$tk/log.txt" VK_LOADER_LAYERS_ENABLE='*validation*' timeout 120 "$ROOT/target/release/examples/dynamic_clear" 2>&1)"
    check "o que o jogo ligou continua ligado depois da foto ($kept)" 'grep -q "cor final canto BGRA=\[230, 153, 51, 255\]" <<<"$outk" && ! grep -qE "VUID|Validation Error" <<<"$outk"'
  done
  # O jogo destrói a profundidade ao trocar de cena esperando só os envios dele; a cópia que a layer faz no present vai depois. Sem
  # esperar por ela, a GPU lia uma imagem já liberada (Xid 13 no ATLYSS). A cópia só existe com um efeito que leia a profundidade.
  cmd_build -p linux-reshade-control
  [ -x "$ROOT/build/fx2spv/fx2spv" ] || cmd_fx_tool >&2
  "$ROOT/tools/fx2spv/compile.sh" "$ROOT/effects/DepthView.fx" 256 256 >/dev/null
  local case
  for case in DYN_MSAA=1 DYN_MSAA=4 "DYN_MSAA=4 LINUX_RESHADE_TEST_MSAA_DRAW=1"; do
    local tr outr; tr="$(mktemp -d)"
    LINUX_RESHADE_STATE_DIR="$tr" "$ROOT/target/release/lrctl" on >/dev/null
    # shellcheck disable=SC2086
    outr="$(env $case DYN_RECREATE=5 LINUX_RESHADE=1 LINUX_RESHADE_DEPTH=1 LINUX_RESHADE_BUNDLE="$ROOT/build/bundles/DepthView-{W}x{H}" LINUX_RESHADE_STATE_DIR="$tr" LINUX_RESHADE_LOG="$tr/log.txt" VK_LOADER_LAYERS_ENABLE='*validation*' timeout 120 "$ROOT/target/release/examples/dynamic_clear" 2>&1)"
    check "profundidade destruída e recriada ($case): a layer esperou a cópia dela e a validation layer não reclamou" 'grep -q "dynamic_clear: 150 quadros" <<<"$outr" && grep -q "destruída pelo jogo: [0-9]* cópia(s) dela na fila da GPU" "$tr/log.txt" && ! grep -qE "VUID|Validation Error" <<<"$outr"'
  done
  # A Unity guarda a cena de cabeça para baixo quando a desenha numa textura, e o sentido dos triângulos à vista diz isso. A cena do teste ocupa
  # só a metade de cima da imagem: com os triângulos no sentido anti-horário a foto sai espelhada, e o DepthView a mostra na de baixo.
  local above='em cima BGRA=\[76, 76, 76, 255\] embaixo BGRA=\[0, 0, 0, 255\]' below='em cima BGRA=\[0, 0, 0, 255\] embaixo BGRA=\[76, 76, 76, 255\]'
  for case in DYN_WINDING=cw DYN_WINDING=ccw "DYN_WINDING=ccw DYN_MSAA=4" "DYN_WINDING=ccw LINUX_RESHADE_AUTO_UPSIDE=0"; do
    local tu outu expected="$above"; tu="$(mktemp -d)"
    case "$case" in *AUTO_UPSIDE=0) ;; *ccw*) expected="$below" ;; esac
    LINUX_RESHADE_STATE_DIR="$tu" "$ROOT/target/release/lrctl" on >/dev/null
    # shellcheck disable=SC2086
    outu="$(env LINUX_RESHADE_AUTO_UPSIDE=1 $case LINUX_RESHADE=1 LINUX_RESHADE_DEPTH=1 LINUX_RESHADE_BUNDLE="$ROOT/build/bundles/DepthView-{W}x{H}" LINUX_RESHADE_STATE_DIR="$tu" LINUX_RESHADE_LOG="$tu/log.txt" VK_LOADER_LAYERS_ENABLE='*validation*' timeout 120 "$ROOT/target/release/examples/dynamic_clear" 2>&1)"
    check "orientação da profundidade pelo sentido dos triângulos ($case)" 'grep -q "$expected" <<<"$outu" && ! grep -qE "VUID|Validation Error" <<<"$outu"'
  done
  # Depois da cena, o app apaga a profundidade e desenha por cima, na mesma cor. Se o que veio depois enche a tela e tem relevo (a seleção de save
  # do A Hat in Time), é a profundidade dele que vale; num canto (a interface em 3D do mesmo jogo) ou lisa (um painel), a da cena.
  local second
  for second in full corner flat "full DYN_DEPTH_FORMAT=d24" "full DYN_DEPTH_FORMAT=d16" "corner DYN_DEPTH_FORMAT=d24"; do
    local te oute; te="$(mktemp -d)"
    LINUX_RESHADE_STATE_DIR="$te" "$ROOT/target/release/lrctl" on >/dev/null
    # shellcheck disable=SC2086
    oute="$(env DYN_SECOND_SCENE=$second LINUX_RESHADE=1 LINUX_RESHADE_DEPTH=1 LINUX_RESHADE_BUNDLE="$ROOT/build/bundles/DepthView-{W}x{H}" LINUX_RESHADE_STATE_DIR="$te" LINUX_RESHADE_LOG="$te/log.txt" VK_LOADER_LAYERS_ENABLE='*validation*' timeout 120 "$ROOT/target/release/examples/dynamic_clear" 2>&1)"
    local changed='de antes da limpeza 2 para a do quadro atual .*cobertura do fim do quadro: 144 de 144 pontos, 16 valores'
    local measured='cobertura do fim do quadro: [0-9]* de 144 pontos'
    case "$second" in
      full*) check "segunda cena na tela toda ($second): vale a profundidade dela, e a validation layer não reclamou" 'grep -q "dynamic_clear: 150 quadros" <<<"$oute" && grep -qE "$changed" "$te/log.txt" && ! grep -qE "VUID|Validation Error" <<<"$oute"' ;;
      *) check "segunda cena que não esconde a primeira ($second): medida, e vale a da cena" 'grep -q "dynamic_clear: 150 quadros" <<<"$oute" && grep -qE "$measured" "$te/log.txt" && ! grep -q "para a do quadro atual" "$te/log.txt" && ! grep -qE "VUID|Validation Error" <<<"$oute"' ;;
    esac
  done
  # Um app que destrói a instância Vulkan e cria outra no mesmo processo (o Roblox, ao entrar numa experiência) ganha outro nome de layer, e o app
  # de controle passa a escrever noutro canal. A layer tem de o seguir: sem isso, nada do que se muda no painel chega aos efeitos dali em diante.
  local tv outv; tv="$(mktemp -d)"
  LINUX_RESHADE_STATE_DIR="$tv" "$ROOT/target/release/lrctl" on >/dev/null
  outv="$(DYN_SESSIONS=2 DYN_PLAN_TEMPLATE="$ROOT/build/bundles/DepthView-{W}x{H}" LINUX_RESHADE=1 LINUX_RESHADE_DEPTH=1 LINUX_RESHADE_STATE_DIR="$tv" LINUX_RESHADE_LOG="$tv/log.txt" VK_LOADER_LAYERS_ENABLE='*validation*' timeout 120 "$ROOT/target/release/examples/dynamic_clear" 2>&1)"
  check "instância Vulkan recriada no mesmo processo: o plano da segunda chega" '[ "$(grep -c "dynamic_clear: 150 quadros" <<<"$outv")" = 2 ] && [ "$(grep -c "canal próprio aberto" "$tv/log.txt")" = 2 ] && grep -q "cadeia de 2 etapa(s) criada" "$tv/log.txt" && ! grep -qE "VUID|Validation Error" <<<"$outv"'
  [ "$ok" = 1 ] && say "smoke (renderização dinâmica): passou" || { warn "smoke (renderização dinâmica): falhou ($tmp)"; echo "$out" | head -10; exit 1; }
}

# Teste do resize durante a criação da cadeia: um app headless recria o swapchain (com
# `oldSwapchain`) enquanto a thread `lr-build` ainda cria a cadeia do antigo — o cenário do
# segfault na RTX 3060. O atraso de teste (`LINUX_RESHADE_TEST_BUILD_DELAY_MS`) segura a
# criação para a recriação cair no meio dela em toda volta; a conferência é a ordem no log:
# nenhuma recriação pode aposentar um swapchain cuja criação ainda não terminou.
cmd_smoke_resize() {
  say "smoke (resize durante a criação): recria o swapchain com a cadeia do antigo ainda sendo criada"
  cmd_install
  cmd_build -p linux-reshade-control
  cargo build --release -p linux-reshade-layer --example resize_during_build >/dev/null 2>&1 || { warn "não compilei o exemplo"; exit 1; }
  prepare_smoke_bundle
  local lrctl="$ROOT/target/release/lrctl" tmp out; tmp="$(mktemp -d)"
  export LINUX_RESHADE_STATE_DIR="$tmp/state"
  trap smoke_cleanup EXIT
  "$lrctl" off >/dev/null; "$lrctl" use none >/dev/null; "$lrctl" on >/dev/null
  out="$(LINUX_RESHADE=1 LINUX_RESHADE_BUNDLE="$ROOT/build/bundles/Sepia-{W}x{H}" LINUX_RESHADE_TEST_BUILD_DELAY_MS=250 \
    LINUX_RESHADE_LOG="$tmp/log.txt" VK_LOADER_LAYERS_ENABLE='*validation*' RESIZE_ITERS=20 \
    timeout 120 "$ROOT/target/release/examples/resize_during_build" 2>&1)" || { warn "smoke (resize): o app falhou"; echo "$out" | head -10; exit 1; }
  "$lrctl" off >/dev/null
  local ok=1
  check() { if eval "$2"; then printf '  ok     %s\n' "$1"; else printf '  FALHOU %s\n' "$1"; ok=0; fi; }
  check "o app terminou as recriações" 'grep -q "resize_during_build: 20 recriações" <<<"$out"'
  check "a validation layer não reclamou de nada" '! grep -qE "VUID|Validation Error" <<<"$out"'
  check "a cadeia foi criada e instalada" 'grep -q "efeito criado" "$tmp/log.txt"'
  # A ordem no log: uma criação começada e não terminada não pode ser aposentada por um resize.
  local overlap
  overlap="$(awk '
    /criação da cadeia iniciada/ { if (match($0, /swapchain=0x[0-9a-f]+/)) building[substr($0, RSTART + 10, RLENGTH - 10)] = 1 }
    /criação da cadeia terminou/ { if (match($0, /swapchain=0x[0-9a-f]+/)) delete building[substr($0, RSTART + 10, RLENGTH - 10)] }
    /vkCreateSwapchainKHR pedido:/ { if (match($0, /antigo=0x[0-9a-f]+/)) { old = substr($0, RSTART + 7, RLENGTH - 7); if (old in building) n++ } }
    END { print n + 0 }' "$tmp/log.txt")"
  printf '  recriações com a criação do antigo em andamento: %s\n' "$overlap"
  check "nenhum resize aposentou swapchain com criação em andamento" '[ "$overlap" = 0 ]'
  [ "$ok" = 1 ] && say "smoke (resize durante a criação): passou" || { warn "smoke (resize durante a criação): falhou ($tmp)"; exit 1; }
}

# Garante um daemon desta build: o `lrctl daemon-ensure` compara o carimbo do executável que o daemon em execução publicou na trava
# com o do `target/release/lrctl` e troca o que sobrou de outra build (inclusive o de um AppImage antigo, que mora noutro caminho).
ensure_daemon() {
  mkdir -p "$(dirname "$LOG_FILE")"
  "$ROOT/target/release/lrctl" daemon-ensure
}

# O app de controle residente: atalho global e vigia (compila os efeitos e aplica o preset dos jogos abertos).
cmd_daemon() {
  cmd_build -p linux-reshade-control >/dev/null
  "$ROOT/target/release/lrctl" daemon-stop >/dev/null
  exec "$ROOT/target/release/lrctl" daemon
}

# Abre a interface gráfica (compila se preciso). Se o daemon não está rodando, sobe um em segundo plano: sem ele o
# preset não é aplicado nos jogos (o painel só edita os arquivos).
cmd_panel() {
  cmd_build -p linux-reshade-gui -p linux-reshade-control >/dev/null
  ensure_daemon
  exec "$ROOT/target/release/lrpanel" "$@"
}

# Teste de ponta a ponta da interface: um vkcube de verdade com a layer, o vigia, e a interface escolhendo o
# Sépia e mantendo a janela aberta. O script confere, de fora, que o jogo ficou "pronto" e que o efeito foi construído.
# Roteiro da interface: abre a página "Adicionar efeito", os filtros, escolhe pasta, digita, volta e reabre, e falha se algo
# some ou se o GTK emite aviso/erro. Abre a janela do painel por alguns segundos.
cmd_ui_smoke() {
  cmd_build -p linux-reshade-gui
  timeout 90 "$ROOT/target/release/lrpanel" --smoke-popovers
  # A troca de idioma pelas Configurações (o clique de verdade): uma janela principal e uma de Configurações, tudo no idioma novo.
  LR_LANG=en timeout 90 "$ROOT/target/release/lrpanel" --switch-language pt_BR 2>&1 | grep -E "^lrpanel(:| switch-language)" | grep -v "jogos:" | tee -a /dev/stderr | grep -q "switch-language: ok"
}

cmd_panel_smoke() {
  say "smoke (interface): abre um vkcube e a janela do lrpanel por ~10 s; evite mexer em janelas até terminar"
  cmd_install
  cmd_build -p linux-reshade-control -p linux-reshade-gui
  local lrctl="$ROOT/target/release/lrctl" panel="$ROOT/target/release/lrpanel" cache; cache="$(mktemp -d)"
  smoke_isolate "$cache"
  SMOKE_PIDS=()
  trap smoke_auto_cleanup EXIT
  "$lrctl" off >/dev/null; "$lrctl" use none >/dev/null
  : >"$LOG_FILE"
  "$lrctl" watch >"$cache/watch.log" 2>&1 &
  SMOKE_PIDS+=($!)
  env -u LINUX_RESHADE_BUNDLE "$ENABLE_VAR=1" LINUX_RESHADE_LOG="$LOG_FILE" timeout 60 vkcube --wsi wayland --width 500 --height 500 --c 2400 >/dev/null 2>&1 &
  SMOKE_PIDS+=($!)

  local ok=1
  check() { if eval "$2"; then printf '  ok     %s\n' "$1"; else printf '  FALHOU %s\n' "$1"; ok=0; fi; }
  wait_for() { for _ in $(seq 1 100); do eval "$1" && return 0; sleep 0.1; done; return 1; }

  wait_for '"$lrctl" layers | grep -q 500x500' || true
  # 1. a interface, aberta por 7 s com o Sépia adicionado ao preset do jogo aberto (vkcube), e uma captura de tela
  "$panel" --effect Sepia --screenshot "$cache/painel.png" --hold 7000 >"$cache/panel.log" 2>&1 &
  local panel_pid=$!
  check "a interface adicionou o efeito ao preset do jogo (visível ao lrctl)" 'wait_for '"'"'"$lrctl" preset show --game vkcube | grep -q "\[x\] Sepia"'"'"
  check "o jogo ficou pronto para o efeito" 'wait_for '"'"'"$lrctl" layers | grep -q pronto'"'"
  "$lrctl" on >/dev/null; sleep 1.2; "$lrctl" off >/dev/null
  check "o efeito foi construído no jogo" 'grep -q "efeito criado" "$LOG_FILE"'
  wait "$panel_pid" || true
  check "a captura da janela foi gravada" '[ -s "$cache/painel.png" ]'
  check "a interface deixou o preset como estava" '! "$lrctl" preset show --game vkcube | grep -q "Sepia"'

  # 1b. no uso normal ninguém segura a interface além do programa: ela precisa continuar viva (botões e atualização)
  check "a interface continua viva sozinha (uso normal)" '"$panel" --keepalive-check >"$cache/keepalive.log" 2>&1'

  # 2. a interface acionada como um usuário (lista, slider, restaurar, interruptor)
  check "o teste de fumaça da interface" '"$panel" --smoke Sepia >"$cache/smoke.log" 2>&1'
  [ -s "$cache/smoke.log" ] && sed 's/^/        /' "$cache/smoke.log"
  printf '  captura: %s\n' "$cache/painel.png"
  [ "$ok" = 1 ] && say "smoke (interface): passou" || { warn "smoke (interface): falhou (logs em $cache)"; exit 1; }
}

# Mesmo teste, mas dentro do container soldier da Steam (pressure-vessel).
cmd_smoke_steam() {
  [ -x "$STEAM_SOLDIER" ] || { warn "não achei $STEAM_SOLDIER (Steam Linux Runtime soldier instalado?)"; exit 1; }
  smoke_with "container soldier" 1 60 "$STEAM_SOLDIER" -- vkcube-wayland --width 500 --height 500
}

# Teste interativo do atalho global: o vkcube roda, o lrctl daemon escuta, e você aperta o atalho.
# Não faz parte do smoke porque depende de uma pessoa (e, na primeira vez, do diálogo do GNOME).
cmd_hotkey() {
  cmd_install
  cmd_build -p linux-reshade-control
  local lrctl="$ROOT/target/release/lrctl" daemon_log="${LOG_FILE%.log}-daemon.log"
  "$lrctl" off >/dev/null
  : >"$LOG_FILE"; : >"$daemon_log"
  "$lrctl" daemon >"$daemon_log" 2>&1 &
  local daemon=$!
  env "$ENABLE_VAR=1" LINUX_RESHADE_LOG="$LOG_FILE" timeout 90 vkcube --c 5400 >/dev/null 2>&1 &
  local cube=$!
  # aspas duplas: expande já, porque as variáveis locais não existem mais quando o trap roda
  trap "kill $daemon $cube 2>/dev/null || true" EXIT
  for _ in $(seq 1 100); do grep -q "atalho" "$daemon_log" && break; sleep 0.2; done
  cat "$daemon_log"
  say "aperte o atalho acima (aceite o diálogo do GNOME se aparecer); aguardando até 60 s"
  for _ in $(seq 1 120); do grep -q "efeitos LIGADOS" "$LOG_FILE" && break; sleep 0.5; done
  if grep -q "efeitos LIGADOS" "$LOG_FILE"; then
    say "ligado pelo atalho. Aperte de novo para desligar (aguardando até 30 s)"
    for _ in $(seq 1 60); do grep -q "efeitos DESLIGADOS" "$LOG_FILE" && break; sleep 0.5; done
  fi
  echo "--- daemon"; cat "$daemon_log"; echo "--- layer"; grep -E "efeitos|estado" "$LOG_FILE"
  grep -q "efeitos LIGADOS" "$LOG_FILE" && grep -q "efeitos DESLIGADOS" "$LOG_FILE" \
    && say "hotkey: passou" || { warn "hotkey: não viu o ciclo ligar/desligar"; exit 1; }
}

# Ferramenta fx2spv (C++): compila efeitos .fx para bundles. Usa git e g++ (sem cmake).
cmd_fx_tool() { "$ROOT/tools/fx2spv/build.sh"; }
# Imprime a linha para as opções de lançamento do Steam (Propriedades > Geral > Opções de lançamento).
# Sem argumento: só a layer ligada e o log (sonda: descobre a API e a resolução, sem alterar o jogo).
# Com um diretório de bundle: o efeito fica disponível (ligue/desligue com Ctrl+Shift+F10).
cmd_game_options() {
  local line="$ENABLE_VAR=1 LINUX_RESHADE_LOG=\"$LOG_FILE\""
  [ $# -gt 0 ] && line="$line LINUX_RESHADE_BUNDLE=\"$(realpath "$1")\""
  echo "$line %command%"
}

# Compila um efeito para uma resolução: fx-compile <Efeito|arquivo.fx> <largura> <altura>. Imprime o bundle.
cmd_fx_compile() { "$ROOT/tools/fx2spv/compile.sh" "$@"; }
# Compila efeitos de exemplo (próprios e da comunidade) e valida os módulos SPIR-V.
cmd_fx_test() { "$ROOT/tools/fx2spv/test.sh" "$@"; }

# Levantamento: compila todos os efeitos de uma pasta e os executa na GPU de software (ver tools/fx2spv/survey.sh).
cmd_fx_survey() { "$ROOT/tools/fx2spv/survey.sh" "$@"; }

# Falhas da GPU (Xid da NVIDIA, que derrubam o jogo) com o que a layer registrou nos segundos antes de cada uma.
# Uso: xid [minutos=60] [log=/tmp/linux-reshade-flatpak.log]
# Vigia os Xid da NVIDIA ao vivo (vários jogos abertos de uma vez): a cada um, grava o jogo (pelo pid), os ajustes de profundidade que valiam
# (`lrctl depth policy`), o último estado que a layer dele publicou (profundidade, técnicas) e o fim do log da layer. Ctrl+C sai.
# Uso: scripts/dev.sh xid-watch [arquivo-de-log-da-layer]   (padrão: $LINUX_RESHADE_LOG ou /tmp/lr.log)
cmd_xid_watch() {
  local log="${1:-${LINUX_RESHADE_LOG:-/tmp/lr.log}}" out="${XDG_STATE_HOME:-$HOME/.local/state}/linux-reshade/xid-watch.log"
  local shm="/dev/shm/linux-reshade-$(id -u)"
  mkdir -p "$(dirname "$out")"
  say "vigiando Xid (Ctrl+C sai); relatório em $out; log da layer: $log"
  journalctl -k -f -n0 --no-pager 2>/dev/null | while IFS= read -r line; do
    case "$line" in *"NVRM: Xid"*) ;; *) continue ;; esac
    local pid name; pid="$(sed -n 's/.*pid=\([0-9]*\),.*/\1/p' <<<"$line")"; name="$(sed -n 's/.*name=\([^,]*\),.*/\1/p' <<<"$line")"
    {
      printf '\n==== %s  Xid  jogo=%s pid=%s\n%s\n' "$(date +%T)" "$name" "$pid" "$(cut -c1-220 <<<"$line")"
      local f
      for f in "$shm"/depth-policy-layer-"$pid"-* ; do [ -f "$f" ] && printf 'política da profundidade: %s\n' "$(tr '\n' ' ' <"$f")"; done
      for f in "$shm"/layer-"$pid"-* ; do
        [ -f "$f" ] || continue
        printf 'último estado publicado pela layer:\n'
        strings -n 4 "$f" | grep -E "^(depth=|technique=|swapchain=|depthpasses=)" | cut -c1-230 | head -14 | sed 's/^/    /'
      done
      [ -f "$log" ] && { printf 'fim do log da layer (pid %s):\n' "$pid"; grep "pid=$pid " "$log" | grep -vE "vkQueuePresentKHR #|uniform sem fonte|bundle carregado" | cut -c1-230 | tail -14 | sed 's/^/    /'; }
      # Jogos Flatpak (Sober) rodam num espaço de pids próprio: a layer deles escreve noutro log e se identifica com outro pid.
      local flat=/tmp/linux-reshade-flatpak.log
      [ -f "$flat" ] && [ "$flat" != "$log" ] && { printf 'fim do log da layer Flatpak (pid de dentro da caixa, pode ser outro jogo):\n'; grep -vE "vkQueuePresentKHR #|uniform sem fonte|bundle carregado|passes da profundidade" "$flat" | cut -c1-230 | tail -10 | sed 's/^/    /'; }
    } | tee -a "$out"
  done
}

cmd_xid() {
  local minutes="${1:-60}" log="${2:-/tmp/linux-reshade-flatpak.log}"
  journalctl -k --since "-${minutes}min" --no-pager 2>/dev/null | grep -E "NVRM: Xid" | while IFS= read -r line; do
    printf '%s\n' "$line" | cut -c1-200
    local stamp; stamp="$(printf '%s' "$line" | grep -oE '[0-9]{2}:[0-9]{2}:[0-9]{2}' | head -1)"
    [ -n "$stamp" ] && [ -f "$log" ] || continue
    local hhmm="${stamp%:*}" sec="${stamp##*:}"
    # as linhas do log da layer com a mesma hora e minuto (e as do minuto anterior), sem as repetitivas
    local prev; prev="$(date -d "$(date +%F) $stamp 1 minute ago" +%H:%M 2>/dev/null || true)"
    grep -E "pid=[0-9]+ ($hhmm|$prev):" "$log" | grep -vE "passes da prof|pipelines com|vkQueuePresent|bundle carregado" | tail -12 | cut -c1-220 | sed 's/^/    layer: /'
  done
}

# Regenera os bundles de referência (golden) usados pelos testes, a partir dos .fx de origem.
cmd_fx_golden() {
  [ -x "$ROOT/build/fx2spv/fx2spv" ] || cmd_fx_tool
  local fx="$ROOT/build/fx2spv/fx2spv"
  "$fx" --width 500 --height 500 -o "$ROOT/crates/fx-bundle/tests/data/Sepia" "$ROOT/effects/Sepia.fx"
  for name in Sepia; do
    "$fx" --width 8 --height 4 -o "$ROOT/crates/postfx/tests/data/$name" "$ROOT/effects/$name.fx"
  done
  for name in Invert TwoPass Timer Mip Tex Depth Compute Volume ShareProducer ShareConsumer Ipc Ipc2 Discard; do
    "$fx" --width 8 --height 4 -o "$ROOT/crates/postfx/tests/data/$name" "$ROOT/crates/postfx/tests/fx/$name.fx"
  done
}

# Extensão do GNOME Shell que posiciona o vkcube (no Wayland o cliente não escolhe a posição).
PLACEMENT_UUID="vkcube-placement@linux-reshade.dev"
PLACEMENT_DIR="$DATA_HOME/gnome-shell/extensions/$PLACEMENT_UUID"

cmd_placement() {
  case "${1:-}" in
    install)
      mkdir -p "$(dirname "$PLACEMENT_DIR")"
      ln -sfn "$ROOT/dev/gnome-placement" "$PLACEMENT_DIR"
      # Não ativa sozinho: é código dentro do compositor e já derrubou a sessão uma vez (2026-10-09).
      warn "extensão instalada, mas DESATIVADA. No Wayland ela só carrega após sair e entrar na sessão."
      warn "para ativar (por sua conta e risco): gnome-extensions enable $PLACEMENT_UUID" ;;
    uninstall)
      gnome-extensions disable "$PLACEMENT_UUID" 2>/dev/null || true
      rm -f "$PLACEMENT_DIR"; say "extensão removida" ;;
    *) echo "uso: $0 placement <install|uninstall>" >&2; exit 2 ;;
  esac
}

cmd_logs() { tail -n "${1:-50}" -f "$LOG_FILE"; }

# Os roteiros de teste conferem textos em português (do `lrctl layers` etc.): o idioma deles é fixo, seja qual for o da pessoa.
case "${1:-}" in smoke*|panel-smoke|ui-smoke|xid|placement) export LR_LANG="${LR_LANG:-pt_BR}" ;; esac
case "${1:-}" in
  setup)     shift; cmd_setup "$@" ;;
  doctor)    cmd_doctor ;;
  build)     shift; cmd_build "$@" ;;
  install)   cmd_install ;;
  uninstall) cmd_uninstall ;;
  run)       shift; cmd_run "$@" ;;
  smoke)     cmd_smoke ;;
  validate)  cmd_validate ;;
  smoke-steam) cmd_smoke_steam ;;
  smoke-auto) cmd_smoke_auto ;;
  smoke-layer) cmd_smoke_layer ;;
  smoke-preset) cmd_smoke_preset ;;
  smoke-depth) cmd_smoke_depth ;;
  smoke-depth-effect) cmd_smoke_depth_effect ;;
  smoke-compute) cmd_smoke_compute ;;
  smoke-dynamic) cmd_smoke_dynamic ;;
  smoke-resize) cmd_smoke_resize ;;
  flatpak-layer) shift; cmd_flatpak_layer "$@" ;;
  daemon)    cmd_daemon ;;
  panel)     shift; cmd_panel "$@" ;;
  panel-smoke) cmd_panel_smoke ;;
  ui-smoke)  cmd_ui_smoke ;;
  hotkey)    cmd_hotkey ;;
  fx-tool)   cmd_fx_tool ;;
  game-options) shift; cmd_game_options "$@" ;;
  fx-compile) shift; cmd_fx_compile "$@" ;;
  fx-test)   shift; cmd_fx_test "$@" ;;
  fx-survey) shift; cmd_fx_survey "$@" ;;
  fx-golden) cmd_fx_golden ;;
  xid)       shift; cmd_xid "$@" ;;
  xid-watch) shift; cmd_xid_watch "$@" ;;
  placement) shift; cmd_placement "$@" ;;
  logs)      shift; cmd_logs "$@" ;;
  *) echo "uso: $0 <setup|doctor|build|install|uninstall|run|smoke|validate|smoke-steam|smoke-auto|smoke-layer|smoke-preset|smoke-depth|smoke-depth-effect|daemon|panel|panel-smoke|ui-smoke|hotkey|game-options|fx-tool|fx-compile|fx-test|fx-survey|fx-golden|xid|xid-watch|placement|logs>" >&2; exit 2 ;;
esac
