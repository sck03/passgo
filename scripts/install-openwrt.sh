#!/bin/sh
set -eu
. /etc/openwrt_release
case "$DISTRIB_RELEASE" in 25.12*|2[6-9].*|[3-9][0-9].*) ;; *) echo 'OpenWrt 25.12 or newer required' >&2; exit 1 ;; esac
cd "$(dirname "$0")"
sha256sum -c SHA256SUMS
if [ -s /etc/apk/arch ]; then
    arch=$(sed -n '1p' /etc/apk/arch)
else
    arch=$(apk --print-arch)
fi
case "$arch" in ''|*[!A-Za-z0-9_-]*) exit 1 ;; esac
set -- ./passgo-*"-$arch.apk"
[ "$#" = 1 ] && [ -f "$1" ] || { echo 'Exactly one package matching the device architecture is required.' >&2; exit 1; }
package=$1
# Workflow artifacts are locally built packages; no repository trust store is changed.
apk add --allow-untrusted "$package"
