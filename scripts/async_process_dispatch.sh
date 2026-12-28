#!/usr/bin/env bash
# Link the generated-thunk ABI stand-ins only into disposable test executables.
set -euo pipefail
cd "$(dirname "$0")/.."
ulimit -c 0
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
flags=(-std=gnu11 -ffunction-sections -fdata-sections -Werror=return-type -pthread
       -fsanitize=address,undefined -fno-omit-frame-pointer -no-pie)
export ASAN_OPTIONS=detect_leaks=1:halt_on_error=1 UBSAN_OPTIONS=halt_on_error=1
build() {
    local output=$1
    shift
    cc "${flags[@]}" "$@" tests/async_process_dispatch.c runtime/opal_isolated.c \
        runtime/opal_isolated_service.c runtime/opal_rc.c runtime/opal_string.c -Wl,--gc-sections -ldl -lm -o "$tmp/$output"
}
build dispatch
report=$(timeout 15 "$tmp/dispatch")
printf '%s\n' "$report"
# The reserved argument may not reach ordinary main when entries exist.
if [[ $report == 'process dispatch: registered entries, owned values, checked replies and stop passed' ]]; then
    status=0
    timeout 5 "$tmp/dispatch" --opal-isolated-child-v1 3>&- 4>&- >"$tmp/out" || status=$?
    [[ $status == 1 && ! -s $tmp/out ]]
else
    [[ $report == 'process dispatch: ordinary main without entries' ]]
fi
build empty -DOPAL_DISPATCH_TEST_NO_ENTRIES
timeout 5 "$tmp/empty" --opal-isolated-child-v1 3>&- 4>&-
build checked -DOPAL_CHECKED_IMAGE
timeout 5 "$tmp/checked" --opal-isolated-child-v1 3>&- 4>&-
