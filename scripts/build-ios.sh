#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
eval "$(python3 scripts/build_version.py --shell)"
export CARGO_TARGET_DIR="$PWD/target"
export TMPDIR="$PWD/.local/tmp"
export DEVELOPMENT_TEAM="${DEVELOPMENT_TEAM:-}"
export IPHONEOS_DEPLOYMENT_TARGET=16.0
mkdir -p "$TMPDIR" apps/apple/build dist/ios
for entry in 'aarch64-apple-ios:iphoneos' 'aarch64-apple-ios-sim:iphonesimulator' 'x86_64-apple-ios:iphonesimulator'; do
    IFS=: read -r target sdk <<< "$entry"
    rustup target add "$target"
    SDKROOT="$(xcrun --sdk "$sdk" --show-sdk-path)" cargo build --locked --release -p passgo-platform --target "$target"
done
build="$PWD/apps/apple/build"
lipo -create target/aarch64-apple-ios-sim/release/libpassgo_platform.a target/x86_64-apple-ios/release/libpassgo_platform.a -output "$build/libsim.a"
if [[ -e "$build/PassGoCore.xcframework" ]]; then mv "$build/PassGoCore.xcframework" "$build/PassGoCore-$(date +%s).xcframework"; fi
xcodebuild -create-xcframework -library "$PWD/target/aarch64-apple-ios/release/libpassgo_platform.a" -headers "$PWD/crates/platform/include" -library "$build/libsim.a" -headers "$PWD/crates/platform/include" -output "$build/PassGoCore.xcframework"
xcodegen generate --spec apps/apple/project.yml
signing=(CODE_SIGNING_ALLOWED=NO)
if [[ -n "$DEVELOPMENT_TEAM" ]]; then signing=("DEVELOPMENT_TEAM=$DEVELOPMENT_TEAM"); fi
archive="$build/PassGo-iOS.xcarchive"
xcodebuild -project apps/apple/PassGo.xcodeproj -scheme PassGo-iOS -configuration Release \
    -destination 'generic/platform=iOS' -archivePath "$archive" \
    "MARKETING_VERSION=$PASSGO_VERSION" "CURRENT_PROJECT_VERSION=$PASSGO_BUILD" \
    "PASSGO_LABEL=$PASSGO_LABEL" "${signing[@]}" archive
ditto -c -k --keepParent "$archive" dist/ios/PassGo-iOS.xcarchive.zip
ditto -c -k --keepParent "$build/PassGoCore.xcframework" dist/ios/PassGoCore.xcframework.zip
python3 scripts/package-notices.py dist/ios
python3 scripts/build_version.py --write-manifest dist/ios/BUILD.json
python3 scripts/package-checksums.py dist/ios
