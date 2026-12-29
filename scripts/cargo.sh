#!/usr/bin/env bash
# Runs cargo in the GTK build image (build/Dockerfile: Ubuntu 24.04, GTK 4.14, libadwaita 1.5), so the binary runs on
# that and anything newer.
set -euo pipefail
cd "$(dirname "$0")/.."
docker image inspect vaultspec-drive-gtk-build >/dev/null 2>&1 || docker build -q -t vaultspec-drive-gtk-build build/
exec docker run --rm -u "$(id -u):$(id -g)" \
  -e CARGO_HOME=/app/.cargo-home -e HOME=/tmp \
  -v "$PWD":/app -w /app vaultspec-drive-gtk-build cargo "$@"
