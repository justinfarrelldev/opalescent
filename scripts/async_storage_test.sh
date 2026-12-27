#!/usr/bin/env bash
# Separate executable and RC audit; the source application has no test mode.
set -euo pipefail
ulimit -c 0
root=$(cd "$(dirname "$0")/.." && pwd)
compiler=${OPAL_COMPILER:-$root/target/debug/opalescent}
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
export OPAL_REAL_CC=$(command -v cc) OPAL_STORAGE_TESTS="$root/tests"
export ASAN_OPTIONS=detect_leaks=1:halt_on_error=1:exitcode=86 LSAN_OPTIONS=exitcode=86 UBSAN_OPTIONS=halt_on_error=1:exitcode=86
cd "$tmp"
if [[ ${OPAL_TEST_WINE_WORKSPACE:-0} == 1 ]]; then
    : "${WINEPREFIX:?Use a disposable Wine prefix outside the repository}"
    mkdir workspace
    (
        cd workspace
        x86_64-w64-mingw32-gcc -I"$root/runtime" "$root/tests/async_workspace_windows.c" -o workspace.exe
        timeout 45 wine workspace.exe
        printf saved | cmp - snapshot.odb
    )
fi
cc -std=gnu11 -DPROVIDER -shared -fPIC "$root/tests/async_provider.c" -o provider.so
cp -r "$root/test-projects/async-storage/"{opal.toml,src} .
printf '%s\n' '#!/usr/bin/env bash' 'set -eu' 'args=()' \
    'for arg in "$@"; do' \
    '  if [[ $arg == */opal_runtime.c ]]; then' \
    '    printf "#include \"%s\"\n" "$arg" "$OPAL_STORAGE_TESTS/async_rc_audit.c" "$OPAL_STORAGE_TESTS/async_storage.c" >audit.c' \
    '    arg=audit.c' \
    '  fi' \
    '  args+=("$arg")' \
    'done' \
    'exec "$OPAL_REAL_CC" -no-pie -fsanitize=address,undefined -fno-omit-frame-pointer -Wl,--wrap=main,--wrap=poll,--wrap=read,--wrap=fread,--wrap=fwrite,--wrap=fdopen,--wrap=fclose,--wrap=rename "${args[@]}"' >cc
chmod +x cc
PATH="$tmp:$PATH" timeout 30 "$compiler" build
printf '%065535dë%065535d\n' 1 2 >snapshot
printf 'saved: ' >expected
printf '%065535dë%065535d\n' 1 2 >>expected
timeout 15 target/program snapshot destination >actual 2>log || { head -50 log; exit 1; }
cmp expected actual
cmp expected destination
if compgen -G 'destination.tmp.*' >/dev/null; then exit 1; fi
awk '/^storage owners retired$/{owners++} /^async RC audit passed$/{rc++} END{exit !(owners==1 && rc==1)}' log || { head -50 log; exit 1; }
echo 'Storage: scoped lanes, late close failure, read/write stops and both replacement commit boundaries balanced'
