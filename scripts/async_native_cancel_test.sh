#!/usr/bin/env bash
# Inject stop only at the link boundary. The generated driver must return a
# native failure identity, not success from the zero-filled application slot.
set -euo pipefail
root=$(cd "$(dirname "$0")/.." && pwd)
compiler=${OPAL_COMPILER:-$root/target/debug/opalescent}
. "$root/scripts/async_native_fixture.sh"
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
ulimit -c 0
export OPAL_REAL_CC=$(command -v cc)
export OPAL_STOP_SOURCE="$tmp/stop.c"
printf '%s\n' '#include <stdint.h>' 'extern void opal_async_request_stop(void *);' \
    'extern void __real_opal_async_run_virtual(void *);' \
    'void __wrap_opal_async_run_virtual(void *task) {' \
    '    opal_async_request_stop(task);' '    __real_opal_async_run_virtual(task);' '}' >"$OPAL_STOP_SOURCE"
printf '%s\n' '#!/usr/bin/env bash' \
    'exec "$OPAL_REAL_CC" "$@" "$OPAL_STOP_SOURCE" -Wl,--wrap=opal_async_run_virtual' >"$tmp/cc"
chmod +x "$tmp/cc"
export PATH="$tmp:$PATH"
for case in callback world; do
    status=0
    run_native_fixture "$tmp" 20 "$compiler" "$root/test-projects/async-$case" >"$tmp/log" 2>&1 || status=$?
    output=$(<"$tmp/log")
    if [[ $status != 2 || $output != *'async test callback cancelled'* || $output != *'2 failed'* ]]; then
        printf '%s\n' "$output" >&2; exit 1
    fi
    if [[ $case == world ]]; then
        # Setup, before, interrupted body, after, cleanup in each attempt.
        actual=$(awk '/attempt 1 callback/ { print $6, $7 }' "$tmp/log")
        expected=$(printf '2 passed\n3 passed\n4 infrastructure_failed\n5 passed\n6 passed\n%.0s' 1 2)
        [[ $actual == "$expected" ]] || { printf '%s\n' "$output" >&2; exit 1; }
    fi
    echo "native $case cancellation: both attempts reported failure and unwound"
done
