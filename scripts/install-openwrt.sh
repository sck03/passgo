#!/bin/sh
# Local verified package installer and public download/update entry.
set -eu
releases=https://api.github.com/repos/sck03/passgo/releases
fetch() {
    curl -q --fail --silent --show-error --location --proto '=https' --proto-redir '=https' \
        --connect-timeout 15 --max-time "${5:-90}" --speed-limit 1024 --speed-time 60 --retry 2 \
        --max-filesize "$3" -H "Accept: $4" "$1" -o "$2"
}
release_tag() {
    tag=$1
    stable=false
    if [ -z "$tag" ]; then
        stable=true
        page=1
        # A same-day older tag can sort ahead of the newest revision, even
        # across a page boundary. Keep only tag names between requests.
        : > "$work/tags"
        while [ "$page" -le 10 ]; do
            fetch "$releases?per_page=20&page=$page" "$work/releases.json" 1048576 application/vnd.github+json || return 1
            jsonfilter -i "$work/releases.json" -e '@[@.draft=false && @.prerelease=false].tag_name' >> "$work/tags" || :
            jsonfilter -i "$work/releases.json" -e '@[19].id' >/dev/null || break
            page=$((page+1))
        done
        tag=$(sed -nE 's/^openwrt-v[0-9]+\.[0-9]+\.[0-9]+-r([0-9]+)-[0-9]{4}-[0-9]{2}-[0-9]{2}-[0-9a-f]{8}$/\1 &/p' "$work/tags" |
            sort -rn | sed -n '1s/^[0-9]* //p')
        [ -n "$tag" ] || { echo 'No stable OpenWrt release found. Use --version for a specific tag.' >&2; return 1; }
    fi
    case "$tag" in v[0-9]*) tag="openwrt-$tag" ;; esac
    case "$tag" in *[!A-Za-z0-9._-]*) echo 'Invalid release tag.' >&2; return 1 ;; esac
    printf '%s\n' "$tag" | grep -Eq '^(preview-)?openwrt-v[0-9]+\.[0-9]+\.[0-9]+-r[0-9]+-[0-9]{4}-[0-9]{2}-[0-9]{2}-[0-9a-f]{8}$' || { echo 'Invalid OpenWrt release tag.' >&2; return 1; }
    fetch "$releases/tags/$tag" "$work/release.json" 262144 application/vnd.github+json || return 1
    [ "$(jsonfilter -i "$work/release.json" -e '@.tag_name')" = "$tag" ] || return 1
    [ "$(jsonfilter -i "$work/release.json" -e '@.draft')" = false ] || return 1
    if [ "$stable" = true ]; then
        [ "$(jsonfilter -i "$work/release.json" -e '@.prerelease')" = false ] || return 1
    fi
    printf '%s\n' "$tag"
}
fetch_asset() {
    # Pin both downloads to the same release response, including during promotion.
    asset_id=$(jsonfilter -i "$work/release.json" -e "@.assets[@.name=\"$1\"].id") || return 1
    case "$asset_id" in ''|*[!0-9]*) echo 'Missing or ambiguous release asset.' >&2; return 1 ;; esac
    fetch "$releases/assets/$asset_id" "$work/$1" "$2" application/octet-stream "${3:-90}"
}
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
    tag=$(release_tag "$tag")
    echo "Downloading OpenWrt assets from $tag"
    fetch_asset SHA256SUMS 8192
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
    fetch_asset "$selected" 67108864 1800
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
apk add --allow-untrusted "$package"
echo 'PassGo installed/updated. Existing settings are retained; a fresh installation is disabled.'
echo 'Open LuCI: Services -> PassGo. Import configuration and credentials before enabling LAN capture.'
passgo --version
