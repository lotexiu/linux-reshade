#!/usr/bin/env bash
# Teste do `dev.sh doctor` sem tocar na máquina: HOME/XDG falsos, manifesto apontando para um
# ELF64 qualquer (/bin/true) e conferência das linhas de limite (32 bits/musl) e do manifesto.
# Uso: scripts/test-doctor.sh
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT
mkdir -p "$TMP/data/vulkan/implicit_layer.d" "$TMP/home" "$TMP/state"
cat >"$TMP/data/vulkan/implicit_layer.d/VK_LAYER_LOTEXIU_linux_reshade.json" <<JSON
{ "layer": { "library_path": "/bin/true" } }
JSON
out="$(HOME="$TMP/home" XDG_DATA_HOME="$TMP/data" XDG_STATE_HOME="$TMP/state" \
  LINUX_RESHADE_LOG="$TMP/state/layer.log" "$ROOT/scripts/dev.sh" doctor 2>&1)"
printf '%s\n' "$out"
grep -q "jogo 32 bits, ARM64 ou musl roda sem efeito e sem erro" <<<"$out"
grep -q "manifesto:   instalado, layer em /bin/true" <<<"$out"
grep -q "ELF64" <<<"$out"
echo "test-doctor: ok"
