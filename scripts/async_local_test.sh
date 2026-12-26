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
suites=(provider_test diagnostics_test supervision_test storage_test native_owners native_cancel_test native_leak_test offline_test output_test output_parity perceus_differential memory_sanitizer)
if [[ $(uname -s) == Linux ]]; then
    # The PID receiving TERM is also the process responsible for reaping
    # the fixture shells and all of their separately grouped descendants.
    exec python3 scripts/async_local_lanes.py "${suites[@]}"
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
unset OPAL_FIXTURE_CC OPAL_FIXTURE_OBJECTS
timeout 30 "$OPAL_COMPILER" test --root test-projects/weather-greeting
