#!/usr/bin/env bash
# Explicit real loopback gate. Test-only wrappers never enter ordinary builds.
set -euo pipefail
ulimit -c 0
root=$(cd "$(dirname "$0")/.." && pwd)
compiler=${OPAL_COMPILER:-$root/target/debug/opalescent}
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
export OPAL_REAL_CC=$(command -v cc) OPAL_TCP_TESTS="$root/tests"
export ASAN_OPTIONS=detect_leaks=1:halt_on_error=1:exitcode=86 LSAN_OPTIONS=exitcode=86 UBSAN_OPTIONS=halt_on_error=1:exitcode=86
cd "$tmp"
cp -r "$root/test-projects/async-tcp-accept/"{opal.toml,src,loopback.py} .
printf '%s\n' '#!/usr/bin/env bash' 'set -eu' 'args=()' \
    'for arg in "$@"; do' \
    '  if [[ $arg == */opal_runtime.c ]]; then' \
    '    printf "#include \"%s\"\n" "$arg" "$OPAL_TCP_TESTS/async_rc_audit.c" >audit.c' \
    '    if [[ ${CHECK_ACCEPT:-} == 1 ]]; then' \
    '      printf "#include \"%s\"\n" "$OPAL_TCP_TESTS/async_tcp_accept.c" >>audit.c' \
    '      args+=(-Wl,--wrap=opal_async_child_cancelled,--wrap=__opal_using_cleanup_tcp_close)' \
    '    fi' \
    '    arg=audit.c' \
    '  fi' \
    '  args+=("$arg")' \
    'done' \
    'exec "$OPAL_REAL_CC" -no-pie -fsanitize=address,undefined -fno-omit-frame-pointer "${args[@]}"' >cc
chmod +x cc
CHECK_ACCEPT=1 PATH="$tmp:$PATH" timeout 30 "$compiler" build
for edge in 0 1 2 3; do
    FIXTURE_CANCEL_ACCEPT=$edge timeout 25 python3 loopback.py --audit "$edge" 2>log || { head -60 log; exit 1; }
    awk '/^TCP owners balanced$/{peer++} /^async RC audit passed$/{rc++} END{exit !(peer==1 && rc==1)}' log || { head -60 log; exit 1; }
    echo "TCP accept: balanced at cancellation edge $edge"
done
mkdir echo
cd echo
cp -r "$root/test-projects/async-tcp-echo/"{opal.toml,src,loopback.py} .
CHECK_ACCEPT=0 PATH="$tmp:$PATH" timeout 30 "$compiler" build
timeout 25 python3 loopback.py 2>log || { head -60 log; exit 1; }
awk '/^async RC audit passed$/{rc++} END{exit rc!=1}' log || { head -60 log; exit 1; }
echo 'TCP echo: balanced borrowed and temporary buffers'
