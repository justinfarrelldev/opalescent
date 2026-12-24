#!/usr/bin/env bash
# Only the disposable audit worker links the raw socket probe. No DNS,
# connect, or public endpoint is used, including on the regression path.
set -euo pipefail
[[ $(uname -s) == Linux ]] || exit 0
root=$(cd "$(dirname "$0")/.." && pwd)
compiler=${OPAL_COMPILER:-$root/target/debug/opalescent}
. "$root/scripts/async_native_fixture.sh"
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
export OPAL_OFFLINE_AUDIT=$tmp/attempts OPAL_PROBE_ROOT=$root OPAL_REAL_CC=$(command -v cc)
cat >"$tmp/cc" <<'DRIVER'
#!/usr/bin/env bash
set -eu
for arg in "$@"; do
    if [[ $arg == */opal_testing_worker.c ]]; then
        exec "$OPAL_REAL_CC" "$@" -I"$OPAL_PROBE_ROOT/runtime" "$OPAL_PROBE_ROOT/tests/async_offline_worker.c" -Wl,--wrap=opal_test_run_case
    fi
done
exec "$OPAL_REAL_CC" "$@"
DRIVER
chmod +x "$tmp/cc"
export PATH="$tmp:$PATH"
run_native_fixture "$tmp" 30 "$compiler" "$root/test-projects/weather-greeting" >"$tmp/results" 2>&1 || { head -10 "$tmp/results"; exit 1; }
awk '/^48 passed, 0 flaky, 0 failed/ {ok=1} END {exit !ok}' "$tmp/results"
awk '$0 != "denied" {exit 1} END {if (NR != 48) exit 1}' "$tmp/attempts"
echo 'weather: all 48 workers denied raw IPv4 and IPv6 TCP and UDP sockets'
