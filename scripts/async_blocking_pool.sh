#!/usr/bin/env bash
# Standalone Linux runtime audit; neither provider nor barrier is linked into applications.
set -euo pipefail
cd "$(dirname "$0")/.."
ulimit -c 0
scratch=$(mktemp -d)
trap 'rm -rf "$scratch"' EXIT
export ASAN_OPTIONS=detect_leaks=1:halt_on_error=1
export UBSAN_OPTIONS=halt_on_error=1

flags=(-std=gnu11 -pthread -g -fsanitize=address,undefined -fno-omit-frame-pointer -UNDEBUG -Werror=return-type)
timeout --kill-after=2s 30s cc "${flags[@]}" -DBLOCKING_POOL_PROVIDER -shared -fPIC \
    tests/async_blocking_pool.c -o "$scratch/provider.so"
timeout --kill-after=2s 30s cc "${flags[@]}" -ffunction-sections -Wl,--gc-sections -no-pie \
    tests/async_blocking_pool.c -o "$scratch/probe" -ldl -lm

if ! timeout --kill-after=2s 15s "$scratch/probe" "$scratch/provider.so" >"$scratch/out" 2>"$scratch/err"; then
    head -60 "$scratch/err" >&2
    exit 1
fi
printf '%s\n' 'blocking workers saturated, cancelled, joined and drained' | diff -u - "$scratch/out"
printf '%s\n' 'Opalescent: async cancellation report' '  Suppressed: blocking cleanup 0' \
    '  Suppressed: blocking cleanup 1' 'async RC audit passed' | diff -u - "$scratch/err"
printf '%s\n' 'async-blocking-pool: saturation, watchdog, cleanup, provider retirement and sanitizer balance passed'
