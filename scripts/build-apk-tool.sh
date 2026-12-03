#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
source="$PWD/target/apk-tools"
if [[ ! -d "$source/.git" ]]; then git clone --no-checkout https://github.com/alpinelinux/apk-tools.git "$source"; fi
git -C "$source" checkout --detach b5a31c0d865342ad80be10d68f1bb3d3ad9b0866
meson setup "$source/build" "$source" -Ddocs=disabled -Dhelp=disabled -Dtests=disabled -Dlua=disabled -Dpython=disabled --default-library=static
meson compile -C "$source/build"
