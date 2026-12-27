#!/usr/bin/env bash
# Gera os arquivos para distribuir em dist/release/: AppImage, .deb, .rpm, .tar.gz, a extensão Flatpak da layer e um SHA256SUMS.
# Tudo é compilado em contêineres (podman ou docker), e não nesta máquina: o glibc de quem compila é o mais antigo em que o programa abre.
#   - a layer no Debian 11 (glibc 2.31): ela é carregada dentro dos jogos, no runtime da Steam;
#   - o resto no Ubuntu 24.04 (glibc 2.39, GTK 4.14).
# O conteúdo é o do commit atual (`git archive`): mudanças sem commit não entram. Só vão os efeitos que podem ser redistribuídos: os do
# projeto (effects/) e o ReShade.fxh (CC0). Os outros do reshade-shaders têm licença própria, ou nenhuma: o programa os baixa na primeira vez
# (crates/control-core/src/community.rs).
#
# Uso: scripts/package.sh       (JOBS=N limita as compilações em paralelo)
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"
say() { printf '\033[1;36m==>\033[0m %s\n' "$*"; }
ENGINE="${ENGINE:-$(command -v podman || command -v docker || true)}"
[ -n "$ENGINE" ] || { echo "package: instale o podman ou o docker" >&2; exit 1; }
[ -z "$(git status --porcelain --untracked-files=no)" ] || echo "package: há mudanças sem commit, e elas NÃO entram nos pacotes" >&2
COMMIT="$(git rev-parse --short HEAD)"; EPOCH="$(git log -1 --format=%ct)"
WORK="$ROOT/dist/package"; OUT="$ROOT/dist/release"
mkdir -p "$WORK" "$OUT" "$ROOT/dist/tools"
# shellcheck source=../tools/fx2spv/deps.sh
. "$ROOT/tools/fx2spv/deps.sh"

say "imagens de compilação"
"$ENGINE" build -q -t linux-reshade-layer -f packaging/containers/layer.Containerfile packaging/containers >/dev/null
"$ENGINE" build -q -t linux-reshade-app -f packaging/containers/app.Containerfile packaging/containers >/dev/null

say "fonte do commit $COMMIT"
rm -rf "$WORK/src"; mkdir -p "$WORK/src"
git archive HEAD | tar -x -C "$WORK/src"

# As compilações reaproveitam o que já está em dist/package (cargo) e o registro de crates num volume.
run() {
  local image="$1"; shift
  local jobs=(); [ -z "${JOBS:-}" ] || jobs=(-e "CARGO_BUILD_JOBS=$JOBS")
  "$ENGINE" run --rm --security-opt label=disable -v linux-reshade-crates:/root/.cargo/registry -v "$WORK:/work" -v "$ROOT/dist/tools:/tools" -v "$OUT:/out" -w /work/src \
    -e LINUX_RESHADE_BUILD_COMMIT="$COMMIT" -e SOURCE_DATE_EPOCH="$EPOCH" "${jobs[@]}" "$image" "$@"
}
say "layer (Debian 11)"
run linux-reshade-layer env CARGO_TARGET_DIR=/work/target-layer cargo build --release --locked -p linux-reshade-layer
say "programa e pacotes (Ubuntu 24.04)"
run linux-reshade-app bash scripts/package-inside.sh
say "pronto:"
(cd "$OUT" && ls -lh | awk 'NR>1{print "  " $5 "\t" $9}')
