#!/usr/bin/env bash
set -euo pipefail
if [ "$(readlink /proc/self/ns/net)" = "$2" ]; then
  printf '%s\n' 'Refusing to change ICMP conditions in the host namespace.' >&2
  exit 1
fi
ip link set lo up
sysctl -q -w net.ipv4.icmp_ratelimit=0
exec "$1" --exact refused_udp_targets_end_with_the_original_error_without_anchor_recovery --ignored --nocapture --test-threads=1
