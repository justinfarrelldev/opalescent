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
awk '
    /^shutdown cleanup pending: task #[1-9][0-9]* resource=blocking worker last progress=turn [1-9][0-9]*$/ {
        if (NR > 2 || seen[$5]++) bad = 1
        reports++
        next
    }
    NR == 3 && $0 == "blocking workers saturated, cancelled, joined and drained" { done = 1; next }
    { bad = 1 }
    END { exit !(NR == 3 && reports == 2 && done && !bad) }
' "$scratch/out" || { head -60 "$scratch/out" >&2; exit 1; }
printf '%s\n' 'Opalescent: async cancellation report' '  Suppressed: blocking cleanup 0' \
    '  Suppressed: blocking cleanup 1' 'async RC audit passed' | diff -u - "$scratch/err"
head -2 "$scratch/out"
printf '%s\n' 'async-blocking-pool: saturation, repeated shutdown reports, cleanup, provider retirement and sanitizer balance passed'
