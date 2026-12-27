#!/usr/bin/env bash
# Use Cargo's reported artifact, never an arbitrary executable left in deps/.
set -euo pipefail
cd "$(dirname "$0")/.."
if [[ $(uname -s) != Linux ]]; then exit 0; fi
. ./scripts/test_host_path.sh
use_test_host_path
artifact() {
    cargo test -j 1 --no-run --message-format=json "$@" | python3 -c '
import json, sys
paths = []
for line in sys.stdin:
    event = json.loads(line)
    if event["reason"] == "compiler-artifact" and event.get("executable") and event["profile"]["test"]:
        paths.append(event["executable"])
if len(paths) != 1:
    sys.exit(f"expected one Cargo test executable, got {paths}")
print(paths[0])'
}
lib=$(artifact --lib)
scripts/test_runtime_reuse.sh "$lib"
scripts/test_host_path_test.sh
scripts/async_gate_reporting_test.sh
python3 scripts/async_lane_limits_test.py
python3 scripts/async_lane_cleanup_test.py
scripts/async_fixture_link_test.sh
bash scripts/async_fixture_objects_test.sh
if [[ ${1:-} != --quick ]]; then
    integration=$(artifact --features integration --test integration_e2e)
    bash scripts/integration_runtime_reuse.sh "$integration"
fi
