#!/usr/bin/env bash
# Linux/GNU linker: compare identical generated objects with and without donation.
set -euo pipefail
cd "$(dirname "$0")/.."
opal=$(realpath "${1:-target/debug/opalescent}")
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
cp -R test-projects/perceus-array-assignment/{src,opal.toml} "$tmp/"
source_text=$(<"$tmp/src/main.op")
printf '%s\n' "${source_text/'index < 3:'/'index < 1000000:'}" > "$tmp/src/main.op"
(cd "$tmp" && "$opal" build)
cc -no-pie -std=gnu11 -O2 -DOPAL_ENABLE_INTERNAL_TESTING -Iruntime "$tmp"/target/module*.o \
    tests/integration_e2e/fixtures/perceus_benchmark.c \
    runtime/opal_{runtime,error,io,print,rng,parse,string,bytes,rc,fs}.c \
    -Wl,--wrap=main,--wrap=opal_rc_is_reuse_eligible,--wrap=opal_rc_inc,--wrap=opal_rc_dec \
    -ldl -o "$tmp/probe"
for mode in baseline reuse; do
    OPAL_BENCH_MODE=$mode "$tmp/probe" >"$tmp/$mode"
done
diff -u "$tmp/baseline" "$tmp/reuse"
grep -Fxq '1000008 1000009' "$tmp/reuse"
