#!/usr/bin/env bash
set -euo pipefail
umask 077
tag=''
menu=1
while (($#)); do
    case "$1" in
        --version) tag=${2:?release tag required}; shift 2 ;;
        --no-menu) menu=0; shift ;;
        --help|-h) echo 'Usage: bash install-vps.sh [--version vps-<commit>] [--no-menu]'; exit 0 ;;
        *) echo 'Usage: bash install-vps.sh [--version vps-<commit>] [--no-menu]' >&2; exit 2 ;;
    esac
done
[[ $(uname -s) == Linux && $EUID == 0 && -d /run/systemd/system ]] || {
    echo 'Requires Linux VPS, root and systemd (OpenWrt has a separate installer).' >&2; exit 1;
}
for command in curl tar sha256sum awk sed sort uniq grep getent runuser useradd chown systemctl timeout; do command -v "$command" >/dev/null || { echo "Missing: $command" >&2; exit 1; }; done
arch=$(uname -m)
case "$arch" in x86_64|aarch64) ;; *) echo 'Supported architectures: x86_64/aarch64' >&2; exit 1;; esac
work=$(mktemp -d /var/tmp/passgo-install.XXXXXXXX)
trap 'rm -rf -- "$work"' EXIT
fetch() { curl --fail --silent --show-error --location --proto '=https' --proto-redir '=https' --connect-timeout 15 --max-time 300 --retry 2 --max-filesize "$3" "$1" -o "$2"; }
if [[ -z $tag ]]; then
    fetch 'https://api.github.com/repos/sck03/passgo/releases?per_page=20' "$work/releases.json" 1048576
    tag=$(sed -nE 's/^[[:space:]]*"tag_name": "(vps-[0-9a-f]{12})",?$/\1/p' "$work/releases.json" | sed -n '1p')
    [[ -n $tag ]] || { echo 'No published VPS build; installation has not changed the system.' >&2; exit 1; }
fi
[[ $tag =~ ^vps-[0-9a-f]{12}$ ]] || { echo 'Invalid immutable VPS release tag' >&2; exit 1; }
asset="passgo-vps-$arch.tar.gz"
url="https://github.com/sck03/passgo/releases/download/$tag"
fetch "$url/$asset.sha256" "$work/$asset.sha256" 256
fetch "$url/$asset" "$work/$asset" 134217728
checksum=$(cat "$work/$asset.sha256")
expected_hash=${checksum%% *}
[[ $expected_hash =~ ^[a-f0-9]{64}$ && $checksum == "$expected_hash  $asset" ]] || { echo 'Invalid archive checksum manifest' >&2; exit 1; }
(cd "$work" && sha256sum --check "$asset.sha256")
# Validate names, entry types, count and expanded bytes before extraction.
timeout 30 tar -tzf "$work/$asset" | awk 'NR>2048 || !/^[A-Za-z0-9._\/-]+$/ || /^\// || /\/\// || /(^|\/)\.\.?($|\/)/ || /\/$/ {exit 1} {print}' > "$work/entries"
[[ -s $work/entries ]] || exit 1
[[ -z $(sort "$work/entries" | uniq -d) ]] || { echo 'Duplicate archive entry' >&2; exit 1; }
timeout 30 tar --numeric-owner -tvzf "$work/$asset" | awk 'substr($1,1,1)!="-" || $3!~/^[0-9]+$/ {exit 1} {total+=$3; if(total>268435456 || NR>2048) exit 1}'
mkdir "$work/package"
timeout 30 tar -xzf "$work/$asset" --no-same-owner --no-same-permissions -C "$work/package"
grep -Eq '"commit": "'"${tag#vps-}"'[a-f0-9]{28}"' "$work/package/BUILD.json" || { echo 'Release source revision mismatch' >&2; exit 1; }
chmod 755 "$work/package/passgo"
"$work/package/passgo" server-admin install --package "$work/package"
echo "PassGo $tag installed. Shortcut: sudo pg"
if ((menu)); then /usr/local/bin/pg; fi
