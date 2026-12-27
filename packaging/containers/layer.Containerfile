# Compila só a layer: ela roda DENTRO dos jogos, inclusive no runtime da Steam (glibc 2.31 no sniper), e o glibc de quem compila é o piso.
FROM docker.io/library/debian:11
ENV DEBIAN_FRONTEND=noninteractive
# O Debian 11 saiu do suporte: os pacotes vêm do instantâneo que a própria imagem indica, na mesma data dela.
RUN sed -i -e '/^deb /d' -e 's/^# deb /deb /' /etc/apt/sources.list && apt-get -o Acquire::Check-Valid-Until=false update -qq && apt-get install -y -qq build-essential pkg-config git curl ca-certificates file binutils >/dev/null
RUN curl -fsSL https://sh.rustup.rs | sh -s -- -y --profile minimal --default-toolchain 1.99.0
ENV PATH=/root/.cargo/bin:/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin
