#!/usr/bin/env bash
# Dependências de sistema da CI, por gerenciador de pacotes do container. Roda como root
# dentro do container (é assim que o GitHub Actions roda jobs com `container:`).
# Inclui lavapipe (Mesa software) e a validation layer: sem eles os testes de GPU passam
# vazios, e a CI existe justamente para isso não acontecer (scripts/ci/run.sh confere).
set -euo pipefail
if command -v apt-get >/dev/null; then
  export DEBIAN_FRONTEND=noninteractive
  apt-get update -qq
  apt-get install -y -qq build-essential pkg-config git curl ca-certificates file \
    vulkan-tools vulkan-validationlayers mesa-vulkan-drivers glslang-tools spirv-tools \
    libgtk-4-dev >/dev/null
elif command -v dnf >/dev/null; then
  dnf install -y -q gcc gcc-c++ make pkgconf-pkg-config git curl file \
    vulkan-tools vulkan-validation-layers mesa-vulkan-drivers glslang spirv-tools \
    gtk4-devel >/dev/null
elif command -v pacman >/dev/null; then
  pacman -Syu --noconfirm --needed base-devel pkgconf git curl file \
    vulkan-tools vulkan-validation-layers vulkan-swrast glslang spirv-tools gtk4 >/dev/null
elif command -v zypper >/dev/null; then
  zypper --non-interactive install -y gcc gcc-c++ make pkg-config git curl file \
    vulkan-tools vulkan-validationlayers Mesa-libvulkan_lvp glslang spirv-tools \
    gtk4-devel >/dev/null
elif command -v apk >/dev/null; then
  # Alpine/musl: allow-failure na matriz (o painel GTK4 musl e a layer glibc não são
  # suportados; o job existe para medir até onde compila, não como gate).
  apk add --no-cache build-base pkgconf git curl file \
    vulkan-tools vulkan-validation-layers mesa-vulkan-swrast glslang spirv-tools \
    gtk4.0-dev >/dev/null
else
  echo "ci: gerenciador de pacotes não reconhecido" >&2; exit 1
fi
echo "ci: dependências instaladas ($( . /etc/os-release 2>/dev/null && echo "${PRETTY_NAME:-?}"))"
