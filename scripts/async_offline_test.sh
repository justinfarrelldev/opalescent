#!/usr/bin/env bash
# Only the disposable audit worker links the raw socket probe. No DNS,
# connect, or public endpoint is used, including on the regression path.
set -euo pipefail
if [[ $(uname -s) != Linux ]]; then
    echo 'skipped offline_test: worker network isolation probe requires Linux'
    exit 77
fi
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
export OPAL_AUDIT_COMPILER=$compiler
cat >"$tmp/inherit" <<'PYTHON'
#!/usr/bin/env python3
import os, socket, sys
# No traffic: only the existence of the inherited descriptor is tested.
left, right = socket.socketpair()
os.dup2(left.fileno(), 120, inheritable=True)
os.dup2(right.fileno(), 121, inheritable=True)
compiler = os.environ['OPAL_AUDIT_COMPILER']
os.execv(compiler, [compiler, *sys.argv[1:]])
PYTHON
chmod +x "$tmp/inherit"
run_native_fixture "$tmp" 30 "$tmp/inherit" "$root/test-projects/weather-greeting" >"$tmp/results" 2>&1 || { head -10 "$tmp/results"; exit 1; }
awk '/^74 passed, 0 flaky, 0 failed/ {ok=1} END {exit !ok}' "$tmp/results"
awk '$0 != "denied" {exit 1} END {if (NR != 74) exit 1}' "$tmp/attempts"
echo 'weather: all 74 workers denied raw IPv4 and IPv6 TCP and UDP sockets'
mkdir -p "$tmp/negative/tests"
cp "$root/test-projects/async-tcp/opal.toml" "$tmp/negative/"
cp "$root/test-projects/async-tcp/negative/connect.test.op" "$tmp/negative/tests/"
status=0
timeout 30 "$compiler" test --root "$tmp/negative" >"$tmp/negative.log" 2>&1 || status=$?
[[ $status == 2 ]] || { head -20 "$tmp/negative.log"; exit 1; }
awk '/infrastructure: unmet scripted TCP request$/ {missing++}
     /infrastructure: unexpected scripted TCP request bytes$/ {wrong++}
     /infrastructure: unexpected scripted TCP connection$/ {extra++}
     /infrastructure: scripted TCP read before complete request$/ {early++}
     /^0 passed, 0 flaky, 4 failed/ {total++}
     END {exit !(missing==1 && wrong==1 && extra==1 && early==1 && total==1)}' "$tmp/negative.log" || {
    head -20 "$tmp/negative.log"; exit 1;
}
echo 'TCP scripts: unmet request, premature read, wrong payload and extra connection detected after cleanup'
