#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
eval "$(python3 scripts/build_version.py --shell)"
export CARGO_TARGET_DIR="$PWD/target"
export TMPDIR="$PWD/.local/tmp"
export DEVELOPMENT_TEAM="${DEVELOPMENT_TEAM:-}"
export IPHONEOS_DEPLOYMENT_TARGET=16.0
export MACOSX_DEPLOYMENT_TARGET=13.0
mkdir -p "$TMPDIR" apps/apple/build dist/apple
for entry in 'aarch64-apple-ios:iphoneos' 'aarch64-apple-ios-sim:iphonesimulator' 'x86_64-apple-ios:iphonesimulator' 'aarch64-apple-darwin:macosx' 'x86_64-apple-darwin:macosx'; do
    IFS=: read -r target sdk <<< "$entry"
    rustup target add "$target"
    SDKROOT="$(xcrun --sdk "$sdk" --show-sdk-path)" cargo build --locked --release -p passgo-platform --target "$target"
done
build="$PWD/apps/apple/build"
lipo -create target/aarch64-apple-ios-sim/release/libpassgo_platform.a target/x86_64-apple-ios/release/libpassgo_platform.a -output "$build/libsim.a"
lipo -create target/aarch64-apple-darwin/release/libpassgo_platform.a target/x86_64-apple-darwin/release/libpassgo_platform.a -output "$build/libmac.a"
if [[ -e "$build/PassGoCore.xcframework" ]]; then mv "$build/PassGoCore.xcframework" "$build/PassGoCore-$(date +%s).xcframework"; fi
xcodebuild -create-xcframework -library "$PWD/target/aarch64-apple-ios/release/libpassgo_platform.a" -headers "$PWD/crates/platform/include" -library "$build/libsim.a" -headers "$PWD/crates/platform/include" -library "$build/libmac.a" -headers "$PWD/crates/platform/include" -output "$build/PassGoCore.xcframework"
xcodegen generate --spec apps/apple/project.yml
signing=(CODE_SIGNING_ALLOWED=NO)
if [[ -n "$DEVELOPMENT_TEAM" ]]; then signing=("DEVELOPMENT_TEAM=$DEVELOPMENT_TEAM"); fi
for entry in 'PassGo-iOS:generic/platform=iOS' 'PassGo-macOS:generic/platform=macOS'; do
    IFS=: read -r scheme destination <<< "$entry"
    xcodebuild -project apps/apple/PassGo.xcodeproj -scheme "$scheme" -configuration Release -destination "$destination" -archivePath "$PWD/dist/apple/$scheme.xcarchive" "MARKETING_VERSION=$PASSGO_VERSION" "CURRENT_PROJECT_VERSION=$PASSGO_BUILD" "PASSGO_LABEL=$PASSGO_LABEL" "${signing[@]}" archive
    ditto -c -k --keepParent "dist/apple/$scheme.xcarchive" "dist/apple/$scheme-$PASSGO_ARTIFACT.xcarchive.zip"
    mv "dist/apple/$scheme.xcarchive" "$build/$scheme-$PASSGO_ARTIFACT.xcarchive"
done
ditto -c -k --keepParent "$build/PassGoCore.xcframework" dist/apple/PassGoCore.xcframework.zip
python3 scripts/package-notices.py dist/apple
python3 scripts/build_version.py --write-manifest dist/apple/BUILD.json
python3 scripts/package-checksums.py dist/apple
