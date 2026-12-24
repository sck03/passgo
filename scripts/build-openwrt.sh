#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
eval "$(python3 scripts/build_version.py --shell)"
target=${1:?Rust target required}
case "$target" in
    aarch64-unknown-linux-musl) arch=aarch64_generic ;;
    x86_64-unknown-linux-musl) arch=x86_64 ;;
    armv7-unknown-linux-musleabihf) arch=arm_cortex-a7_neon-vfpv4 ;;
    *) echo 'Unsupported OpenWrt architecture' >&2; exit 2 ;;
esac
export TMPDIR="$PWD/.local/tmp"
mkdir -p "$TMPDIR" dist/openwrt
rustup target add "$target"
cargo zigbuild --locked --release -p passgo --target "$target"
case "$target" in
    aarch64-unknown-linux-musl) observe_target=aarch64-linux-musl ;;
    x86_64-unknown-linux-musl) observe_target=x86_64-linux-musl ;;
    armv7-unknown-linux-musleabihf) observe_target=arm-linux-musleabihf ;;
esac
mkdir -p "target/$target/release"
python3 -m ziglang cc -target "$observe_target" -std=c11 -Os -static -Wall -Wextra -Werror \
    -DPASSGO_BUILD_LABEL="\"$PASSGO_LABEL\"" platforms/openwrt/observe.c \
    -o "target/$target/release/passgo-observe"
python3 -m ziglang cc -target "$observe_target" -std=c11 -Os -static -Wall -Wextra -Werror \
    -DPASSGO_BUILD_LABEL="\"$PASSGO_LABEL\"" platforms/openwrt/network.c \
    -o "target/$target/release/passgo-network"
# This scoped library uses the router's libc only while nft compiles a dry run.
zig_headers=$(python3 -c 'import pathlib,ziglang; print(pathlib.Path(ziglang.__file__).parent / "lib/libc/include")')
case "$observe_target" in aarch64*) trace_machine=aarch64 ;; x86_64*) trace_machine=x86_64 ;; *) trace_machine=arm ;; esac
python3 -m ziglang cc -target "$observe_target" -std=c11 -Os -shared -fPIC -nostdlib -Wall -Wextra -Werror \
    -isystem "$zig_headers/$trace_machine-linux-musl" -isystem "$zig_headers/generic-musl" \
    -isystem "$zig_headers/$trace_machine-linux-any" -isystem "$zig_headers/any-linux-any" \
    platforms/openwrt/nft_trace.c -o "target/$target/release/passgo-nft-trace.so"
package=$(mktemp -d "$PWD/target/package-$target.XXXXXX")
data="$package/data"
mkdir -p "$data/usr/bin" "$data/usr/libexec/rpcd" "$data/etc/init.d" "$data/etc/config" "$data/etc/passgo" "$data/usr/share/rpcd/acl.d" "$data/usr/share/luci/menu.d" "$data/www/luci-static/resources" "$data/lib/apk/packages"
install -m755 "target/$target/release/passgo" "$data/usr/bin/passgo"
install -m755 platforms/openwrt/passgo.init "$data/etc/init.d/passgo"
install -m755 platforms/openwrt/passgo-supervisor "$data/usr/libexec/passgo-supervisor"
install -m755 platforms/openwrt/passgo-log-cron "$data/usr/libexec/passgo-log-cron"
install -m755 "target/$target/release/passgo-observe" "$data/usr/libexec/passgo-observe"
install -m755 "target/$target/release/passgo-network" "$data/usr/libexec/passgo-network"
install -m644 "target/$target/release/passgo-nft-trace.so" "$data/usr/libexec/passgo-nft-trace.so"
install -m755 platforms/openwrt/passgo.rpc "$data/usr/libexec/rpcd/passgo"
install -m600 platforms/openwrt/passgo.config "$data/etc/config/passgo"
install -m644 platforms/openwrt/acl.json "$data/usr/share/rpcd/acl.d/luci-app-passgo.json"
install -m644 platforms/openwrt/menu.json "$data/usr/share/luci/menu.d/luci-app-passgo.json"
cp -R platforms/openwrt/resources/. "$data/www/luci-static/resources/"
python3 scripts/package-notices.py "$data/usr/share/passgo"
mkdir -p "$data/usr/share/passgo/licenses/jsmn"
install -m644 vendor/jsmn/LICENSE "$data/usr/share/passgo/licenses/jsmn/LICENSE"
printf '/etc/config/passgo\n/etc/passgo/client.toml\n/etc/passgo/environment\n' > "$data/lib/apk/packages/passgo.conffiles"
cp platforms/openwrt/post-install "$package/post-install"
cp platforms/openwrt/pre-deinstall "$package/pre-deinstall"
chmod 755 "$package/post-install" "$package/pre-deinstall"
apk_tool=${APK_TOOL:-$PWD/target/apk-tools/build/src/apk}
test -x "$apk_tool" || { echo 'Run scripts/build-apk-tool.sh first, or set APK_TOOL to apk 3 with mkpkg.' >&2; exit 1; }
arches=("${OPENWRT_ARCH:-$arch}")
# The custom N1 25.12 image uses aarch64; upstream armsr uses aarch64_generic.
if [[ "$target" == aarch64-unknown-linux-musl && -z "${OPENWRT_ARCH:-}" ]]; then arches+=(aarch64); fi
for package_arch in "${arches[@]}"; do
    [[ "$package_arch" =~ ^[A-Za-z0-9_-]+$ ]] || exit 2
    fakeroot "$apk_tool" mkpkg --info 'name:passgo' --info "version:$PASSGO_PACKAGE" --info "arch:$package_arch" --info "description:PassGo $PASSGO_LABEL" --info 'license:MIT OR Apache-2.0' --info 'origin:passgo' --info 'maintainer:PassGo contributors' --info 'depends:kmod-tun ip-full nftables firewall4 rpcd luci-base jsonfilter flock' --files "$data" --script "post-install:$package/post-install" --script "post-upgrade:$package/post-install" --script "pre-upgrade:$package/pre-deinstall" --script "pre-deinstall:$package/pre-deinstall" --output "$PWD/dist/openwrt/passgo-$PASSGO_PACKAGE-$package_arch.apk"
done
cp "target/$target/release/passgo" "dist/openwrt/passgo-$target"
cp scripts/install-openwrt.sh dist/openwrt/
python3 scripts/build_version.py --write-manifest dist/openwrt/BUILD.json
(cd dist/openwrt && sha256sum ./*.apk ./passgo-*-linux-* ./install-openwrt.sh ./BUILD.json > SHA256SUMS)
