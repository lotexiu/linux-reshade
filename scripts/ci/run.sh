#!/usr/bin/env bash
# O que a CI roda em cada distro (e o que dá para rodar localmente para reproduzir):
#   1. lavapipe presente e selecionado (sem ele, falha — teste de GPU vazio é proibido);
#   2. fx2spv compilado das dependências fixadas;
#   3. suíte completa, com contagem de passed e falha se algum teste foi ignorado por
#      falta de dispositivo de software;
#   4. manifesto da layer: instala (enable/disable), confere e remove, num HOME falso;
#   5. gate de glibc da layer (<= 2.34; aviso acima de 2.31) e relatório dos binários;
#   6. testes dos scripts (doctor, ferramentas do AppImage).
# Uso: scripts/ci/run.sh [--sem-gui]   (--sem-gui pula o painel, para distros sem GTK novo)
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
cd "$ROOT"
export PATH="$HOME/.cargo/bin:$PATH"
say() { printf '\033[1;36m==> ci:\033[0m %s\n' "$*"; }
SEM_GUI=0; [ "${1:-}" = "--sem-gui" ] && SEM_GUI=1

say "lavapipe"
# Acha o ICD do lavapipe (o nome muda por distro) e fixa nele: nenhum outro driver entra.
LVP_ICD=""
# VK_ICD_FILENAMES já apontando para um lavapipe (ex.: ambiente local de teste) vale primeiro.
case "${VK_ICD_FILENAMES:-}" in *lvp*|*swrast*) [ -f "$VK_ICD_FILENAMES" ] && LVP_ICD="$VK_ICD_FILENAMES" ;; esac
for f in /usr/share/vulkan/icd.d/lvp_icd*.json /usr/share/vulkan/icd.d/*lvp*.json \
         /usr/share/vulkan/icd.d/*swrast*.json; do
  [ -n "$LVP_ICD" ] && break
  [ -f "$f" ] && { LVP_ICD="$f"; break; }
done
[ -n "$LVP_ICD" ] || { echo "ci: nenhum ICD lavapipe em /usr/share/vulkan/icd.d (instale mesa-vulkan-drivers/vulkan-swrast)" >&2; exit 1; }
export VK_ICD_FILENAMES="$LVP_ICD" VK_DRIVER_FILES="$LVP_ICD"
if command -v vulkaninfo >/dev/null; then
  vulkaninfo --summary 2>/dev/null | grep -iE "deviceName|driverName" | head -n 4 || true
  vulkaninfo --summary 2>/dev/null | grep -qiE "llvmpipe|lavapipe" || {
    echo "ci: vulkaninfo não mostra llvmpipe/lavapipe com $LVP_ICD" >&2; exit 1; }
fi
echo "ci: lavapipe via $LVP_ICD"

say "fx2spv (dependências fixadas)"
tools/fx2spv/build.sh

say "suíte"
LOG="$(mktemp)"; trap 'rm -f "$LOG"' EXIT
if [ "$SEM_GUI" -eq 1 ]; then
  cargo test --workspace --exclude linux-reshade-gui --locked 2>&1 | tee "$LOG"
else
  cargo test --workspace --locked 2>&1 | tee "$LOG"
fi
passed="$(grep -oE '[0-9]+ passed' "$LOG" | awk '{s+=$1} END {print s+0}')"
ignored="$(grep -oE '[0-9]+ ignored' "$LOG" | awk '{s+=$1} END {print s+0}')"
echo "ci: $passed passed, $ignored ignored"
if grep -q "teste ignorado" "$LOG"; then
  echo "ci: teste de GPU ignorado por falta de dispositivo — lavapipe não foi usado de verdade" >&2
  grep "teste ignorado" "$LOG" >&2; exit 1
fi
[ "$passed" -gt 0 ] || { echo "ci: nenhum teste passou?" >&2; exit 1; }

say "build de release (layer, lrctl, painel)"
if [ "$SEM_GUI" -eq 1 ]; then
  cargo build --release --locked -p linux-reshade-layer -p linux-reshade-control
else
  cargo build --release --locked -p linux-reshade-layer -p linux-reshade-control -p linux-reshade-gui
fi

say "manifesto enable/disable num HOME falso"
TMP="$(mktemp -d)"; trap 'rm -rf "$TMP" "$LOG"' EXIT
mkdir -p "$TMP/home" "$TMP/data" "$TMP/state"
env HOME="$TMP/home" XDG_DATA_HOME="$TMP/data" XDG_STATE_HOME="$TMP/state" \
  LINUX_RESHADE_LAYER_LIB="$ROOT/target/release/liblinux_reshade_layer.so" \
  target/release/lrctl setup
MANIFEST="$TMP/data/vulkan/implicit_layer.d/VK_LAYER_LOTEXIU_linux_reshade.json"
[ -f "$MANIFEST" ] || { echo "ci: manifesto não foi criado" >&2; exit 1; }
grep -q '"enable_environment": { "LINUX_RESHADE": "1" }' "$MANIFEST"
grep -q '"disable_environment": { "LINUX_RESHADE_DISABLE": "1" }' "$MANIFEST"
[ -f "$TMP/data/linux-reshade/lib/liblinux_reshade_layer.so" ]
env HOME="$TMP/home" XDG_DATA_HOME="$TMP/data" XDG_STATE_HOME="$TMP/state" \
  LINUX_RESHADE_LAYER_LIB="$ROOT/target/release/liblinux_reshade_layer.so" \
  target/release/lrctl setup --remove
[ ! -e "$MANIFEST" ] || { echo "ci: setup --remove não tirou o manifesto" >&2; exit 1; }
echo "ci: manifesto instala com enable/disable e remove limpo"

say "gate de glibc"
scripts/check-glibc.sh "${LINUX_RESHADE_LAYER_GLIBC_MAX:-2.34}" target/release/liblinux_reshade_layer.so
scripts/check-glibc.sh 2.31 target/release/liblinux_reshade_layer.so 2>/dev/null ||
  echo "ci: aviso: layer acima de GLIBC_2.31 (pode não carregar no sniper/Steam Deck)"
scripts/check-glibc.sh --report target/release/lrctl build/fx2spv/fx2spv

say "testes dos scripts"
scripts/test-doctor.sh >/dev/null && echo "ci: test-doctor ok"
scripts/test-appimage-tools.sh
say "tudo verde ($passed testes)"
