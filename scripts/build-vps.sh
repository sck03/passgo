#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
arch=${1:-$(uname -m)}
case "$arch" in
    x86_64|aarch64) ;;
    *) echo 'Expected x86_64 or aarch64' >&2; exit 2 ;;
esac
[[ "$arch" == "$(uname -m)" ]] || { echo 'Use a native musl build host' >&2; exit 2; }
eval "$(python3 scripts/build_version.py --shell)"
target="$arch-unknown-linux-musl"
export CARGO_TARGET_DIR="$PWD/target" TMPDIR="$PWD/.local/tmp"
mkdir -p "$TMPDIR" .local/vps-client
linker="CARGO_TARGET_${target^^}_LINKER"
export "${linker//-/_}=musl-gcc" CC=musl-gcc
binary="$CARGO_TARGET_DIR/$target/release/passgo"
# Keep the client for local loopback only. The server archive excludes client features.
cargo build --locked --release -p passgo --target "$target"
cp "$binary" .local/vps-client/passgo
cargo build --locked --release -p passgo --no-default-features --target "$target"
python3 scripts/package-vps.py "$binary" "$arch" dist/vps
"$binary" --version
