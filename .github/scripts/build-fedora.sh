#!/usr/bin/env bash
# Run inside the disposable Fedora build container. The source is mounted
# read-only at /src, and the binaries are copied to /out/bin for nfpm.
set -euo pipefail

dnf install -y --setopt=install_weak_deps=False \
    ca-certificates curl tar gzip \
    dbus dbus-daemon dbus-devel gcc gcc-c++ make pkgconf-pkg-config \
    libxcb-devel libxkbcommon-devel libxkbcommon-x11-devel \
    wayland-devel fontconfig-devel openssl-devel

curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs \
    | sh -s -- -y --profile minimal --default-toolchain stable
# shellcheck source=/dev/null
. "$HOME/.cargo/env"

mkdir -p /build
tar -C /src \
    --exclude=./.git \
    --exclude=./target \
    --exclude=./packaging/arch/src \
    --exclude=./out \
    -cf - . | tar -C /build -xf -
cd /build

cargo test --workspace --release --locked
cargo build --release --locked

install -Dm755 target/release/shisad target/release/shisa target/release/shisa-agent target/release/shisa-folders /out/bin/
install -Dm755 target/release/shisa-settings /out/bin/
# The container runs as root. Give the mounted output back to the runner so
# the workflow can clean it up and nfpm can write the package beside it.
chown -R "${HOST_UID:-0}:${HOST_GID:-0}" /out/bin
