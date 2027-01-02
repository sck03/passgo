#!/usr/bin/env bash
set -euo pipefail
umask 077
tag=''
menu=1
verify=''
archive=''
check=0
upgrade_from=''
while (($#)); do
    case "$1" in
        --version) tag=${2:?release tag required}; shift 2 ;;
        --no-menu) menu=0; shift ;;
        --check-update) check=1; menu=0; shift ;;
        --upgrade-from) upgrade_from=${2:?installed commit required}; shift 2 ;;
        --verify-archive) verify=${2:?archive required}; menu=0; shift 2 ;;
        --archive) archive=${2:?archive required}; shift 2 ;;
        --help|-h) echo 'Usage: bash install-vps.sh --check-update | [--version <release tag>] [--archive <local archive> | --verify-archive <file>] [--no-menu]'; exit 0 ;;
        *) echo 'Unknown installer option. See --help.' >&2; exit 2 ;;
    esac
done
[[ $(uname -s) == Linux ]] || { echo 'Requires Linux' >&2; exit 1; }
install_args=()
if [[ -n $upgrade_from ]]; then
    [[ $upgrade_from =~ ^[a-f0-9]{40}$ && -n $tag && -z $verify$archive ]] || exit 2
    install_args=(--upgrade-from "$upgrade_from")
fi
if ((check)); then
    [[ -z $tag$archive$verify$upgrade_from ]] || exit 2
    command -v curl >/dev/null && command -v python3 >/dev/null || { echo 'Checking releases requires curl and python3.' >&2; exit 1; }
elif [[ -z $verify ]]; then
[[ $EUID == 0 && -d /run/systemd/system ]] || {
    echo 'Requires Linux VPS, root and systemd (OpenWrt has a separate installer).' >&2; exit 1;
}
command -v timeout >/dev/null || { echo 'Install coreutils (timeout) before running this installer.' >&2; exit 1; }
command -v systemctl >/dev/null || { echo 'A complete systemd Linux installation is required.' >&2; exit 1; }
missing=()
if [[ -z $tag ]] && ! command -v python3 >/dev/null; then missing+=(python3); fi
for command in curl tar sha256sum awk sed sort uniq grep getent runuser useradd chown sysctl; do command -v "$command" >/dev/null || missing+=("$command"); done
if ((${#missing[@]})); then
    echo 'Installing the missing basic download/service tools (no network rules or other services are configured).'
    packages=()
    for command in "${missing[@]}"; do
        case "$command" in
            sha256sum|sort|uniq|chown) package=coreutils ;;
            awk) package=gawk ;;
            getent) if command -v apt-get >/dev/null; then package=libc-bin; else package=glibc-common; fi ;;
            runuser) package=util-linux ;;
            sysctl) if command -v apt-get >/dev/null; then package=procps; else package=procps-ng; fi ;;
            useradd) if command -v apt-get >/dev/null; then package=passwd; else package=shadow-utils; fi ;;
            *) package=$command ;;
        esac
        [[ " ${packages[*]} " == *" $package "* ]] || packages+=("$package")
    done
    if command -v apt-get >/dev/null; then
        timeout 180 apt-get update
        DEBIAN_FRONTEND=noninteractive NEEDRESTART_MODE=l timeout 300 apt-get install -y --no-upgrade --no-install-recommends "${packages[@]}"
    elif command -v dnf >/dev/null; then
        timeout 300 dnf install -y "${packages[@]}"
    elif command -v yum >/dev/null; then
        timeout 300 yum install -y "${packages[@]}"
    else
        echo 'Install curl, CA certificates, tar, coreutils, awk, util-linux, procps/procps-ng and shadow/passwd tools first.' >&2; exit 1
    fi
fi
for command in curl tar sha256sum awk sed sort uniq grep getent runuser useradd chown sysctl systemctl timeout; do command -v "$command" >/dev/null || { echo "Missing after setup: $command" >&2; exit 1; }; done
else
    [[ -n $tag && -f $verify && -f $verify.sha256 ]] || { echo 'Verification requires --version and archive with .sha256' >&2; exit 1; }
fi
arch=$(uname -m)
case "$arch" in x86_64|amd64) arch=x86_64 ;; aarch64|arm64) arch=aarch64 ;; *) echo 'Supported architectures: x86_64/aarch64' >&2; exit 1;; esac
if [[ -n $archive ]]; then
    [[ -z $verify && -n $tag && -f $archive && -f $archive.sha256 ]] || { echo '--archive requires a release tag and archive/.sha256 pair' >&2; exit 1; }
fi
work=$(mktemp -d "${TMPDIR:-/var/tmp}/passgo-install.XXXXXXXX")
trap 'rm -rf -- "$work"' EXIT
fetch() { curl -q --fail --silent --show-error --location --proto '=https' --proto-redir '=https' --connect-timeout 15 --max-time 300 --retry 2 --max-filesize "$3" "$1" -o "$2"; }
release_tag() {
    local tag=$1 page result more
    if [[ -z $tag ]]; then
        for page in {1..10}; do
            fetch "https://api.github.com/repos/sck03/passgo/releases?per_page=20&page=$page" "$work/releases.json" 1048576 || return 1
            result=$(python3 - "$work/releases.json" "$tag" <<'PY'
import json, re, sys
with open(sys.argv[1], encoding="utf-8") as source:
    releases = json.load(source)
pattern = re.compile(r"vps-v[0-9]+\.[0-9]+\.[0-9]+-r([0-9]+)-[0-9]{4}-[0-9]{2}-[0-9]{2}-[0-9a-f]{8}")
best = pattern.fullmatch(sys.argv[2])
for release in releases:
    if release["draft"] is False and release["prerelease"] is False:
        match = pattern.fullmatch(release["tag_name"])
        if match and (not best or int(match[1]) > int(best[1])):
            best = match
print("next" if len(releases) == 20 else "done", best[0] if best else "")
PY
            ) || return 1
            read -r more tag <<< "$result"
            [[ $more == next ]] || break
        done
        [[ -n $tag ]] || { echo 'No stable VPS release found. Use --version for a specific tag.' >&2; return 1; }
    elif [[ $tag == v[0-9]* ]]; then
        tag="vps-$tag"
    fi
    [[ $tag =~ ^(preview-)?vps-([0-9a-f]{12}|v[0-9]+\.[0-9]+\.[0-9]+-r[0-9]+-[0-9]{4}-[0-9]{2}-[0-9]{2}-[0-9a-f]{8})$ ]] || { echo 'Invalid immutable VPS release tag' >&2; return 1; }
    printf '%s\n' "$tag"
}
tag=$(release_tag "$tag")
if ((check)); then printf '%s\n' "$tag"; exit 0; fi
asset="passgo-vps-$arch.tar.gz"
url="https://github.com/sck03/passgo/releases/download/$tag"
local_archive=${verify:-$archive}
if [[ -n $local_archive ]]; then
    [[ $(stat -c %s -- "$local_archive") -le 134217728 && $(stat -c %s -- "$local_archive.sha256") -le 256 ]] || exit 1
    cp -- "$local_archive" "$work/$asset"
    cp -- "$local_archive.sha256" "$work/$asset.sha256"
else
    fetch "$url/$asset.sha256" "$work/$asset.sha256" 256
    fetch "$url/$asset" "$work/$asset" 134217728
fi
checksum=$(cat "$work/$asset.sha256")
expected_hash=${checksum%% *}
[[ $expected_hash =~ ^[a-f0-9]{64}$ && $checksum == "$expected_hash  $asset" ]] || { echo 'Invalid archive checksum manifest' >&2; exit 1; }
(cd "$work" && sha256sum --check "$asset.sha256")
# Validate names, entry types, count and expanded bytes before extraction.
timeout 30 tar -tzf "$work/$asset" | awk 'NR>2048 || !/^[A-Za-z0-9._\/+-]+$/ || /^\// || /\/\// || /(^|\/)\.\.?($|\/)/ || /\/$/ {exit 1} {print}' > "$work/entries" || { echo 'Unsafe archive entry' >&2; exit 1; }
[[ -s $work/entries ]] || exit 1
[[ -z $(sort "$work/entries" | uniq -d) ]] || { echo 'Duplicate archive entry' >&2; exit 1; }
timeout 30 tar --numeric-owner -tvzf "$work/$asset" | awk 'substr($1,1,1)!="-" || $3!~/^[0-9]+$/ {exit 1} {total+=$3; if(total>268435456 || NR>2048) exit 1}'
mkdir "$work/package"
timeout 30 tar -xzf "$work/$asset" --no-same-owner --no-same-permissions -C "$work/package"
revision=${tag#*vps-}
if [[ $revision == v* ]]; then revision=${revision##*-}; fi
tail_length=$((40 - ${#revision}))
grep -Eq '"commit": "'"$revision"'[a-f0-9]{'"$tail_length"'}"' "$work/package/BUILD.json" || { echo 'Release source revision mismatch' >&2; exit 1; }
chmod 755 "$work/package/passgo"
"$work/package/passgo" server-admin verify-package --package "$work/package"
if [[ -n $verify ]]; then exit 0; fi
"$work/package/passgo" server-admin install --package "$work/package" "${install_args[@]}"
echo "PassGo $tag installed. Shortcut: sudo pg"
if ((menu)); then
    if [[ ! -s /etc/passgo-server/current ]]; then
        echo 'First installation: create the private configuration with the pg wizard.'
        /usr/local/bin/pg configure
    fi
    /usr/local/bin/pg
fi
