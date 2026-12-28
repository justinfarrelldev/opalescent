#!/usr/bin/env bash
# Test-only linker hooks: no normal runtime can advance the worker clock.
set -euo pipefail
ulimit -c 0
root=$(cd "$(dirname "$0")/.." && pwd)
compiler=$(realpath "${OPAL_COMPILER:-$root/target/debug/opalescent}")
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
project="$root/test-projects/async-threaded-text"
mkdir "$tmp/plain" "$tmp/audit"
cp -r "$project/"{opal.toml,src} "$tmp/plain/"
cp -r "$project/"{opal.toml,src} "$tmp/audit/"
cd "$tmp/plain"
"$compiler" build
printf '%s\n' '100% é東 -7 250 0 3.250000' '1' > expected
timeout 5 target/program parity > actual 2> plain.log
cmp expected actual
[[ ! -s plain.log ]]
nm target/program > symbols
if awk '$NF ~ /^__wrap_/ { found=1 } END { exit !found }' symbols; then
    echo 'audit symbols in ordinary executable' >&2
    exit 1
fi

export OPAL_REAL_CC=$(command -v cc) OPAL_TEXT_AUDIT="$root/tests/async_worker_text.c"
cat > "$tmp/cc" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
args=()
for arg in "$@"; do
    if [[ $arg == */opal_runtime.c ]]; then
        printf '#include "%s"\n#include "%s"\n' "$arg" "$OPAL_TEXT_AUDIT" > audit.c
        arg=audit.c
        args+=(-Wl,--wrap=main,--wrap=clock_gettime,--wrap=opal_async_take_helper_stop
            -Wl,--wrap=opal_std_string_compare_chunked,--wrap=opal_std_string_interpolate_chunked)
    fi
    args+=("$arg")
done
exec "$OPAL_REAL_CC" -no-pie -fsanitize=address,undefined -fno-omit-frame-pointer "${args[@]}"
EOF
chmod +x "$tmp/cc"
cd "$tmp/audit"
PATH="$tmp:$PATH" "$compiler" build
export ASAN_OPTIONS=detect_leaks=1:halt_on_error=1:exitcode=86 UBSAN_OPTIONS=halt_on_error=1:exitcode=86
printf '%s\n' TimeoutError > expected
printf '%s\n' 'worker text scan unwound' 'async RC audit passed' | sort > expected-audit
for mode in compare measure fill; do
    timeout 5 target/program "$mode" > actual 2> audit.log || { head -40 audit.log; exit 1; }
    cmp expected actual
    sort audit.log > actual-audit
    cmp expected-audit actual-audit
    printf 'worker text: %s deadline unwound and released all owners\n' "$mode"
done
