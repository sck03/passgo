#!/bin/sh
# Local verified package installer and public download/update entry.
set -eu
verify_package() {
    carriage_return=$(printf '\r')
    verify_dir=$1
    verify_arch=$2
    [ -s "$verify_dir/SHA256SUMS" ] || { echo 'Missing checksum manifest.' >&2; return 1; }
    verify_selected=''
    while read -r verify_hash verify_name verify_extra; do
        [ -z "${verify_extra:-}" ] || return 1
        verify_name=${verify_name#./}
        verify_name=${verify_name%"$carriage_return"}
        case "$verify_name" in ''|*[!A-Za-z0-9._-]*|.*) echo 'Unsafe checksum filename.' >&2; return 1 ;; esac
        [ "${#verify_hash}" = 64 ] || return 1
        case "$verify_hash" in *[!0-9a-f]*) return 1 ;; esac
        [ -f "$verify_dir/$verify_name" ] && [ ! -L "$verify_dir/$verify_name" ] || return 1
        actual=$(sha256sum "$verify_dir/$verify_name"); actual=${actual%% *}
        [ "$actual" = "$verify_hash" ] || { echo 'Package checksum mismatch.' >&2; return 1; }
        case "$verify_name" in passgo-*"-$verify_arch.apk")
            [ -z "$verify_selected" ] || { echo 'Multiple matching APKs.' >&2; return 1; }
            verify_selected=$verify_name
        ;; esac
    done < "$verify_dir/SHA256SUMS"
    [ -n "$verify_selected" ] || { echo 'No APK matches the device architecture.' >&2; return 1; }
}
owned_upgrade_plan() {
    [ "$(grep -Ec '^\([0-9]+/[0-9]+\) ' "$1" || true)" = 1 ] &&
        grep -Eq '^\(1/1\) [A-Za-z]+ passgo \(' "$1" &&
        ! grep -q '^ERROR:' "$1"
}
if [ "${1:-}" = --verify-package ]; then
    [ "$#" = 3 ] || exit 2
    verify_package "$2" "$3"
    echo 'Package integrity and architecture selection verified.'
    exit 0
fi
[ "$(id -u)" = 0 ] || { echo 'Root is required.' >&2; exit 1; }
. /etc/openwrt_release
case "$DISTRIB_RELEASE" in 25.12*|2[6-9].*|[3-9][0-9].*) ;; *) echo 'OpenWrt 25.12 or newer with APK is required.' >&2; exit 1 ;; esac
command -v apk >/dev/null || { echo 'This build supports APK firmware; an opkg package is not provided.' >&2; exit 1; }
tag=''
directory=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
while [ "$#" -gt 0 ]; do
    case "$1" in
        --version) tag=${2:?release tag required}; shift 2 ;;
        --local) directory=${2:?package directory required}; shift 2 ;;
        --help|-h) echo 'Usage: sh install-openwrt.sh [--version <release>] [--local <package directory>]'; exit 0 ;;
        *) echo 'Unknown installer argument' >&2; exit 2 ;;
    esac
done
if [ -s /etc/apk/arch ]; then arch=$(sed -n '1p' /etc/apk/arch); else arch=$(apk --print-arch); fi
case "$arch" in aarch64|aarch64_generic|x86_64|arm_cortex-a7_neon-vfpv4) ;; *) echo "Unsupported APK architecture: $arch" >&2; exit 1 ;; esac
case "$tag" in v[0-9]*) tag="openwrt-$tag" ;; esac
work=$(mktemp -d /tmp/passgo-install.XXXXXXXX)
cleanup() {
    result=$?
    trap - EXIT
    if [ -d "$work/backup" ]; then
        for restore_path in /etc/config/passgo /etc/passgo/client.toml /etc/passgo/environment; do
            restore_key=$(printf '%s' "$restore_path" | tr '/' '_')
            if [ -f "$work/backup/$restore_key" ] && ! cmp -s "$restore_path" "$work/backup/$restore_key"; then
                if ! cp -p "$work/backup/$restore_key" "$restore_path"; then
                    echo "Configuration backup retained at $work/backup; restoration needs inspection." >&2
                    exit 1
                fi
            fi
        done
    fi
    rm -rf -- "$work"
    exit "$result"
}
trap cleanup EXIT
if [ ! -s "$directory/SHA256SUMS" ]; then
    command -v jsonfilter >/dev/null || { echo 'Install the OpenWrt jsonfilter package first.' >&2; exit 1; }
    apk update
    if ! command -v curl >/dev/null; then apk add curl ca-bundle; fi
    fetch() { curl --fail --silent --show-error --location --proto '=https' --proto-redir '=https' --connect-timeout 15 --max-time 180 --retry 2 --max-filesize "$3" "$1" -o "$2"; }
    if [ -z "$tag" ]; then
        fetch 'https://api.github.com/repos/sck03/passgo/releases?per_page=30' "$work/releases.json" 1048576
        jsonfilter -i "$work/releases.json" -e '@[*].tag_name' > "$work/tags"
        while IFS= read -r candidate; do
            case "$candidate" in openwrt-v[0-9]*) tag=$candidate; break ;; esac
        done < "$work/tags"
    fi
    case "$tag" in openwrt-v[0-9]*) ;; *) echo 'No published OpenWrt build is available.' >&2; exit 1 ;; esac
    case "$tag" in *[!A-Za-z0-9._-]*) echo 'Invalid release tag.' >&2; exit 1 ;; esac
    fetch "https://github.com/sck03/passgo/releases/download/$tag/SHA256SUMS" "$work/SHA256SUMS" 8192
    directory=$work
    selected=''
    while read -r digest name extra; do
        [ -z "${extra:-}" ] || { echo 'Invalid checksum entry.' >&2; exit 1; }
        case "$name" in passgo-*"-$arch.apk")
            [ -z "$selected" ] || { echo 'More than one package matches the architecture.' >&2; exit 1; }
            case "$name" in *[!A-Za-z0-9._-]*) exit 1 ;; esac
            [ "${#digest}" = 64 ] || exit 1
            case "$digest" in *[!0-9a-f]*) exit 1 ;; esac
            selected=$name
            printf '%s  %s\n' "$digest" "$name" > "$work/selected.sha256"
        ;; esac
    done < "$work/SHA256SUMS"
    [ -n "$selected" ] || { echo 'The release has no package for this architecture.' >&2; exit 1; }
    fetch "https://github.com/sck03/passgo/releases/download/$tag/$selected" "$work/$selected" 67108864
    cp "$work/selected.sha256" "$work/SHA256SUMS"
    verify_package "$work" "$arch"
else
    verify_package "$directory" "$arch"
fi
package="$directory/$verify_selected"
[ -f "$package" ] || { echo 'The verified package is missing.' >&2; exit 1; }
# These are the package's private configuration files, not network objects.
mkdir "$work/backup"
for path in /etc/config/passgo /etc/passgo/client.toml /etc/passgo/environment; do
    if [ -f "$path" ]; then
        key=$(printf '%s' "$path" | tr '/' '_')
        cp -p "$path" "$work/backup/$key"
    fi
done
if apk info --exists passgo >/dev/null 2>&1; then
    # The old package's pre-upgrade script runs before the new one is installed.
    # Migrate only a transaction that changes PassGo itself, with no dependency
    # changes or scripts belonging to other packages.
    version=${verify_selected#passgo-}; version=${version%"-$arch.apk"}
    apk add --allow-untrusted --no-scripts --simulate "$package" "passgo=$version" > "$work/upgrade-plan" 2>&1 || true
    if owned_upgrade_plan "$work/upgrade-plan"; then
        /etc/init.d/passgo stop >/dev/null 2>&1 || true
        recovered=0
        for attempt in $(seq 1 15); do
            if /usr/libexec/passgo-supervisor recover; then recovered=1; break; fi
            sleep 1
        done
        [ "$recovered" = 1 ] || { echo 'PassGo recovery was not confirmed; upgrade was not applied.' >&2; exit 1; }
        apk add --allow-untrusted --no-scripts "$package" "passgo=$version"
        mkdir -p /etc/passgo; chmod 700 /etc/passgo; chmod 600 /etc/config/passgo
        /etc/init.d/rpcd reload
        rm -f /tmp/luci-indexcache
        if [ "$(uci -q get passgo.main.enabled || echo 0)" = 1 ]; then
            /usr/libexec/passgo-supervisor validate
            /etc/init.d/passgo restart
        fi
    else
        [ "$(grep -Ec '^\([0-9]+/[0-9]+\) ' "$work/upgrade-plan" || true)" = 0 ] &&
            ! grep -q '^ERROR:' "$work/upgrade-plan" || {
                echo 'Upgrade is not a single PassGo transaction; prepare dependencies in the package manager first.' >&2
                exit 1
            }
        apk add --allow-untrusted "$package"
    fi
else
    apk add --allow-untrusted "$package"
fi
echo 'PassGo installed/updated. Existing settings are retained; a fresh installation is disabled.'
echo 'Open LuCI: Services -> PassGo. Import configuration and credentials before enabling LAN capture.'
passgo --version
