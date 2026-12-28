#!/usr/bin/env bash
# Standalone real-process probes, with no test controls linked to production.
set -euo pipefail
cd "$(dirname "$0")/.."
tmp=$(mktemp -d "${TMPDIR:-/tmp}/process-isolated.XXXXXXXX")
trap 'rm -rf "$tmp"' EXIT
flags=(-std=c11 -Wall -Wextra -Werror -fsanitize=address,undefined -fno-omit-frame-pointer -no-pie)
cc "${flags[@]}" -DOPAL_ENABLE_INTERNAL_TESTING -ffunction-sections tests/async_isolated_value.c \
    runtime/opal_rc.c runtime/opal_string.c \
    -Wl,--gc-sections,--wrap=malloc,--wrap=calloc -o "$tmp/value"
ASAN_OPTIONS=detect_leaks=1:halt_on_error=1 UBSAN_OPTIONS=halt_on_error=1 timeout 15 "$tmp/value"
printf '%s\n' 'async-isolated: bounded value codec and rollback passed'
cc "${flags[@]}" -pthread tests/async_isolated_service.c runtime/opal_isolated_service.c \
    runtime/opal_isolated.c runtime/opal_isolated_child.c \
    -Wl,--wrap=posix_spawn,--wrap=waitpid,--wrap=pthread_create,--wrap=pthread_join \
    -Wl,--wrap=socketpair,--wrap=shutdown,--wrap=clock_gettime -o "$tmp/service"
ASAN_OPTIONS=detect_leaks=1:halt_on_error=1 UBSAN_OPTIONS=halt_on_error=1 timeout 15 "$tmp/service"
cc "${flags[@]}" -DOPAL_CHECKED_IMAGE=1 tests/async_isolated_service.c runtime/opal_isolated_service.c \
    -o "$tmp/service-checked"
timeout 15 "$tmp/service-checked"
printf '%s\n' 'async-isolated: dedicated service admission, stop, reap and no-spawn checked image passed'
cc -std=c11 -Wall -Wextra -Werror -DPROCESS_TASK_PROVIDER -shared -fPIC \
    tests/async_isolated_task.c -o "$tmp/process-provider.so"
cc "${flags[@]}" -pthread -ffunction-sections tests/async_isolated_task.c runtime/opal_isolated_service.c \
    runtime/opal_isolated.c runtime/opal_isolated_child.c runtime/opal_rc.c runtime/opal_string.c \
    -Wl,--gc-sections,--wrap=posix_spawn,--wrap=waitpid,--wrap=clock_gettime,--wrap=recv,--wrap=shutdown -ldl -lm -o "$tmp/task"
ASAN_OPTIONS=detect_leaks=1:halt_on_error=1 UBSAN_OPTIONS=halt_on_error=1 timeout 15 "$tmp/task" "$tmp/process-provider.so"
printf '%s\n' 'async-isolated: owner bridge, checked ABI, captures and stop precedence passed'
cc "${flags[@]}" tests/async_isolated_launch.c -o "$tmp/launch"
timeout 15 "$tmp/launch"
printf '%s\n' 'async-isolated: allowlisted launch passed'
cc "${flags[@]}" tests/async_isolated_supervisor.c runtime/opal_isolated.c runtime/opal_isolated_child.c \
    -Wl,--wrap=kill,--wrap=waitpid -o "$tmp/supervisor"
timeout 15 "$tmp/supervisor"
printf '%s\n' 'async-isolated: bounded IPC, cancellation, failures and reap passed'
