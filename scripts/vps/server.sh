#!/bin/sh
set -eu
IFS= read -r version < /opt/passgo-vps/current || [ -n "$version" ]
IFS= read -r profile < /etc/passgo-server/current || [ -n "$profile" ]
case "$version:$profile" in *[!a-f0-9:]*) exit 1;; esac
[ "${#version}" = 40 ] && [ "${#profile}" = 32 ] || exit 1
exec "/opt/passgo-vps/releases/$version/passgo" server --config "/etc/passgo-server/profiles/$profile/server.toml"
