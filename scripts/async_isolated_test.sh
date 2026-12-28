#!/usr/bin/env bash
# Standalone real-process probes, with no test controls linked to production.
set -euo pipefail
cd "$(dirname "$0")/.."
tmp=$(mktemp -d "${TMPDIR:-/tmp}/process-isolated.XXXXXXXX")
trap 'rm -rf "$tmp"' EXIT
flags=(-std=c11 -Wall -Wextra -Werror -fsanitize=address,undefined -fno-omit-frame-pointer -no-pie)
cc "${flags[@]}" -DOPAL_ENABLE_INTERNAL_TESTING -ffunction-sections tests/async_isolated_value.c \
    runtime/opal_rc.c runtime/opal_string.c \
    -Wl,--gc-sections,--wrap=opal_test_malloc_for_test,--wrap=opal_test_calloc_for_test -o "$tmp/value"
ASAN_OPTIONS=detect_leaks=1:halt_on_error=1 UBSAN_OPTIONS=halt_on_error=1 timeout 15 "$tmp/value"
printf '%s\n' 'async-isolated: bounded value codec and rollback passed'
cc "${flags[@]}" tests/async_isolated_launch.c -o "$tmp/launch"
timeout 15 "$tmp/launch"
printf '%s\n' 'async-isolated: allowlisted launch passed'
cc "${flags[@]}" tests/async_isolated_supervisor.c runtime/opal_isolated.c runtime/opal_isolated_child.c \
    -Wl,--wrap=kill,--wrap=waitpid -o "$tmp/supervisor"
timeout 15 "$tmp/supervisor"
printf '%s\n' 'async-isolated: bounded IPC, cancellation, failures and reap passed'
