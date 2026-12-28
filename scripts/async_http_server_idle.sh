#!/usr/bin/env bash
# Audit server deadlines using an ordinary generated program and a separate
# socketpair executable with a linker-only entry point.
set -euo pipefail
ulimit -c 0
root=$(cd "$(dirname "$0")/.." && pwd)
compiler=${OPAL_COMPILER:-$root/target/debug/opalescent}
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
export OPAL_REAL_CC=$(command -v cc) OPAL_HTTP_TESTS="$root/tests"
export ASAN_OPTIONS=detect_leaks=1:halt_on_error=1:exitcode=86 LSAN_OPTIONS=exitcode=86 UBSAN_OPTIONS=halt_on_error=1:exitcode=86
printf '%s\n' '#!/usr/bin/env bash' 'set -eu' 'args=()' \
    'for arg in "$@"; do' \
    '  if [[ $arg == */opal_runtime.c ]]; then' \
    '    printf "#include \"%s\"\n#include \"%s/async_rc_audit.c\"\n" "$arg" "$OPAL_HTTP_TESTS" >audit.c' \
    '    if [[ ${CHECK_RESPONSE:-} == 1 ]]; then' \
    '      printf "#include \"%s/async_http_response_idle.c\"\n" "$OPAL_HTTP_TESTS" >>audit.c' \
    '      args+=(-Wl,--wrap=main)' \
    '    fi' \
    '    arg=audit.c' \
    '  fi' \
    '  args+=("$arg")' \
    'done' \
    'exec "$OPAL_REAL_CC" -no-pie -fsanitize=address,undefined -fno-omit-frame-pointer "${args[@]}"' >"$tmp/cc"
chmod +x "$tmp/cc"
export PATH="$tmp:$PATH"
if [[ $# == 0 ]]; then set -- body response; fi
for fixture in "$@"; do
    mkdir "$tmp/$fixture"
    cd "$tmp/$fixture"
    cp -r "$root/test-projects/async-http-server/"{opal.toml,src} .
    case "$fixture" in
        body)
            CHECK_RESPONSE=0 timeout -k 2 45 "$compiler" build
            timeout -k 2 20 python3 "$OPAL_HTTP_TESTS/async_http_server.py" --audit
            ;;
        response)
            CHECK_RESPONSE=1 timeout -k 2 45 "$compiler" build
            timeout -k 2 8 target/program 2>audit.log || {
                status=$?
                printf 'HTTP response idle probe exited %s\n' "$status" >&2
                head -60 audit.log >&2
                exit "$status"
            }
            printf 'async RC audit passed\n' | cmp - audit.log
            ;;
        *) exit 2 ;;
    esac
done
