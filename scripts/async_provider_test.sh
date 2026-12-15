#!/usr/bin/env bash
# Exercise RC provider lifetime without relying on a running scheduler.
set -euo pipefail
cd "$(dirname "$0")/.."
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
ulimit -c 0
cc -std=gnu11 -DPROVIDER -shared -fPIC tests/async_provider.c -o "$tmp/provider.so"
cc -std=gnu11 -ffunction-sections -Wl,--gc-sections -fsanitize=address,undefined \
   -no-pie tests/async_provider.c runtime/opal_rc.c runtime/opal_string.c \
   -ldl -lm -o "$tmp/host"
timeout 10 "$tmp/host" "$tmp/provider.so"
