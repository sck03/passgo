#!/bin/sh
set -eu
# A queued timer delivery must not prune after the forwarding service stopped.
# This read-only guard never starts the service; manual `logs prune` is separate.
systemctl --quiet is-active passgo-server.service || exit 0
IFS= read -r version < /opt/passgo-vps/current || [ -n "$version" ]
case "$version" in ''|*[!a-f0-9]*) exit 1;; esac
[ "${#version}" = 40 ] || exit 1
exec "/opt/passgo-vps/releases/$version/passgo" logs --role server prune
