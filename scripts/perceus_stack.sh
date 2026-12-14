#!/usr/bin/env bash
# Exercise the real project object path. Heap counters cannot see loop allocas.
set -euo pipefail
opal=$(realpath "${1:-target/debug/opalescent}")
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
cp -R test-projects/perceus-record-loop/{opal.toml,src,tests} "$tmp/"
"$opal" test --root "$tmp" > "$tmp/native-result"
grep -F '1 passed, 0 flaky, 0 failed' "$tmp/native-result"
cd "$tmp"
# Keep the ordinary fixture's short inventory checkpoints unchanged.
source_text=$(<src/main.op)
source_text=${source_text/'i < 1000:'/'i < 1000000:'}
printf '%s\n' "${source_text/'i % 250)'/'i % 250000)'}" > src/main.op
"$opal" build
(ulimit -c 0; ulimit -s 1024; exec target/program) > progress
diff -u <(printf '%s\n' 250000 500000 750000 1000000) progress
