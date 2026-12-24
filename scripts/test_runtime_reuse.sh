#!/usr/bin/env bash
# Count compiler inputs, not elapsed time. Only the Linux libtest binary
# should reuse native-worker objects. Every case needs its own fresh registry.
set -euo pipefail
cd "$(dirname "$0")/.."
exe=${1:?expected the library test executable}
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
REAL_CC=$(command -v cc)
export REAL_CC CALLS="$tmp/calls" FAIL_ONCE="$tmp/fail-once"
tee "$tmp/cc" >/dev/null <<'DRIVER'
#!/usr/bin/env bash
set -eu
for arg in "$@"; do
    case "$arg" in
        */opal_runtime.c) echo runtime >> "$CALLS" ;;
        */opal_testing_worker.c)
            echo worker >> "$CALLS"
            if [[ -f $FAIL_ONCE ]]; then
                rm "$FAIL_ONCE"
                echo worker-compile-probe >&2
                exit 17
            fi ;;
        */native-registry.c) echo registry >> "$CALLS" ;;
        */native-tests.o) echo fixture >> "$CALLS" ;;
        */opal_runtime.o) if [[ " $* " != *" -c "* ]]; then echo linked >> "$CALLS"; fi ;;
    esac
done
exec "$REAL_CC" "$@"
DRIVER
chmod +x "$tmp/cc"
export PATH="$tmp:$PATH"
: > "$CALLS"
"$exe" --test-threads=1 string_at_runtime_returns_first_scalar_for_index_zero array_at_runtime_returns_first_element_for_index_zero
awk '$1=="runtime" {r++} $1=="linked" {l++} END {
    print r+0, "ordinary runtime compiles,", l+0, "links"; exit !(r==1 && l==2)
}' "$CALLS"
cases=(built_worker_selects_independent_examples_from_one_native_executable
       native_workers_execute_imported_generic_functions_with_distinct_concrete_types)
for threads in 1 2; do
    : > "$CALLS"
    "$exe" --test-threads="$threads" "${cases[@]}"
    awk '{n[$1]++} END {
        print n["runtime"], "runtime,", n["worker"], "worker,", n["registry"], "registries,", n["fixture"], "fixtures"
        exit !(n["runtime"]==1 && n["worker"]==1 && n["registry"]==2 && n["fixture"]==2)
    }' "$CALLS"
done
: > "$CALLS"
: > "$FAIL_ONCE"
if "$exe" --test-threads=1 "${cases[@]}" >"$tmp/retry" 2>&1; then
    echo 'expected the injected worker compilation to fail' >&2
    exit 1
fi
awk '/worker-compile-probe/ {diagnostic=1} /1 passed; 1 failed/ {retried=1}
     END {exit !(diagnostic && retried)}' "$tmp/retry" || { head -35 "$tmp/retry"; exit 1; }
awk '$1=="worker" {w++} $1=="registry" {r++} END {exit !(w==2 && r==1)}' "$CALLS"
