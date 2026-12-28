#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
eval "$(python3 scripts/build_version.py --shell)"
export CARGO_TARGET_DIR="$PWD/target"
export TMPDIR="$PWD/.local/tmp"
mkdir -p "$TMPDIR" dist/macos/PassGo.app/Contents/MacOS dist/macos/PassGo.app/Contents/Resources
cargo build --locked --release -p passgo -p passgo-desktop
install -m755 target/release/passgo target/release/passgo-desktop dist/macos/PassGo.app/Contents/MacOS/
python3 - <<'PY'
import os
import plistlib
from pathlib import Path
plist = dict(CFBundleName='PassGo', CFBundleDisplayName='PassGo', CFBundleIdentifier='io.passgo.desktop', CFBundleExecutable='passgo-desktop', CFBundlePackageType='APPL', CFBundleShortVersionString=os.environ['PASSGO_VERSION'], CFBundleVersion=os.environ['PASSGO_BUILD'], NSHighResolutionCapable=True, LSMinimumSystemVersion='13.0')
Path('dist/macos/PassGo.app/Contents/Info.plist').write_bytes(plistlib.dumps(plist))
PY
python3 scripts/package-notices.py dist/macos
python3 scripts/build_version.py --write-manifest dist/macos/BUILD.json
python3 scripts/package-checksums.py dist/macos
