#!/usr/bin/env bash
# Compare the ordinary application first, then audit the same transfer lanes in C.
set -euo pipefail
cd "$(dirname "$0")/.."
root=$PWD
compiler=${OPAL_COMPILER:-$root/target/debug/opalescent}
ulimit -c 0
scratch=$(mktemp -d)
trap 'rm -rf "$scratch"' EXIT

cp -R test-projects/async-worker-bytes/{opal.toml,src} "$scratch/"
(
    cd "$scratch"
    timeout --kill-after=2s 30s "$compiler" build
    timeout --kill-after=2s 10s target/program 2>ordinary.err | tee ordinary.out >/dev/null
    [[ ! -s ordinary.err ]]
    printf '%s\n' '000a00ff0a' "invalid digit 'i' in input" \
        '000a00ff0a' "invalid digit 'i' in input" | diff -u - ordinary.out
)

export ASAN_OPTIONS=detect_leaks=1:halt_on_error=1
export UBSAN_OPTIONS=halt_on_error=1
flags=(-std=gnu11 -pthread -g -fsanitize=address,undefined -fno-omit-frame-pointer -UNDEBUG
    -Werror=implicit-function-declaration -Werror=return-type)
timeout --kill-after=2s 30s cc "${flags[@]}" -ffunction-sections -Wl,--gc-sections -no-pie \
    tests/async_worker_bytes.c runtime/opal_rc.c runtime/opal_string.c \
    -Wl,--wrap=opal_rc_alloc_tracked,--wrap=opal_std_rc_alloc_bytes_buffer,--wrap=opal_rc_inc,--wrap=opal_rc_dec \
    -o "$scratch/probe" -ldl -lm
timeout --kill-after=2s 15s "$scratch/probe" >"$scratch/audit.out" 2>"$scratch/audit.err" || { head -60 "$scratch/audit.err" >&2; exit 1; }
[[ ! -s $scratch/audit.err ]]
printf '%s\n' 'Bytes copies and shared backing preserve values and checked errors with domain-local RC' | diff -u - "$scratch/audit.out"
head -1 "$scratch/audit.out"
