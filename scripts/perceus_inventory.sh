#!/usr/bin/env bash
# Link the compiler's actual project objects to the instrumented C runtime.
set -euo pipefail
ulimit -c 0
root=$(cd "$(dirname "$0")/.." && pwd)
cd "$root"
opal=${1:-$root/target/debug/opalescent}
fixtures=$root/tests/integration_e2e/fixtures
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
unset LSAN_OPTIONS
export ASAN_OPTIONS=detect_leaks=1:halt_on_error=1
runner=()
cc=${CC:-clang}
flags=(-g -std=gnu11 -DOPAL_ENABLE_INTERNAL_TESTING -I"$root/runtime" -fno-omit-frame-pointer)
if command -v "$cc" >/dev/null; then
    flags+=(-fsanitize=address,leak)
else
    command -v valgrind >/dev/null
    cc=cc
    runner=(valgrind --leak-check=full --errors-for-leak-kinds=all --error-exitcode=125)
fi
(
    cd "$tmp"
    "$cc" "${flags[@]}" -c "$root"/runtime/opal_{runtime,error,io,print,rng,parse,string,bytes,rc,fs}.c
    ar rcs runtime.a opal*.o
)
link() {
    "$cc" "${flags[@]}" -no-pie "$@" "$tmp/runtime.a" -ldl -o "$tmp/probe"
}
link "$fixtures/parse_identity.c"
"${runner[@]}" "$tmp/probe"
link "$fixtures/perceus_runtime.c"
for mode in leaf strings builder observers; do "${runner[@]}" "$tmp/probe" "$mode"; done
expect_failure() {
    if "${runner[@]}" "$tmp/probe" "$1" >"$tmp/control" 2>&1; then
        echo "negative control $1 did not fail" >&2; exit 1
    fi
    grep -Eq "$2" "$tmp/control" || { head -40 "$tmp/control"; exit 1; }
}
expect_failure leak-control 'LeakSanitizer: detected memory leaks|definitely lost: [1-9]'
expect_failure invalid-history 'invalid free history'
expect_failure bytes-oom 'out of memory: failed to allocate Bytes'
echo 'Runtime modes and negative controls passed'

project() {
    local name=$1 expected=$2 dir=$tmp/$1
    mkdir -p "$dir"
    cp -R "test-projects/$name/"{src,opal.toml} "$dir/"
    (cd "$dir" && "$opal" build >"$tmp/build" 2>&1) || { head -50 "$tmp/build"; exit 1; }
    local extra=()
    if [[ $name == perceus-host-observer ]]; then
        extra=(-I"$root" "$fixtures/perceus_host_observer.c")
    fi
    if [[ $name == perceus-resource-errors ]]; then
        extra=(-DCHECK_FS_ERRORS -Wl,--wrap=read_contents_sync,--wrap=read_metadata_sync,--wrap=list_directory_sync)
    fi
    if [[ $name == perceus-split-guard ]]; then
        extra=(-DCHECK_SPLIT -Wl,--wrap=opal_array_alloc)
    fi
    case $name in
        perceus-split-guard|perceus-resource-errors|perceus-record-reuse|perceus-string-assignment|perceus-weak-upgrade)
            extra+=("$fixtures/perceus_faults.c" -Wl,--wrap=opal_rc_alloc,--wrap=opal_rc_alloc_reusing,--wrap=opal_string_alloc,--wrap=opal_weak_alloc) ;;
    esac
    link "${extra[@]}" "$dir"/target/module*.o "$fixtures/perceus_inventory.c" \
        -Wl,--wrap=main,--wrap=print_int64,--wrap=malloc,--wrap=calloc,--wrap=realloc,--wrap=free,--wrap=strdup,--wrap=getcwd,--wrap=realpath
    echo "Checking $name"
    # The path showcase uses repository-relative paths; resource-loop reads its own manifest.
    local cwd=$dir
    if [[ $name == fs-path-manipulation ]]; then cwd=$root; fi
    (cd "$cwd" && "${runner[@]}" "$tmp/probe") >"$tmp/out" 2>"$tmp/report" || {
        head -60 "$tmp/report"; exit 1;
    }
    grep -Fxq -- "$expected" "$tmp/out" || { head "$tmp/out"; exit 1; }
    grep '^inventory:' "$tmp/report"
    if [[ $name == perceus-split-guard ]]; then
        grep -Fxq 'probe 2' "$tmp/out"
        OPAL_FAIL=split "${runner[@]}" "$tmp/probe" >"$tmp/recovered"
        grep -Fxq 'probe 1' "$tmp/recovered"
        grep -Fxq '2 0' "$tmp/recovered"
    fi
    local fault
    for fault in "${@:3}"; do
        OPAL_FAIL=$fault expect_failure "$fault" 'Runtime error: out of memory creating managed value'
    done
    if [[ $name == perceus-donor-extent || $name == perceus-donor-choice ]]; then
        grep -Fxq 'kind=2 allocations=2' "$tmp/report"
    fi
    if [[ $name == perceus-donor-extent ]]; then grep -Fxq 'kind=1 allocations=2' "$tmp/report"; fi
    if [[ $name == perceus-shared-retirement ]]; then grep -Fxq 'kind=2 allocations=1' "$tmp/report"; fi
    if [[ $name == perceus-argument-loop ]]; then grep -Fxq 'kind=2 allocations=1002' "$tmp/report"; fi
    if [[ $name == perceus-resource-loop ]]; then
        for k in 1 2 3 4 5 6 8; do grep -q "^kind=$k allocations=" "$tmp/report"; done
        grep -Fxq 'kind=9 allocations=2000' "$tmp/report"
        grep -Fxq 'kind=10 allocations=1000' "$tmp/report"
    elif [[ $name == perceus-resource-errors ]]; then
        grep -Fxq 'kind=7 allocations=3000' "$tmp/report"
    fi
}
# A non-CLI entry is invoked only through its typed host ABI. Exercise both
# object writers, checking expiration at return in the host itself.
cp -R test-projects/perceus-host-entry/{src,opal.toml} "$tmp/"
(cd "$tmp" && "$opal" build && "$opal" src/main.op)
for object in "$tmp"/target/module_0.o "$tmp"/target/program.o; do
    link -I"$root" -DCHECK_HOST_ENTRY -Wl,--wrap=main "$object" "$fixtures/perceus_host_observer.c"
    "${runner[@]}" "$tmp/probe" > "$tmp/host-entry"
    grep -Fxq 'still live: host' "$tmp/host-entry"
done
project perceus-host-observer 'still live: host'
project perceus-append-projection 'other 1: child 42 / other 8: child 42'
project perceus-reborrow-observer 'root 43'
project perceus-append-observer 'child 42'
project perceus-donor-extent 'next5'
project perceus-shared-retirement '4'
project perceus-late-observer 'child 42 root 43'
project perceus-donor-choice 'one 1 new 3'
project perceus-borrowed-args '2 42 1'
project perceus-break-shares '2 2 2'
project perceus-managed-filter 'kept 42'
project perceus-pair-consumers 'second 1'
grep -Fxq 'second 2' "$tmp/out"
[[ $(grep -Fxc 'first 2' "$tmp/out") == 2 ]]
project perceus-callbacks '11 12 word 42 seed 1 seed 1234'
project perceus-split-guard '2 0'
project perceus-managed-zip 'left 1 right 2'
grep -Fxq 'third 3' "$tmp/out"
grep -Fxq '0' "$tmp/out"
project perceus-clear-pop '0 0 1 after 2'
project perceus-receiver-effects '11 12 o 77'
OPAL_CHECK_BATCHES=1 project perceus-module-teardown 'cached 42'
grep -Fxq 'kind=2 allocations=1' "$tmp/report"
project perceus-weak-child 'child 42'
grep -Fxq 'kind=11 allocations=1' "$tmp/report"
OPAL_CHECK_BATCHES=1 project perceus-resource-errors 3000
OPAL_CHECK_BATCHES=1 project perceus-assignment-loop 'index=999'
grep -Fxq 'hello' "$tmp/out"
OPAL_CHECK_BATCHES=1 project perceus-record-loop 1000
OPAL_CHECK_BATCHES=1 project perceus-argument-loop 2000
OPAL_CHECK_BATCHES=1 project perceus-resource-loop 6000
project bytes-hex-roundtrip 'slice: deadbeef'
project fs-path-manipulation 'passed 50/50'
project compiler-owned-string-semantics 'product=product'

# Complement the E2E suite's exact output and reuse tuples with a separate
# backing-storage check, including the private prefix and raw C allocations.
project perceus-array-assignment '11 12'
project perceus-array-operands '5 1 removed:7'
project perceus-array-reuse '11 22 21 32 41'
project perceus-borrowed-parameters '42 2'
project perceus-branch-liveness 33
project perceus-call-operand-lifetime '11 101'
project bytes-count '3 2 0 2'
project perceus-deep-structure 32768
project perceus-discarded-results discarded
project perceus-functional-append '4 5 5'
project perceus-guard-array '1 1'
project perceus-condition-exit -1
project perceus-guard-expression-owners 'replace:8'
for expected in 'fallback:7 f a 1 1' 'a' 'f' 'iter: fallback:7'; do grep -Fxq "$expected" "$tmp/out"; done
project perceus-iterator-owners 'stop:6'
project perceus-large-variant '1 10 52'
project perceus-observable-fallback 'string: old:7 new:8'
project perceus-owned-array-parameters '11 12 31'
project perceus-owned-call-arguments 7
project perceus-owned-products 'child: 14 22 92'
project perceus-owned-sums 17
project perceus-record-reuse 'record: 2 52' nominal reuse
project perceus-return-owners -1
project perceus-shadowed-owners 42
project perceus-string-assignment 'self:9' interpolation
project perceus-string-reuse 'new:23'
project perceus-sum-reuse 'managed:22'
project perceus-weak-nominal 'live: 1 2'
project perceus-weak-strings 'live: managed 43'
project perceus-weak-subjects WeakReferenceExpiredError
project perceus-weak-upgrade 'live: 2' weak
