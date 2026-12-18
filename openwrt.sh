#!/bin/sh
# Public one-command entry. The installer detects APK architecture and verifies the package.
set -eu
[ -f /etc/openwrt_release ] || { echo 'Run this on an OpenWrt router.' >&2; exit 1; }
[ "$(id -u)" = 0 ] || { echo 'Run as root.' >&2; exit 1; }
work=$(mktemp -d /tmp/passgo-entry.XXXXXXXX)
trap 'rm -rf -- "$work"' EXIT
url='https://raw.githubusercontent.com/sck03/passgo/main/scripts/install-openwrt.sh'
if command -v curl >/dev/null; then
    curl --fail --silent --show-error --proto '=https' --connect-timeout 15 --max-time 60 --max-filesize 131072 "$url" -o "$work/install-openwrt.sh"
else
    wget -q -T 30 -O "$work/install-openwrt.sh" "$url"
    [ "$(wc -c < "$work/install-openwrt.sh")" -le 131072 ] || { echo 'Installer is too large.' >&2; exit 1; }
fi
sh "$work/install-openwrt.sh" "$@"
