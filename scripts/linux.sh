#!/usr/bin/env bash
# Compila los paquetes de Linux (.deb, .rpm y .AppImage) de GZ Drop.
# Mejor en una distribución con glibc antigua (p. ej. Ubuntu 22.04) para que funcionen en todas.
#
# Dependencias (Ubuntu/Debian):
#   sudo apt install build-essential curl wget file patchelf rpm libssl-dev \
#        libwebkit2gtk-4.1-dev librsvg2-dev libayatana-appindicator3-dev
# Fedora:  sudo dnf install webkit2gtk4.1-devel openssl-devel librsvg2-devel libappindicator-gtk3-devel rpm-build patchelf
# Arch:    sudo pacman -S webkit2gtk-4.1 base-devel openssl librsvg libappindicator-gtk3 patchelf rpm-tools
# Y Rust (https://rustup.rs) y Node 20 o posterior.
set -euo pipefail
cd "$(dirname "$0")/.."
npm ci
npx tauri build "$@"
echo
echo "Paquetes en target/release/bundle/{deb,rpm,appimage}"
