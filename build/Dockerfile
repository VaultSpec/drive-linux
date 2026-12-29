# Build image for Drive for Linux: GTK 4.14 and libadwaita 1.5 (Ubuntu 24.04 LTS), the oldest the app supports.
FROM ubuntu:24.04
ENV DEBIAN_FRONTEND=noninteractive
RUN apt-get update && apt-get install -y --no-install-recommends \
      build-essential pkg-config curl ca-certificates git libgtk-4-dev libadwaita-1-dev libssl-dev libdbus-1-dev libgtk-4-bin fonts-ibm-plex adwaita-icon-theme \
      dpkg-dev fakeroot file \
    && rm -rf /var/lib/apt/lists/*
ENV RUSTUP_HOME=/opt/rustup CARGO_HOME=/opt/cargo PATH=/opt/cargo/bin:$PATH
RUN curl -sSf https://sh.rustup.rs | sh -s -- -y --profile minimal --default-toolchain stable \
    && chmod -R a+rwX /opt/rustup /opt/cargo
