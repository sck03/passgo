#!/usr/bin/env bash
# Small public entry point; installation and upgrades share the versioned installer.
set -euo pipefail
umask 077
[[ $(uname -s) == Linux && $EUID == 0 ]] || { echo 'Run this entry point as root on a systemd Linux VPS.' >&2; exit 1; }
command -v timeout >/dev/null || { echo 'Install coreutils first.' >&2; exit 1; }
if ! command -v curl >/dev/null; then
    if command -v apt-get >/dev/null; then
        timeout 180 apt-get update
        DEBIAN_FRONTEND=noninteractive NEEDRESTART_MODE=l timeout 300 apt-get install -y --no-upgrade --no-install-recommends curl ca-certificates
    elif command -v dnf >/dev/null; then
        timeout 300 dnf install -y curl ca-certificates
    elif command -v yum >/dev/null; then
        timeout 300 yum install -y curl ca-certificates
    else
        echo 'Install curl and CA certificates first.' >&2; exit 1
    fi
fi
work=$(mktemp -d "${TMPDIR:-/var/tmp}/passgo-entry.XXXXXXXX")
trap 'rm -rf -- "$work"' EXIT
curl --fail --silent --show-error --proto '=https' --connect-timeout 15 --max-time 60 --retry 2 --max-filesize 131072 \
    'https://raw.githubusercontent.com/sck03/passgo/main/scripts/install-vps.sh' -o "$work/install-vps.sh"
bash "$work/install-vps.sh" "$@"
