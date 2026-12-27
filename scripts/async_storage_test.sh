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
    '    printf "#include \"%s\"\n" "$arg" "$OPAL_STORAGE_TESTS/async_rc_audit.c" "$OPAL_STORAGE_TESTS/${OPAL_STORAGE_AUDIT:-async_storage}.c" >audit.c' \
    '    arg=audit.c' \
    '  fi' \
    '  args+=("$arg")' \
    'done' \
    'wrap=--wrap=main,--wrap=poll,--wrap=read,--wrap=fread,--wrap=fdopen,--wrap=rename,--wrap=unlink,--wrap=opal_async_child_cancelled' \
    'if [[ ${OPAL_STORAGE_AUDIT:-} == async_file_copy ]]; then wrap=--wrap=opal_async_child_cancelled,--wrap=opal_std_file_close; fi' \
    'exec "$OPAL_REAL_CC" -no-pie -fsanitize=address,undefined -fno-omit-frame-pointer -Wl,"$wrap",--wrap=fwrite,--wrap=fclose "${args[@]}"' >cc
chmod +x cc
PATH="$tmp:$PATH" timeout 30 "$compiler" build
printf '%065535dë%065535d\n' 1 2 >snapshot
printf 'saved: ' >expected
printf '%065535dë%065535d\n' 1 2 >>expected
timeout 15 target/program snapshot destination >actual 2>log || { head -50 log; exit 1; }
cmp expected actual
cmp expected destination
status=0
STOP_STORAGE_DELIVERY=1 timeout 15 target/program snapshot destination >receipt 2>late || status=$?
[[ $status == 1 && ! -s receipt ]] || { head -40 late; exit 1; }
cmp expected destination
for report in log late; do
    awk 'NR==1 && $0==(FILENAME=="log" ? "SupervisorFailure" : "Opalescent: async entry cancelled") {primary++}
         /^  Suppressed: FilesystemFullError$/ && NR==2 {rename++}
         /^    Suppressed: PermissionDeniedError$/ && NR==3 {cleanup++}
         /Suppressed:/ {notes++}
         /^async RC audit passed$/{rc++}
         END{exit !(primary==1 && rename==1 && cleanup==1 && notes==2 && rc==1)}' "$report" || { head -40 log late; exit 1; }
done
for pattern in 'destination.tmp.*' '.opa.*' '_opa.*'; do
    if compgen -G "$pattern" >/dev/null; then exit 1; fi
done
awk '/^storage owners retired$/{owners++} /^async RC audit passed$/{rc++} END{exit !(owners==1 && rc==1)}' log || { head -50 log; exit 1; }
echo 'Storage: scoped lanes, late close failure, read/write stops and both replacement commit boundaries balanced'

mkdir copy
cd copy
cp -r "$root/test-projects/async-file-copy/"{opal.toml,src} .
PATH="$tmp:$PATH" OPAL_STORAGE_AUDIT=async_file_copy timeout 30 "$compiler" build
printf 'report' >source
copy_case() {
    local fault=$1 destination=$2 status=$3 owners=$4 expected=$5 actual=0
    FILE_FAULT=$fault timeout 10 target/program source "$destination" >receipt 2>log || actual=$?
    if [[ $actual != "$status" ]] || ! printf '%s' "$expected" | cmp - receipt ||
        ! awk -v n="$owners" '$0=="scoped files closed: " n {closed++} /^async RC audit passed$/{rc++} END{exit !(closed==1 && rc==1)}' log; then
        echo "$fault: status $actual"; head -40 receipt log; exit 1
    fi
}
copy_case success destination 0 2 $'copied 6\n'
cmp source destination
copy_case reader . 0 1 $'IsADirectoryError\ntotal 1\nsuppressed ReadFailureError\n'
copy_case closes destination 0 2 $'WriteFailureError\ntotal 1\nsuppressed ReadFailureError\n'
copy_case all destination 0 2 $'FilesystemFullError\ntotal 2\nsuppressed WriteFailureError\nsuppressed ReadFailureError\n'
copy_case late-reader destination 1 1 ''
copy_case late-writer destination 1 2 ''
late_failure() {
    FAIL_LATE_CLOSE=1 copy_case "$1" destination 1 "$2" ''
    awk -v failure="$3" '/^Opalescent: async entry cancelled$/{cancelled++}
        /^  Suppressed: /{notes++; if ($2 == failure) correct++}
        END {exit !(cancelled==1 && notes==1 && correct==1)}' log || { head -40 log; exit 1; }
}
late_failure late-reader 1 ReadFailureError
late_failure late-writer 2 WriteFailureError
echo 'File copy: displaced receipt, reverse close, suppressed failures and both late acquisitions balanced'
