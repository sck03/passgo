#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
eval "$(python3 scripts/build_version.py --shell)"
export ANDROID_SDK_ROOT="${ANDROID_SDK_ROOT:-${ANDROID_HOME:?Android SDK required}}"
export CARGO_TARGET_DIR="$PWD/target"
export TMPDIR="$PWD/.local/tmp"
mkdir -p "$TMPDIR" dist/android
ndk="$ANDROID_SDK_ROOT/ndk/30.0.16248370/toolchains/llvm/prebuilt/linux-x86_64/bin"
test -x "$ndk/aarch64-linux-android26-clang"
for entry in 'aarch64-linux-android:arm64-v8a:aarch64-linux-android' 'x86_64-linux-android:x86_64:x86_64-linux-android'; do
    IFS=: read -r target abi compiler <<< "$entry"
    rustup target add "$target"
    key="${target//-/_}"
    upper="${key^^}"
    env "CARGO_TARGET_${upper}_LINKER=$ndk/${compiler}26-clang" "CC_${key}=$ndk/${compiler}26-clang" "AR_${key}=$ndk/llvm-ar" RUSTFLAGS='-C link-arg=-Wl,-z,max-page-size=16384 -C link-arg=-Wl,-soname,libpassgo_platform.so' cargo build --locked --release -p passgo-platform --target "$target"
    mkdir -p "apps/android/app/src/main/jniLibs/$abi"
    cp "target/$target/release/libpassgo_platform.so" "apps/android/app/src/main/jniLibs/$abi/"
done
gradle --no-daemon -p apps/android assembleDebug
for apk in apps/android/app/build/outputs/apk/debug/*.apk; do
    cp "$apk" "dist/android/passgo-$PASSGO_ARTIFACT-${apk##*/}"
done
python3 scripts/build_version.py --write-manifest dist/android/BUILD.json
python scripts/package-notices.py dist/android
python3 scripts/check-android-libraries.py "$ndk/llvm-readelf" dist/android
python3 scripts/package-checksums.py dist/android
