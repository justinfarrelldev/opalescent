#!/usr/bin/env bash
# A corrupted resumer must fail the isolated worker, not claim a test result.
set -euo pipefail
ulimit -c 0
root=$(cd "$(dirname "$0")/.." && pwd)
compiler=${OPAL_COMPILER:-$root/target/debug/opalescent}
. "$root/scripts/async_native_fixture.sh"
project=$root/test-projects/async-leak-report
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
run_native_fixture "$tmp" 30 "$compiler" "$project" >"$tmp/normal" || { head -20 "$tmp/normal"; exit 1; }
awk '/1 passed, 0 flaky, 0 failed/ { ok=1 } END { exit !ok }' "$tmp/normal"
export OPAL_REAL_CC=$(command -v cc) OPAL_LEAK_TMP=$tmp OPAL_LEAK_SOURCE=$root/tests/async_native_leak.c
cat >"$tmp/cc" <<'WRAPPER'
#!/usr/bin/env bash
set -eu
args=()
for arg in "$@"; do
    if [[ $arg == */opal_runtime.c ]]; then
        printf '#include "%s"\n#include "%s"\n' "$arg" "$OPAL_LEAK_SOURCE" >"$OPAL_LEAK_TMP/runtime.c"
        arg=$OPAL_LEAK_TMP/runtime.c
        args+=(-Wl,--wrap=opal_async_run_virtual,--wrap=opal_async_poll_delay)
    fi
    args+=("$arg")
done
exec "$OPAL_REAL_CC" "${args[@]}"
WRAPPER
chmod +x "$tmp/cc"
export PATH="$tmp:$PATH"
for kind in child registration queue retry alarm shield; do
    unset OPAL_TEST_LEAK_QUEUE OPAL_TEST_LEAK_RETRY OPAL_TEST_LEAK_ALARM OPAL_TEST_LEAK_SHIELD
    expected=$kind
    if [[ $kind == child ]]; then
        export OPAL_TEST_LEAK_CHILD=1
        site='leak.test.op:9 — start child'
    else
        unset OPAL_TEST_LEAK_CHILD
        site='leak.test.op:10 — await sleep_ms'
        if [[ $kind == queue ]]; then
            export OPAL_TEST_LEAK_QUEUE=1
            expected=registration
        elif [[ $kind == retry ]]; then
            project=$root/test-projects/async-poll-retry
            export OPAL_TEST_LEAK_RETRY=1
            expected=registration
            site='poll.test.op:10 — expect eventually'
        elif [[ $kind == alarm ]]; then
            project=$root/test-projects/async-repeat-deadline
            export OPAL_TEST_LEAK_ALARM=1
            expected=registration
            site='repeat.test.op:12 — await timeout'
        elif [[ $kind == shield ]]; then
            project=$root/test-projects/async-unhandled-cleanup
            export OPAL_TEST_LEAK_SHIELD=1
            expected=child
            site='cleanup.test.op:13 — await close'
        fi
    fi
    status=0
    run_native_fixture "$tmp" 30 "$compiler" "$project" >"$tmp/log" 2>&1 || status=$?
    output=$(<"$tmp/log")
    if [[ $status != 2 || $output != *infrastructure_failed* || $output != *"live $expected"* ||
          $output != *'owner task #'[1-9]* || $output != *"created at tests/$site"* ||
          $output == *worker_crashed* || $output == *'secret argument'* ]]; then
        printf '%s\n' "$output" >&2
        exit 1
    fi
    echo "native $kind leak: owner and creation site reported"
done
