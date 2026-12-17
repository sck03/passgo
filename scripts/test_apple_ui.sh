#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
eval "$(python3 scripts/build_version.py --shell)"
mkdir -p .local/tests/apple-ui
device=$(xcrun simctl list devices available --json | python3 -c 'import json,sys; print(next(d["udid"] for ds in json.load(sys.stdin)["devices"].values() for d in ds if d["name"].startswith("iPhone")))')
for entry in "PassGo-iOS:platform=iOS Simulator,id=$device" 'PassGo-macOS:platform=macOS'; do
    IFS=: read -r scheme destination <<< "$entry"
    xcodebuild -project apps/apple/PassGo.xcodeproj -scheme "$scheme" -configuration Debug -destination "$destination" -derivedDataPath "$PWD/.local/tests/apple-ui/$scheme" "MARKETING_VERSION=$PASSGO_VERSION" "CURRENT_PROJECT_VERSION=$PASSGO_BUILD" "PASSGO_LABEL=$PASSGO_LABEL" CODE_SIGN_IDENTITY=- CODE_SIGNING_REQUIRED=NO DEVELOPMENT_TEAM= test
done
