#!/usr/bin/env bash
set -euo pipefail
umask 077
tag=''
menu=1
verify=''
while (($#)); do
    case "$1" in
        --version) tag=${2:?release tag required}; shift 2 ;;
        --no-menu) menu=0; shift ;;
        --verify-archive) verify=${2:?archive required}; menu=0; shift 2 ;;
        --help|-h) echo 'Usage: bash install-vps.sh [--version <VPS release tag>] [--no-menu]'; exit 0 ;;
        *) echo 'Usage: bash install-vps.sh [--version <VPS release tag>] [--no-menu]' >&2; exit 2 ;;
    esac
done
[[ $(uname -s) == Linux ]] || { echo 'Requires Linux' >&2; exit 1; }
if [[ -z $verify ]]; then
[[ $EUID == 0 && -d /run/systemd/system ]] || {
    echo 'Requires Linux VPS, root and systemd (OpenWrt has a separate installer).' >&2; exit 1;
}
for command in curl tar sha256sum awk sed sort uniq grep getent runuser useradd chown systemctl timeout; do command -v "$command" >/dev/null || { echo "Missing: $command" >&2; exit 1; }; done
else
    [[ -n $tag && -f $verify && -f $verify.sha256 ]] || { echo 'Verification requires --version and archive with .sha256' >&2; exit 1; }
fi
arch=$(uname -m)
case "$arch" in x86_64|aarch64) ;; *) echo 'Supported architectures: x86_64/aarch64' >&2; exit 1;; esac
work=$(mktemp -d "${TMPDIR:-/var/tmp}/passgo-install.XXXXXXXX")
trap 'rm -rf -- "$work"' EXIT
fetch() { curl --fail --silent --show-error --location --proto '=https' --proto-redir '=https' --connect-timeout 15 --max-time 300 --retry 2 --max-filesize "$3" "$1" -o "$2"; }
if [[ -z $tag ]]; then
    fetch 'https://api.github.com/repos/sck03/passgo/releases?per_page=20' "$work/releases.json" 1048576
    tag=$(sed -nE 's/^[[:space:]]*"tag_name": "(vps-([0-9a-f]{12}|v[0-9]+\.[0-9]+\.[0-9]+-r[0-9]+-[0-9]{4}-[0-9]{2}-[0-9]{2}-[0-9a-f]{8}))",?$/\1/p' "$work/releases.json" | sed -n '1p')
    [[ -n $tag ]] || { echo 'No published VPS build; installation has not changed the system.' >&2; exit 1; }
fi
[[ $tag =~ ^vps-([0-9a-f]{12}|v[0-9]+\.[0-9]+\.[0-9]+-r[0-9]+-[0-9]{4}-[0-9]{2}-[0-9]{2}-[0-9a-f]{8})$ ]] || { echo 'Invalid immutable VPS release tag' >&2; exit 1; }
asset="passgo-vps-$arch.tar.gz"
url="https://github.com/sck03/passgo/releases/download/$tag"
if [[ -n $verify ]]; then
    [[ $(stat -c %s -- "$verify") -le 134217728 && $(stat -c %s -- "$verify.sha256") -le 256 ]] || exit 1
    cp -- "$verify" "$work/$asset"
    cp -- "$verify.sha256" "$work/$asset.sha256"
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
revision=${tag#vps-}
if [[ $revision == v* ]]; then revision=${revision##*-}; fi
tail_length=$((40 - ${#revision}))
grep -Eq '"commit": "'"$revision"'[a-f0-9]{'"$tail_length"'}"' "$work/package/BUILD.json" || { echo 'Release source revision mismatch' >&2; exit 1; }
chmod 755 "$work/package/passgo"
"$work/package/passgo" server-admin verify-package --package "$work/package"
if [[ -n $verify ]]; then exit 0; fi
"$work/package/passgo" server-admin install --package "$work/package"
echo "PassGo $tag installed. Shortcut: sudo pg"
if ((menu)); then /usr/local/bin/pg; fi
