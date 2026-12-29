#!/bin/sh
# Public one-command entry. The installer detects APK architecture and verifies the package.
set -eu
[ -f /etc/openwrt_release ] || { echo 'Run this on an OpenWrt router.' >&2; exit 1; }
[ "$(id -u)" = 0 ] || { echo 'Run as root.' >&2; exit 1; }
work=$(mktemp -d /tmp/passgo-entry.XXXXXXXX)
trap 'rm -rf -- "$work"' EXIT
url='https://api.github.com/repos/sck03/passgo/contents/scripts/install-openwrt.sh?ref=main'
accept='Accept: application/vnd.github.raw+json'
if command -v curl >/dev/null; then
    curl -q --fail --silent --show-error --proto '=https' --connect-timeout 15 --max-time 60 --max-filesize 131072 -H "$accept" "$url" -o "$work/install-openwrt.sh"
else
    wget -q -T 30 --header="$accept" -O "$work/install-openwrt.sh" "$url"
    [ "$(wc -c < "$work/install-openwrt.sh")" -le 131072 ] || { echo 'Installer is too large.' >&2; exit 1; }
fi
[ "$(head -n 1 "$work/install-openwrt.sh")" = '#!/bin/sh' ] || { echo 'Invalid OpenWrt installer.' >&2; exit 1; }
sh "$work/install-openwrt.sh" "$@"
