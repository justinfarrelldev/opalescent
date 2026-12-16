#!/usr/bin/env bash
# Standalone host microbenchmark, not an end-to-end scheduler throughput claim.
set -euo pipefail
root=$(cd "$(dirname "$0")/.." && pwd)
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
printf 'stride,loop_bytes,iterations_per_second,max_sampled_gap_ns,expiry_overshoot_iterations,checksum\n'
for stride in 0 1 8 32 128; do
    nice -n 15 "${CC:-cc}" -std=c11 -Wall -Wextra -Werror -O3 -DSTRIDE=$stride \
        "$root/tests/async_checkpoint_benchmark.c" -o "$tmp/probe" -ldl
    bytes=$(nm -S --radix=d "$tmp/probe" | awk '$4=="work" {print $2 + 0}')
    [[ $bytes -gt 0 ]]
    timeout 10 nice -n 15 "$tmp/probe" "$bytes" | tee -a "$tmp/measurements"
done
# Never compare rates for loops that did different work. An expiry immediately
# following a checkpoint must be noticed by the next batch boundary.
awk -F, '
    NR==1 {reference=$6}
    NF!=6 || $2<=0 || $3<=0 || $6!=reference {bad=1}
    $1>0 && ($4<=0 || $5!=$1-1) {bad=1}
    END {exit (bad || NR!=5)}
' "$tmp/measurements"
