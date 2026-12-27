#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
eval "$(python3 scripts/build_version.py --shell)"
export CARGO_TARGET_DIR="$PWD/target"
export TMPDIR="$PWD/.local/tmp"
mkdir -p "$TMPDIR" dist/linux
cargo build --locked --release -p passgo -p passgo-desktop
install -m755 target/release/passgo dist/linux/passgo
install -m755 target/release/passgo-desktop dist/linux/passgo-desktop
cp scripts/network_supervisor.py dist/linux/
python3 scripts/package-notices.py dist/linux
python3 scripts/build_version.py --write-manifest dist/linux/BUILD.json
(cd dist/linux && sha256sum passgo passgo-desktop network_supervisor.py BUILD.json > SHA256SUMS)
