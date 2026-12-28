#!/usr/bin/env bash
# Run the ordinary fixture, then audit LLVM objects supplied by the Rust test.
set -euo pipefail
ulimit -c 0
root=$(cd "$(dirname "$0")/.." && pwd)
compiler=${OPAL_COMPILER:-$root/target/debug/opalescent}
scratch=$(mktemp -d)
trap 'rm -rf "$scratch"' EXIT

cp -R "$root/test-projects/async-threaded-grace/"{opal.toml,src} "$scratch/"
cd "$scratch"
run_bounded() {
    timeout --verbose --kill-after=2s "$@"
}

check_output() {
    # Use a pipe: async stdout rejects a sink it cannot make nonblocking.
    run_bounded 10s "$1" 2>run.err | tee run.out >/dev/null || { head -60 run.err >&2; return 1; }
    printf '%s\n' 'worker cleanup: input 42' 'group joined' | diff -u - run.out
}

check_audit_markers() {
    local grace='worker observed late group grace before scheduler stop'
    local balance='async RC audit passed'
    # Default-priority destructors may run in either order. Require exactly
    # one of each complete line and no other stderr output.
    if cmp -s <(printf '%s\n' "$grace" "$balance") run.err; then return; fi
    printf '%s\n' "$balance" "$grace" | diff -u - run.err
}

if (($#)); then
    # Capture the compiler's actual runtime and headers while letting this
    # first, ordinary executable link with no instrumentation at all.
    export GRACE_REAL_CC=$(command -v cc) GRACE_RUNTIME="$scratch/runtime"
    mkdir driver
    printf '%s\n' '#!/usr/bin/env bash' 'set -eu' \
        'for arg in "$@"; do' \
        '    if [[ $arg == */opal_runtime.c ]]; then cp -R "${arg%/*}" "$GRACE_RUNTIME"; fi' \
        'done' 'exec "$GRACE_REAL_CC" "$@"' >driver/cc
    chmod +x driver/cc
    PATH="$scratch/driver:$PATH" run_bounded 90s "$compiler" build
else
    run_bounded 90s "$compiler" build
fi
check_output target/program
# A normal compiler-produced executable has no audit barrier or wrappers.
[[ ! -s run.err ]]
nm target/program >symbols
if awk '$NF ~ /^__wrap_/ || $NF == "shutdown_after_checkpoint" { found=1 } END { exit !found }' symbols; then
    echo 'audit symbols in ordinary executable' >&2
    exit 1
fi

if (($#)); then
    export ASAN_OPTIONS=detect_leaks=1:halt_on_error=1
    export UBSAN_OPTIONS=halt_on_error=1
    printf '#include "%s"\n#include "%s"\n' "$GRACE_RUNTIME/opal_runtime.c" \
        "$root/tests/async_worker_grace.c" >audit.c
    flags=(-pthread -fsanitize=address,undefined -fno-omit-frame-pointer)
    run_bounded 30s "$GRACE_REAL_CC" "${flags[@]}" -UNDEBUG -Werror=return-type -c audit.c -o audit.o
    wraps=(--wrap=opal_std_group_shutdown_gracefully --wrap=clock_gettime
        --wrap=opal_async_helper_poll --wrap=opal_async_take_helper_stop)
    for object in "$@"; do
        run_bounded 30s "$GRACE_REAL_CC" "${flags[@]}" -no-pie "$object" audit.o \
            "${wraps[@]/#/-Wl,}" -ldl -lm -o audited
        check_output ./audited
        check_audit_markers
        printf '%s: late group grace, ASan/LSan/UBSan and RC balance passed\n' "${object##*/}"
    done
fi
