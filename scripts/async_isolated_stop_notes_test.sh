#!/usr/bin/env bash
# Exercise the generated isolated entry, cooperative stop, and timeout report.
# Only the disposable fixture link sees the readiness/clock audit.
set -euo pipefail
ulimit -c 0
root=$(cd "$(dirname "$0")/.." && pwd)
compiler=$(realpath "${OPAL_COMPILER:-$root/target/debug/opalescent}")
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
export OPAL_REAL_CC=$(command -v cc)
export OPAL_STOP_NOTES_AUDIT="$root/tests/async_isolated_stop_notes.c"
export OPAL_RC_AUDIT="$root/tests/async_rc_audit.c"
export OPAL_STOP_NOTES_TMP="$tmp"
export ASAN_OPTIONS=detect_leaks=1:halt_on_error=1 UBSAN_OPTIONS=halt_on_error=1
unset OPAL_NATIVE_BALANCE

cat >"$tmp/cc" <<'CC'
#!/usr/bin/env bash
set -euo pipefail
args=()
for arg in "$@"; do
    if [[ $arg == */opal_runtime.c ]]; then
        printf '#include "%s"\n#include "%s"\n#include "%s"\n' \
            "$arg" "$OPAL_STOP_NOTES_AUDIT" "$OPAL_RC_AUDIT" >"$OPAL_STOP_NOTES_TMP/audited_runtime.c"
        arg="$OPAL_STOP_NOTES_TMP/audited_runtime.c"
        args+=(-UNDEBUG -no-pie -fsanitize=address,undefined -fno-omit-frame-pointer
            -Wl,--wrap=clock_gettime,--wrap=recv,--wrap=waitpid,--wrap=opal_async_loop_stop
            -Wl,--wrap=opal_async_print_text_async,--wrap=opal_async_run)
    fi
    args+=("$arg")
done
exec "$OPAL_REAL_CC" "${args[@]}"
CC
chmod +x "$tmp/cc"
status=0
negative=$("$compiler" check "$root/test-projects/async-isolated-stop-notes/negative/defer_dependency.op" 2>&1) || status=$?
if [[ $status != 1 || $negative != *'work -> close -> sleep_ms'* || $negative != *'no verified no-spawn contract'* ]]; then
    printf '%s\n' 'unsafe deferred dependency was not rejected with its call path' "$negative" >&2
    exit 1
fi
status=0
negative=$("$compiler" check "$root/test-projects/async-isolated-stop-notes/negative/threaded_defer.op" 2>&1) || status=$?
if [[ $status != 1 || $negative != *'cannot verify worker isolation in work'* ]]; then
    printf '%s\n' 'process cleanup was not rejected for a threaded worker' "$negative" >&2
    exit 1
fi
cp -r "$root/test-projects/async-isolated-stop-notes/"{opal.toml,src} "$tmp/"
cd "$tmp"
PATH="$tmp:$PATH" timeout 90 "$compiler" build
status=0
timeout -k 3 15 target/program >out.log 2>err.log || status=$?
if [[ $status != 0 ]] || ! printf "TimeoutError: 1\ninvalid digit 'c' in input\n" | cmp - out.log || ! awk '
    /^async RC audit passed$/{balanced++}
    /Isolated process outcome unknown.*await timeout/{stopped++}
    /Sanitizer|runtime error:/{bad=1}
    END{exit !(balanced==1 && stopped==1 && !bad)}
' err.log; then
    printf '%s\n' "unexpected isolated stop-note result (exit $status)" "$(<out.log)" "$(<err.log)" >&2
    exit 1
fi
printf '%s\n' 'async-isolated-stop-notes: cooperative child reaped; cleanup failure suppressed on TimeoutError'
