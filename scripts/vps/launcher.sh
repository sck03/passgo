#!/bin/sh
set -eu
IFS= read -r version < /opt/passgo-vps/current || [ -n "$version" ]
case "$version" in ''|*[!a-f0-9]*) echo 'Invalid PassGo installation' >&2; exit 1;; esac
[ "${#version}" = 40 ] || exit 1
exec "/opt/passgo-vps/releases/$version/passgo" server-admin "$@"
