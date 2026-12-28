#!/usr/bin/env bash
# Run a generated parent and its real isolated child. Install the observation
# hooks only on the temporary fixture's link, never on production artifacts.
set -euo pipefail
ulimit -c 0
root=$(cd "$(dirname "$0")/.." && pwd)
compiler=$(realpath "${OPAL_COMPILER:-$root/target/debug/opalescent}")
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
export OPAL_REAL_CC=$(command -v cc)
export OPAL_CLEANUP_AUDIT="$root/tests/async_isolated_cleanup.c"
export OPAL_RC_AUDIT="$root/tests/async_rc_audit.c"
export OPAL_CLEANUP_TMP="$tmp"
export ASAN_OPTIONS=detect_leaks=1:halt_on_error=1 UBSAN_OPTIONS=halt_on_error=1
unset OPAL_NATIVE_BALANCE

cat >"$tmp/cc" <<'CC'
#!/usr/bin/env bash
set -euo pipefail
args=()
for arg in "$@"; do
    if [[ $arg == */opal_runtime.c ]]; then
        printf '#include "%s"\n#include "%s"\n#include "%s"\n' \
            "$arg" "$OPAL_CLEANUP_AUDIT" "$OPAL_RC_AUDIT" >"$OPAL_CLEANUP_TMP/audited_runtime.c"
        arg="$OPAL_CLEANUP_TMP/audited_runtime.c"
        args+=(-UNDEBUG -no-pie -fsanitize=address,undefined -fno-omit-frame-pointer
            -Wl,--wrap=clock_gettime,--wrap=nanosleep,--wrap=recv,--wrap=posix_spawn
            -Wl,--wrap=shutdown,--wrap=kill,--wrap=waitpid,--wrap=opal_async_print_text_async,--wrap=opal_async_run)
    fi
    args+=("$arg")
done
exec "$OPAL_REAL_CC" "${args[@]}"
CC
chmod +x "$tmp/cc"
cp -r "$root/test-projects/async-isolated-cleanup/"{opal.toml,src} "$tmp/"
cd "$tmp"
PATH="$tmp:$PATH" timeout 90 "$compiler" build
status=0
timeout -k 3 15 target/program >out.log 2>err.log || status=$?
if [[ $status != 0 ]] || ! printf 'TimeoutError\nparent cleanup\n' | cmp - out.log || ! awk '
    /^isolated cleanup audit: grace, SIGKILL, reap, TimeoutError, one parent defer$/{cleanup++}
    /^Opalescent: isolated stop report$/{report++}
    /Isolated process outcome unknown for task .*external effects may have occurred\./{unknown++}
    /^async RC audit passed$/{balanced++}
    /Sanitizer|runtime error:/{bad=1}
    END{exit !(cleanup==1 && report==1 && unknown==1 && balanced==1 && !bad)}
' err.log; then
    printf '%s\n' "unexpected isolated cleanup result (exit $status)" "$(<out.log)" "$(<err.log)" >&2
    exit 1
fi
printf '%s\n' 'async-isolated-cleanup: blocked native child killed after grace and reaped before TimeoutError; parent defer ran once'
