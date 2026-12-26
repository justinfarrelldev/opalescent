#!/usr/bin/env bash
# Exercise only the aggregate's host reporting, without launching real suites.
set -euo pipefail
cd "$(dirname "$0")/.."
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
mkdir "$tmp/scripts"
printf 'pass\n' >"$tmp/scripts/async_input_test.py"
for script in scripts/async_*.sh; do
    case "$script" in
        scripts/async_local_test.sh|scripts/async_offline_test.sh) cp "$script" "$tmp/scripts/" ;;
        *) ln -s /bin/true "$tmp/$script" ;;
    esac
done
printf 'use_test_host_path() { :; }\n' >"$tmp/scripts/test_host_path.sh"
printf '#!/bin/sh\necho Darwin\n' >"$tmp/uname"
chmod +x "$tmp/uname"
PATH="$tmp:$PATH" OPAL_COMPILER=/bin/true "$tmp/scripts/async_local_test.sh" >"$tmp/report"
awk '/^verified offline_test/ {bad=1} /^skipped offline_test: / {skip++} /^verified output_test/ {next_suite=1} END {exit !(!bad && skip==1 && next_suite)}' "$tmp/report" || { head -12 "$tmp/report"; exit 1; }
