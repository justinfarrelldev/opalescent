#!/usr/bin/env bash
# Use the caller's already built compiler. Never overlap native worker
# suites or cause implicit Cargo rebuilds or cleans.
set -euo pipefail
cd "$(dirname "$0")/.."
. ./scripts/test_host_path.sh
use_test_host_path
export OPAL_COMPILER=${OPAL_COMPILER:-$PWD/target/debug/opalescent}
if [[ ! -x $OPAL_COMPILER ]]; then
    echo 'Build opalescent first or set OPAL_COMPILER to its absolute path.' >&2
    exit 2
fi
export OPAL_COMPILER=$(realpath "$OPAL_COMPILER")
# Reuse only invariant C translation units for this invocation. Audit drivers
# still add their own flags and sources before calling this private driver.
host_path=$PATH
suites=(provider_test diagnostics_test supervision_test storage_test native_owners native_cancel_test native_leak_test offline_test output_test output_parity perceus_differential memory_sanitizer)
if [[ $(uname -s) == Linux ]]; then
    gate=$(mktemp -d)
    trap 'rm -rf "$gate"' EXIT
    . ./scripts/async_native_fixture.sh
    use_fixture_objects "$PWD" "$gate"
    python3 scripts/async_local_lanes.py "${suites[@]}"
else
    for suite in "${suites[@]}"; do
        if "scripts/async_$suite.sh"; then
            echo "verified $suite"
        else
            status=$?
            [[ $suite == offline_test && $status == 77 ]] || exit "$status"
        fi
    done
fi
python3 scripts/async_input_test.py
# The ordinary weather test must never resolve the instrumented driver.
export PATH=$host_path
unset OPAL_FIXTURE_CC OPAL_FIXTURE_OBJECTS
timeout 30 "$OPAL_COMPILER" test --root test-projects/weather-greeting
