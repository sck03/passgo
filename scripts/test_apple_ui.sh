#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
eval "$(python3 scripts/build_version.py --shell)"
mkdir -p .local/tests/apple-ui
device=$(xcrun simctl list devices available --json | python3 -c 'import json,sys; print(next(d["udid"] for ds in json.load(sys.stdin)["devices"].values() for d in ds if d["name"].startswith("iPhone")))')
state=$(xcrun simctl list devices available --json | python3 -c 'import json,sys; target=sys.argv[1]; print(next(d["state"] for ds in json.load(sys.stdin)["devices"].values() for d in ds if d["udid"] == target))' "$device")
case "$state" in
    Shutdown) xcrun simctl boot "$device" ;;
    Booted|Booting) ;;
    *) echo "Simulator is not ready to boot: $state" >&2; exit 1 ;;
esac
xcrun simctl bootstatus "$device" -b
open -a Simulator --args -CurrentDeviceUDID "$device"
for entry in "PassGo-iOS:platform=iOS Simulator,id=$device" 'PassGo-macOS:platform=macOS'; do
    IFS=: read -r scheme destination <<< "$entry"
    ui_args=(-project apps/apple/PassGo.xcodeproj -scheme "$scheme" -configuration Debug -destination "$destination" -derivedDataPath "$PWD/.local/tests/apple-ui/$scheme" -parallel-testing-enabled NO -maximum-concurrent-test-simulator-destinations 1 "MARKETING_VERSION=$PASSGO_VERSION" "CURRENT_PROJECT_VERSION=$PASSGO_BUILD" "PASSGO_LABEL=$PASSGO_LABEL" CODE_SIGN_IDENTITY=- CODE_SIGNING_REQUIRED=NO DEVELOPMENT_TEAM=)
    # Ad-hoc macOS UI tests cannot claim provisioned VPN/App Group rights.
    # Release archives keep their entitlements; this test never starts a VPN.
    if [[ "$scheme" == PassGo-macOS ]]; then ui_args+=(CODE_SIGN_ENTITLEMENTS=); fi
    xcodebuild "${ui_args[@]}" test
done
