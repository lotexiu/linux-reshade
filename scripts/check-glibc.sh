#!/usr/bin/env bash
# Confere o teto de glibc (e de libstdc++) dos artefatos de release.
#
# Uso: scripts/check-glibc.sh <teto-glibc> <arquivo...>
#      scripts/check-glibc.sh --report <arquivo...>   (só mostra os máximos, sem falhar)
#
# Um binário só abre numa distro com glibc >= o maior símbolo GLIBC_x.y que ele importa:
# montar o AppImage numa distro nova e rodar numa velha falha com "version `GLIBC_2.xx' not
# found", sem abrir. Este script lê os símbolos importados (objdump -T, ou readelf) e falha
# se algum arquivo passar do teto declarado, para a quebra aparecer no build, não no usuário.
# GLIBCXX/CXXABI (fx2spv) são só relatados: o teto deles é decisão à parte.
set -euo pipefail

usage() { echo "uso: $0 <teto-glibc|--report> <arquivo...>" >&2; exit 2; }
[ $# -ge 2 ] || usage
CEILING="$1"; shift
if [ "$CEILING" != "--report" ]; then
  case "$CEILING" in [0-9]*.[0-9]*) ;; *) usage ;; esac
fi

# symbols <prefixo> <arquivo>: versões importadas, uma por linha (ex.: 2.34)
symbols() {
  if command -v objdump >/dev/null 2>&1; then
    objdump -T "$2" 2>/dev/null | grep -o "$1[0-9][0-9.]*" | sed "s/^$1//" || true
  elif command -v readelf >/dev/null 2>&1; then
    readelf --dyn-syms -W "$2" 2>/dev/null | grep -o "$1[0-9][0-9.]*" | sed "s/^$1//" || true
  else
    echo "check-glibc: nem objdump nem readelf no PATH (instale binutils)" >&2
    exit 2
  fi
}

# max_version: maior versão da entrada (ordenação por número, não por texto: 2.9 < 2.34)
max_version() { sort -t. -k1,1n -k2,2n -k3,3n | tail -n 1; }

# above <versão> <teto>: verdadeiro se versão > teto
above() {
  [ "$(printf '%s\n%s\n' "$1" "$2" | max_version)" = "$1" ] && [ "$1" != "$2" ]
}

fail=0
for file in "$@"; do
  if [ ! -f "$file" ]; then
    echo "check-glibc: não achei $file" >&2
    fail=1
    continue
  fi
  glibc="$(symbols 'GLIBC_' "$file" | max_version)"
  glibcxx="$(symbols 'GLIBCXX_' "$file" | max_version)"
  printf '  %-40s glibc <= %s' "$(basename "$file")" "${glibc:-nenhum símbolo}"
  [ -n "$glibcxx" ] && printf '  libstdc++ <= %s' "$glibcxx"
  printf '\n'
  if [ "$CEILING" != "--report" ] && [ -n "$glibc" ] && above "$glibc" "$CEILING"; then
    echo "check-glibc: $file exige GLIBC_$glibc, acima do teto $CEILING (não abriria em distro com glibc $CEILING)" >&2
    fail=1
  fi
done
exit "$fail"
