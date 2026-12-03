#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
export CARGO_TARGET_DIR="$PWD/target"
export TMPDIR="$PWD/.local/tmp"
mkdir -p "$TMPDIR" dist/linux
cargo build --locked --release -p passgo
install -m755 target/release/passgo dist/linux/passgo
cp scripts/network_supervisor.py dist/linux/
python3 scripts/package-notices.py dist/linux
(cd dist/linux && sha256sum passgo network_supervisor.py > SHA256SUMS)
