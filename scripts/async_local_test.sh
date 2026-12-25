#!/usr/bin/env bash
# Serial local-suspension gate. Use the caller's already built compiler: do
# not cause implicit rebuilds, overlapping native workers or Cargo cleans.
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
if [[ $(uname -s) == Linux ]]; then
    gate=$(mktemp -d)
    trap 'rm -rf "$gate"' EXIT
    export OPAL_FIXTURE_CC=$(command -v cc) OPAL_FIXTURE_OBJECTS="$gate/objects"
    mkdir "$OPAL_FIXTURE_OBJECTS"
    ln -s "$PWD/scripts/async_fixture_link.py" "$gate/cc"
    export PATH="$gate:$PATH"
fi
for suite in provider_test diagnostics_test supervision_test storage_test native_owners native_cancel_test native_leak_test offline_test output_test output_parity perceus_differential memory_sanitizer; do
    # memory_sanitizer also runs the independent scheduler and loader cases.
    if "scripts/async_$suite.sh"; then
        echo "verified $suite"
    else
        status=$?
        [[ $suite == offline_test && $status == 77 && $(uname -s) != Linux ]] || exit "$status"
    fi
done
# The ordinary weather test must never resolve the instrumented driver.
export PATH=$host_path
unset OPAL_FIXTURE_CC OPAL_FIXTURE_OBJECTS
timeout 30 "$OPAL_COMPILER" test --root test-projects/weather-greeting
