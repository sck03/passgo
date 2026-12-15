#!/bin/sh
# Read-only router observation. Arguments: ingress device, PassGo TUN name, measured PID or -.
# The operator selects the path and runs load separately; this never installs or starts anything.
set -eu
export LC_ALL=C
[ "$#" -eq 3 ] || { echo 'usage: sh sample_direct.sh LAN PASSGO_TUN PID|-' >&2; exit 2; }
device() { case "$1" in ''|.|..|*[!A-Za-z0-9_.-]*) return 1;; esac; [ "${#1}" -le 15 ]; }
device "$1" && device "$2" && [ "$1" != "$2" ] || exit 2
net() {
    base=/sys/class/net/$1
    if [ ! -d "$base" ]; then printf null; return; fi
    index=$(cat "$base/ifindex") || return 1
    rx=$(cat "$base/statistics/rx_bytes") || return 1
    tx=$(cat "$base/statistics/tx_bytes") || return 1
    [ "$index" = "$(cat "$base/ifindex")" ] || return 1
    printf '{"index":%s,"rx":%s,"tx":%s}' "$index" "$rx" "$tx"
}
[ -d "/sys/class/net/$1" ] || exit 2
process=null
if [ "$3" != '-' ]; then
    case "$3" in ''|0*|*[!0-9]*) exit 2;; esac
    identity=$(awk '{sub(/^.*\) /, "");print $20}' "/proc/$3/stat")
    rss=$(awk '$1=="VmRSS:" {print $2}' "/proc/$3/status"); [ -n "$rss" ] || exit 2
    [ "$identity" = "$(awk '{sub(/^.*\) /, "");print $20}' "/proc/$3/stat")" ] || exit 2
    process=$(printf '{"pid":%s,"start":%s,"rss_kib":%s}' "$3" "$identity" "$rss")
fi
core=null
direct=null
if [ -S /var/run/passgo/control.sock ]; then
    snapshot=$(/usr/bin/passgo control --endpoint /var/run/passgo/control.sock status)
    values=$(jsonfilter -s "$snapshot" -e '@.instance' -e '@.generation' -e '@.network_generation' -e '@.application_upload_bytes' -e '@.application_download_bytes' -e '@.upload_bytes_per_second')
    # Keep only the validated identifiers/counters, never the core's raw snapshot.
    set -- "$1" "$2" $values
    [ "$#" -eq 8 ] && [ "${#3}" -eq 32 ] || exit 2
    case "$3" in *[!a-f0-9]*) exit 2;; esac
    for number in "$4" "$5" "$6" "$7" "$8"; do case "$number" in ''|*[!0-9]*) exit 2;; esac; done
    core=$(printf '{"instance":"%s","generation":%s,"network":%s,"up":%s,"down":%s,"limit_Bps":%s}' "$3" "$4" "$5" "$6" "$7" "$8")
    if [ -f /var/run/passgo-owned/capture.sha256 ]; then
        digest=$(cat /var/run/passgo-owned/capture.sha256)
        case "$digest" in *[!a-f0-9]*) exit 2;; esac
        [ "${#digest}" -eq 64 ] || exit 2
        /usr/bin/passgo openwrt verify >/dev/null
        stats=$(/usr/bin/passgo openwrt file-status)
        counters=$(jsonfilter -s "$stats" -e '@.kernel_direct')
        case "$counters" in '{'*'}') ;; *) exit 2;; esac
        [ "$digest" = "$(cat /var/run/passgo-owned/capture.sha256)" ] || exit 2
        direct=$(printf '{"digest":"%s","counters":%s}' "$digest" "$counters")
    fi
fi
cpu=$(awk '$1=="cpu" {total=0; for(i=2;i<=9;i++)total+=$i;printf "[%.0f,%.0f,%.0f]",total,$5+$6,$8;exit}' /proc/stat)
read -r uptime unused < /proc/uptime
boot=$(cat /proc/sys/kernel/random/boot_id); lan=$(net "$1"); tun=$(net "$2")
printf '{"boot":"%s","uptime":%s,"cpu":%s,"lan":%s,"tun":%s,"process":%s,"core":%s,"direct":%s}\n' "$boot" "$uptime" "$cpu" "$lan" "$tun" "$process" "$core" "$direct"
