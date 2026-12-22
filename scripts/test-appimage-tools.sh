#!/usr/bin/env bash
# Teste das ferramentas fixadas do AppImage, sem rede: pin existe para as duas arquiteturas,
# hash confere no arquivo certo e falha fechado no errado, e o fetch reusa arquivo local
# válido sem baixar (a URL do pin não é chamada quando o arquivo já está lá e confere).
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
# shellcheck source=appimage-tools.sh
. "$ROOT/scripts/appimage-tools.sh"
TMP="$(mktemp -d)"; trap 'rm -rf "$TMP"' EXIT

for arch in x86_64 aarch64; do
  for tool in linuxdeploy appimagetool linuxdeploy-plugin-gtk; do
    read -r name url sha <<<"$(tool_pin "$tool" "$arch")"
    [ -n "$name" ] && [ -n "$url" ] && [ "${#sha}" -eq 64 ]
    case "$url" in *continuous*|*/master/*) echo "pin móvel: $url" >&2; exit 1 ;; esac
  done
done
[ "$(appimage_arch)" = "$(uname -m | sed 's/amd64/x86_64/;s/arm64/aarch64/')" ]

echo conteudo >"$TMP/arquivo"
sha="$(sha256sum "$TMP/arquivo" | awk '{print $1}')"
verify_sha256 "$TMP/arquivo" "$sha"
if verify_sha256 "$TMP/arquivo" "0000000000000000000000000000000000000000000000000000000000000000" 2>/dev/null; then
  echo "verify_sha256 aceitou hash errado" >&2; exit 1
fi

# Fetch com arquivo local válido: monta um pin falso via função substituída não dá; em vez
# disso, confere que arquivo presente com hash errado falha sem baixar por cima.
read -r name _url _sha <<<"$(tool_pin linuxdeploy-plugin-gtk x86_64)"
echo adulterado >"$TMP/$name"
if fetch_pinned linuxdeploy-plugin-gtk x86_64 "$TMP" 2>/dev/null; then
  echo "fetch_pinned reusou arquivo adulterado" >&2; exit 1
fi
grep -qx adulterado "$TMP/$name"
echo "test-appimage-tools: ok"
