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

[[ $(uname -s) == Linux ]] || exit 0
# No real builds. Each audit sees an independent object store, reused only
# by serial siblings. Both failures must prevent the weather invocation.
rm "$tmp/scripts/async_native_fixture.sh" "$tmp/scripts/async_offline_test.sh"
cp scripts/async_native_fixture.sh scripts/async_fixture_link.py scripts/async_local_lanes.py "$tmp/scripts/"
printf '#!/bin/bash\ntouch "$GATE_ROOT/weather"\n' >"$tmp/opal"
chmod +x "$tmp/opal"
export GATE_ROOT=$tmp OPAL_COMPILER=$tmp/opal
for name in memory_sanitizer native_owners perceus_differential output_test diagnostics_test offline_test; do
    script="$tmp/scripts/async_$name.sh"
    rm -f "$script"
    printf '%s\n' '#!/bin/bash' "name=$name" 'echo "$OPAL_FIXTURE_OBJECTS" >"$GATE_ROOT/$name"' \
        '[[ $name != "$FAIL_SUITE" ]] || exit 43' >"$script"
    chmod +x "$script"
done
"$tmp/scripts/async_local_test.sh" >"$tmp/report"
[[ $(<"$tmp/memory_sanitizer") != "$(<"$tmp/native_owners")" ]]
[[ $(<"$tmp/memory_sanitizer") == "$(<"$tmp/perceus_differential")" ]]
[[ $(<"$tmp/native_owners") == "$(<"$tmp/output_test")" ]]
[[ $(<"$tmp/native_owners") == "$(<"$tmp/offline_test")" ]]
[[ ! -d $(<"$tmp/memory_sanitizer") && ! -d $(<"$tmp/native_owners") && -f $tmp/weather ]]
awk '/^verified / { if (seen[$2]++) exit 1; n++ } END { if (n!=12) exit 1 }' "$tmp/report"
for name in memory_sanitizer native_owners; do
    rm -f "$tmp/weather"
    status=0
    FAIL_SUITE=$name "$tmp/scripts/async_local_test.sh" >"$tmp/report" || status=$?
    [[ $status == 43 && ! -f $tmp/weather ]]
    [[ $(<"$tmp/report") == *"failed $name: status 43"* ]]
    awk -v name="$name" '$1=="verified" && $2==name {exit 1}' "$tmp/report"
done
