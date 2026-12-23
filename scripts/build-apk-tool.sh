#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
source="$PWD/target/apk-tools"
if [[ ! -d "$source/.git" ]]; then git clone --no-checkout https://github.com/alpinelinux/apk-tools.git "$source"; fi
# apk-tools v3.0.8
git -C "$source" checkout --detach 44dcdfc255c26a4e19a4a27f66a54169cce5ca72
meson setup "$source/build" "$source" -Ddocs=disabled -Dhelp=disabled -Dtests=disabled -Dlua=disabled -Dpython=disabled --default-library=static
meson compile -C "$source/build"
