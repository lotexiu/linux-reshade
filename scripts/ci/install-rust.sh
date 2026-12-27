#!/usr/bin/env bash
# Rust fixado da CI: 1.92 é o MSRV do painel (o workspace pede 1.89), então compilar com
# ele prova o piso declarado. Trocar aqui é decisão consciente de subir o piso.
set -euo pipefail
RUST_VERSION="${RUST_VERSION:-1.92.0}"
if command -v rustc >/dev/null && [ "$(rustc --version | awk '{print $2}')" = "$RUST_VERSION" ]; then
  echo "ci: rustc $RUST_VERSION já presente"; exit 0
fi
curl -fsSL https://sh.rustup.rs | sh -s -- -y --profile minimal --no-modify-path \
  --default-toolchain "$RUST_VERSION"
export PATH="$HOME/.cargo/bin:$PATH"
rustc --version
