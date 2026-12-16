#!/usr/bin/env bash
# Linux: pass the integration_e2e executable from `cargo test --no-run
# --features integration --test integration_e2e`. Count work, not wall time.
set -euo pipefail
cd "$(dirname "$0")/.."
exe=${1:?expected the integration_e2e test executable}
export REAL_CC=$(command -v cc)
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
export CALLS="$tmp/calls" FAIL_ONCE="$tmp/fail-once"
printf '%s\n' '#!/usr/bin/env bash' 'set -eu' \
    'for arg in "$@"; do' \
    '  case "$arg" in' \
    '    */opal_runtime.c)' \
    '      echo runtime >> "$CALLS"' \
    '      if [[ -e $FAIL_ONCE ]]; then rm "$FAIL_ONCE"; echo runtime-probe >&2; exit 17; fi ;;' \
    '    */program.o) echo fixture >> "$CALLS" ;;' \
    '  esac' \
    'done' \
    'exec "$REAL_CC" "$@"' >"$tmp/cc"
chmod +x "$tmp/cc"
export PATH="$tmp:$PATH"
# Each process starts cold. The four different programs must still be linked
# and executed independently, even if two tests request the runtime together.
for threads in 1 2; do
    : > "$CALLS"
    "$exe" --test-threads="$threads" tests::bytes_stdlib::
    awk '$1=="runtime" {r++} $1=="fixture" {f++}
         END {print r+0, "runtime compiles,", f+0, "fixture links"; exit !(r==1 && f==4)}' "$CALLS"
done

# A failed first compile must fail that test, not poison or populate the cache.
: > "$FAIL_ONCE"
: > "$CALLS"
if "$exe" --test-threads=1 tests::bytes_stdlib:: >"$tmp/retry" 2>&1; then
    echo 'expected the injected runtime compile failure' >&2
    exit 1
fi
awk '/runtime-probe/ {diagnostic=1} /3 passed; 1 failed/ {retried=1}
     END {exit !(diagnostic && retried)}' "$tmp/retry" || { head -40 "$tmp/retry"; exit 1; }
awk '$1=="runtime" {r++} $1=="fixture" {f++} END {exit !(r==2 && f==3)}' "$CALLS"
