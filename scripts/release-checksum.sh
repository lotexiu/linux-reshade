#!/usr/bin/env bash
# Gera (ou confere) o <artefato>.sha256 de um artefato de release, no formato do
# `sha256sum -c` rodado na pasta do artefato. Uso:
#   scripts/release-checksum.sh <artefato>          gera <artefato>.sha256
#   scripts/release-checksum.sh --check <artefato>  confere o .sha256 existente
set -euo pipefail
check=0
[ "${1:-}" = "--check" ] && { check=1; shift; }
[ $# -eq 1 ] && [ -f "$1" ] || { echo "uso: $0 [--check] <artefato>" >&2; exit 2; }
dir="$(cd "$(dirname "$1")" && pwd)"; base="$(basename "$1")"
if [ "$check" -eq 1 ]; then
  (cd "$dir" && sha256sum -c "$base.sha256")
else
  (cd "$dir" && sha256sum "$base" >"$base.sha256")
  echo "pronto: $dir/$base.sha256"
fi
