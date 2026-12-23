#!/usr/bin/env bash
set -euo pipefail

sudo apt-get update
sudo apt-get install -y --no-install-recommends \
  build-essential cmake dpkg-dev pkgconf libexpat1-dev libfontconfig-dev \
  libfreetype-dev libwayland-dev libxkbcommon-dev libegl1-mesa-dev libgl-dev

rustup toolchain install stable --profile minimal --component rustfmt,clippy
rustup default stable
cargo install cargo-deb --version 3.8.0 --locked
