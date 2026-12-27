#!/usr/bin/env bash
# Monta o AppImage do linux-reshade em dist/: o painel (lrpanel), a linha de comando (lrctl), a camada do Vulkan, o compilador de efeitos
# (fx2spv) e os efeitos que vêm com o programa. Usa o linuxdeploy (com o plugin do GTK) para juntar as bibliotecas e o appimagetool para
# empacotar; baixa os dois em dist/tools na primeira vez.
#
# Uso: scripts/appimage.sh [--appdir-only] [--strict]
#   --appdir-only  monta só a pasta AppDir, sem baixar nada nem empacotar (testar o AppRun)
#   --strict       conteúdo de release, o que pode ser redistribuído: os efeitos do projeto e o ReShade.fxh (CC0) do commit fixado
#                  (tools/fx2spv/deps.sh), com spirv-opt e spirv-val; se falta algo, falha. Sem --strict vão também os outros efeitos do
#                  reshade-shaders que estiverem em third_party/: vários têm licença que não deixa distribuir, então esse AppImage é só
#                  para uso próprio. A ausência é avisada e registrada no CONTEUDO.txt.
#
# LINUX_RESHADE_TREE=<pasta>: usa os programas já compilados daí (bin/, lib/ e share/doc/), em vez de compilar (scripts/package.sh).
# LINUX_RESHADE_APPIMAGE_TOOLS=<pasta>: onde guardar o linuxdeploy e o appimagetool (padrão: dist/tools).
# As ferramentas de empacotamento são fixadas por versão+sha256 (scripts/appimage-tools.sh) e a
# arquitetura vem da máquina. Os carimbos de tempo do AppDir são normalizados para
# SOURCE_DATE_EPOCH (padrão: data do commit HEAD) e a lista de conteúdo vai ordenada no
# CONTEUDO.txt; o .sha256 do artefato é gerado ao lado (scripts/release-checksum.sh).
# A distribuição que roda o AppImage precisa ter a glibc pelo menos tão nova quanto a da máquina que o montou.
# Os tetos são conferidos abaixo (scripts/check-glibc.sh): a layer falha acima de
# LINUX_RESHADE_LAYER_GLIBC_MAX (padrão 2.34, o runtime soldier da Steam) e avisa acima de 2.31
# (sniper/Steam Deck); os binários só falham se LINUX_RESHADE_GLIBC_MAX for declarado — sem ele,
# os máximos são impressos, para a decisão do piso ser consciente e não um acidente da máquina.
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"
# shellcheck disable=SC1091
[ -f "$HOME/.asdf/asdf.sh" ] && . "$HOME/.asdf/asdf.sh"
export PATH="$HOME/.cargo/bin:$PATH"
say() { printf '\033[1;36m==>\033[0m %s\n' "$*"; }
warn() { printf '\033[1;33m!!\033[0m %s\n' "$*" >&2; }

# shellcheck source=appimage-tools.sh
. "$ROOT/scripts/appimage-tools.sh"
ARCH="$(appimage_arch)"
STRICT=0; APPDIR_ONLY=0
for arg in "$@"; do
  case "$arg" in
    --strict) STRICT=1 ;;
    --appdir-only) APPDIR_ONLY=1 ;;
    *) echo "uso: $0 [--appdir-only] [--strict]" >&2; exit 2 ;;
  esac
done
VERSION="$(awk -F'"' '/^version/{print $2; exit}' Cargo.toml)"
DIST="$ROOT/dist"; APPDIR="$DIST/AppDir"; TOOLS="${LINUX_RESHADE_APPIMAGE_TOOLS:-$DIST/tools}"
TREE="${LINUX_RESHADE_TREE:-}"
mkdir -p "$TOOLS"

if [ -z "$TREE" ]; then
  say "compilando (release)"
  cargo build --release -p linux-reshade-control -p linux-reshade-gui -p linux-reshade-layer
  [ -x build/fx2spv/fx2spv ] || tools/fx2spv/build.sh
fi

say "AppDir"
rm -rf "$APPDIR"
mkdir -p "$APPDIR/usr/bin" "$APPDIR/usr/lib" "$APPDIR/usr/share/linux-reshade/effects" "$APPDIR/usr/share/applications" "$APPDIR/usr/share/icons/hicolor/scalable/apps"
if [ -n "$TREE" ]; then
  install -m755 "$TREE"/bin/lrpanel "$TREE"/bin/lrctl "$TREE"/bin/fx2spv "$APPDIR/usr/bin/"
  install -m755 "$TREE/lib/liblinux_reshade_layer.so" "$APPDIR/usr/lib/"
  mkdir -p "$APPDIR/usr/share/doc"; cp -r "$TREE"/share/doc/. "$APPDIR/usr/share/doc/"
else
  install -m755 target/release/lrpanel target/release/lrctl "$APPDIR/usr/bin/"
  install -m755 build/fx2spv/fx2spv "$APPDIR/usr/bin/fx2spv"
  install -m755 "target/release/liblinux_reshade_layer.so" "$APPDIR/usr/lib/"
fi
# Conteúdo que antes dependia da máquina: spirv-opt (otimização) e os reshade-shaders de
# third_party/ (fora do git). No modo --strict o spirv-opt e o ReShade.fxh do commit fixado são
# obrigatórios; fora dele, a ausência é avisada e anotada no CONTEUDO.txt.
CONTENT_NOTES=()
for tool in spirv-opt spirv-val; do
  if command -v "$tool" >/dev/null; then
    install -m755 "$(command -v "$tool")" "$APPDIR/usr/bin/"
    CONTENT_NOTES+=("$tool: presente ($("$tool" --version 2>/dev/null | head -n 1))")
  elif [ "$STRICT" -eq 1 ]; then
    echo "appimage --strict: falta $tool na máquina (instale spirv-tools)" >&2; exit 1
  else
    warn "sem $tool: este AppImage difere do de uma máquina com spirv-tools (use --strict para release)"
    CONTENT_NOTES+=("$tool: AUSENTE")
  fi
done
cp -r effects/. "$APPDIR/usr/share/linux-reshade/effects/"
# shellcheck source=../tools/fx2spv/deps.sh
. "$ROOT/tools/fx2spv/deps.sh"
# head_commit <pasta>: commit do checkout lendo .git/HEAD direto (sem rodar git num
# third_party que pode ter hooks de quem baixou).
head_commit() {
  local head; head="$(cat "$1/.git/HEAD" 2>/dev/null || true)"
  case "$head" in
    "ref: "*) cat "$1/.git/${head#ref: }" 2>/dev/null || true ;;
    *) printf '%s' "$head" ;;
  esac
}
if [ "$STRICT" -eq 1 ]; then
  src=third_party/reshade-shaders-slim; actual="$(head_commit "$src")"
  if [ "$actual" != "$SHADERS_SLIM_COMMIT" ] || ! grep -q 'SPDX-License-Identifier: CC0-1.0' "$src/Shaders/ReShade.fxh"; then
    echo "appimage --strict: preciso do ReShade.fxh (CC0) do reshade-shaders $SHADERS_SLIM_COMMIT em $src" >&2; exit 1
  fi
  mkdir -p "$APPDIR/usr/share/linux-reshade/$src/Shaders"
  install -m644 "$src/Shaders/ReShade.fxh" "$APPDIR/usr/share/linux-reshade/$src/Shaders/"
  CONTENT_NOTES+=("reshade-shaders-slim: só o ReShade.fxh ($actual)")
else
for branch in slim legacy; do
  src="third_party/reshade-shaders-$branch"
  pinned="$SHADERS_SLIM_COMMIT"; [ "$branch" = legacy ] && pinned="$SHADERS_LEGACY_COMMIT"
  if [ ! -d "$src/Shaders" ]; then
    warn "sem $src: AppImage sem os efeitos da comunidade"
    CONTENT_NOTES+=("reshade-shaders-$branch: AUSENTE")
    continue
  fi
  actual="$(head_commit "$src")"
  [ "$actual" = "$pinned" ] || warn "$src em ${actual:-commit desconhecido}, diferente do fixado $pinned"
  CONTENT_NOTES+=("reshade-shaders-$branch: ${actual:-desconhecido}")
  mkdir -p "$APPDIR/usr/share/linux-reshade/$src"
  for part in Shaders Textures; do [ -d "$src/$part" ] && cp -r "$src/$part" "$APPDIR/usr/share/linux-reshade/$src/"; done
done
fi
# Lista de conteúdo ordenada e determinística (sem o próprio arquivo na lista de hashes).
{
  echo "linux-reshade $VERSION $ARCH"
  printf '%s\n' "${CONTENT_NOTES[@]}"
  echo "linuxdeploy $LINUXDEPLOY_VERSION, appimagetool $APPIMAGETOOL_VERSION, plugin-gtk $LINUXDEPLOY_PLUGIN_GTK_COMMIT"
  (cd "$APPDIR" && find . -type f ! -name CONTEUDO.txt -print | LC_ALL=C sort)
} >"$APPDIR/usr/share/linux-reshade/CONTEUDO.txt"
install -m644 packaging/linux-reshade.desktop "$APPDIR/usr/share/applications/linux-reshade.desktop"
install -m644 packaging/linux-reshade.svg "$APPDIR/usr/share/icons/hicolor/scalable/apps/linux-reshade.svg"

say "tetos de glibc dos artefatos"
scripts/check-glibc.sh "${LINUX_RESHADE_LAYER_GLIBC_MAX:-2.34}" "$APPDIR/usr/lib/liblinux_reshade_layer.so"
scripts/check-glibc.sh 2.31 "$APPDIR/usr/lib/liblinux_reshade_layer.so" 2>/dev/null ||
  warn "a layer está acima de GLIBC_2.31: pode não carregar no runtime sniper/Steam Deck (compile numa distro mais velha para baixar o piso)"
if [ -n "${LINUX_RESHADE_GLIBC_MAX:-}" ]; then
  scripts/check-glibc.sh "$LINUX_RESHADE_GLIBC_MAX" "$APPDIR/usr/bin/lrpanel" "$APPDIR/usr/bin/lrctl" "$APPDIR/usr/bin/fx2spv"
else
  scripts/check-glibc.sh --report "$APPDIR/usr/bin/lrpanel" "$APPDIR/usr/bin/lrctl" "$APPDIR/usr/bin/fx2spv"
  say "sem LINUX_RESHADE_GLIBC_MAX: o AppImage só abre em distro com glibc >= os máximos acima"
fi

# Carimbos normalizados: mesmo conteúdo, mesmos tempos, em qualquer máquina.
SOURCE_DATE_EPOCH="${SOURCE_DATE_EPOCH:-$(git -C "$ROOT" log -1 --format=%ct 2>/dev/null || echo 0)}"
export SOURCE_DATE_EPOCH
find "$APPDIR" -exec touch -h -d "@$SOURCE_DATE_EPOCH" {} +

if [ "$APPDIR_ONLY" -eq 1 ]; then
  rm -f "$APPDIR/AppRun"; install -m755 packaging/AppRun "$APPDIR/AppRun"
  say "AppDir pronto em $APPDIR (sem as bibliotecas do GTK: usa as do sistema)"
  exit 0
fi

LINUXDEPLOY="$(fetch_pinned linuxdeploy "$ARCH" "$TOOLS")"
fetch_pinned linuxdeploy-plugin-gtk "$ARCH" "$TOOLS" >/dev/null
APPIMAGETOOL="$(fetch_pinned appimagetool "$ARCH" "$TOOLS")"

say "juntando as bibliotecas (linuxdeploy + GTK)"
export APPIMAGE_EXTRACT_AND_RUN=1 DEPLOY_GTK_VERSION=4 NO_STRIP=1 PATH="$TOOLS:$PATH"
"$LINUXDEPLOY" --appdir "$APPDIR" \
  --executable "$APPDIR/usr/bin/lrpanel" --executable "$APPDIR/usr/bin/lrctl" --executable "$APPDIR/usr/bin/fx2spv" \
  --library "$APPDIR/usr/lib/liblinux_reshade_layer.so" \
  --desktop-file "$APPDIR/usr/share/applications/linux-reshade.desktop" --icon-file packaging/linux-reshade.svg --plugin gtk

# Bibliotecas que o linuxdeploy deixa de fora por supor que todo sistema as tem, e que faltam numa instalação enxuta (um Arch sem outro
# programa GTK, por exemplo). Vão cada uma na sua pasta, e o AppRun só usa a que faltar: com a do sistema presente, vale a do sistema, que
# combina com o FreeType e o Fontconfig dele.
say "bibliotecas de reserva"
SPARE=(libharfbuzz.so.0 libfribidi.so.0 libgmp.so.10 libgpg-error.so.0 libcom_err.so.2)
for lib in "${SPARE[@]}"; do
  path="$(ldconfig -p | awk -v lib="$lib" '$1==lib && /x86-64|AArch64/{print $NF; exit}')"
  [ -n "$path" ] || { echo "appimage: não achei $lib nesta máquina" >&2; exit 1; }
  dir="$APPDIR/usr/lib/reserva/$lib"; mkdir -p "$dir"; cp -L "$path" "$dir/$lib"
  # As dependências dela que não são da glibc, não estão na lista e não vieram com o GTK.
  ldd "$path" | awk '$3 ~ /^\//{print $1, $3}' | while read -r dep file; do
    case " ${SPARE[*]} libc.so.6 libm.so.6 libdl.so.2 libpthread.so.0 libresolv.so.2 libstdc++.so.6 libgcc_s.so.1 libfreetype.so.6 libz.so.1 " in *" $dep "*) continue ;; esac
    [ -e "$APPDIR/usr/lib/$dep" ] || cp -L "$file" "$dir/$dep"
  done
  # O aviso de licença de quem as distribui (nos sistemas Debian e Ubuntu, onde o AppImage público é montado).
  if command -v dpkg-query >/dev/null; then
    package="$(dpkg-query -S "$(readlink -f "$path")" 2>/dev/null || dpkg-query -S "*/$(basename "$(readlink -f "$path")")")"; package="${package%%:*}"
    mkdir -p "$APPDIR/usr/share/doc/$package"; cp -L "/usr/share/doc/$package/copyright" "$APPDIR/usr/share/doc/$package/"
  fi
done

# O AppRun próprio (o do linuxdeploy só abre um executável).
rm -f "$APPDIR/AppRun"
install -m755 packaging/AppRun "$APPDIR/AppRun"

say "empacotando"
OUT="$DIST/linux-reshade-$VERSION-$ARCH.AppImage"
# Um AppImage anterior no mesmo caminho é trocado: sem isto o empacotador pode deixar o arquivo velho (e o painel, ao abrir, só
# troca o daemon e a camada de quem roda a build nova se o arquivo for mesmo o novo).
rm -f "$OUT"
find "$APPDIR" -exec touch -h -d "@$SOURCE_DATE_EPOCH" {} +
ARCH="$ARCH" "$APPIMAGETOOL" --no-appstream "$APPDIR" "$OUT"
scripts/release-checksum.sh "$OUT"
say "pronto: $OUT ($(du -h "$OUT" | cut -f1))"
