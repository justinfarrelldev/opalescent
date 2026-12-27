#!/usr/bin/env bash
# Standalone real-process probes, with no test controls linked to production.
set -euo pipefail
cd "$(dirname "$0")/.."
tmp=$(mktemp -d "${TMPDIR:-/tmp}/process-isolated.XXXXXXXX")
trap 'rm -rf "$tmp"' EXIT
flags=(-std=c11 -Wall -Wextra -Werror -fsanitize=address,undefined -fno-omit-frame-pointer -no-pie)
cc "${flags[@]}" tests/async_isolated_launch.c -o "$tmp/launch"
timeout 15 "$tmp/launch"
printf '%s\n' 'async-isolated: allowlisted launch passed'
cc "${flags[@]}" tests/async_isolated_supervisor.c runtime/opal_isolated.c runtime/opal_isolated_child.c \
    -Wl,--wrap=kill,--wrap=waitpid -o "$tmp/supervisor"
timeout 15 "$tmp/supervisor"
printf '%s\n' 'async-isolated: bounded IPC, cancellation, failures and reap passed'
