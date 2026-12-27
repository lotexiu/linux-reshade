# Compila o painel, o lrctl e o fx2spv e monta os pacotes. Ubuntu 24.04: glibc 2.39 e GTK 4.14, o piso de quem vai abrir o programa.
FROM docker.io/library/ubuntu:24.04
ENV DEBIAN_FRONTEND=noninteractive
RUN apt-get update -qq && apt-get install -y -qq build-essential pkg-config git curl ca-certificates file python3 dpkg-dev rpm flatpak libgtk-4-dev spirv-tools binutils desktop-file-utils libglib2.0-bin librsvg2-common patchelf >/dev/null
RUN curl -fsSL https://sh.rustup.rs | sh -s -- -y --profile minimal --default-toolchain 1.99.0
ENV PATH=/root/.cargo/bin:/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin
