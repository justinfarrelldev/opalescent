#!/usr/bin/env bash
# Run a real-time application. If supervision merely waits for observation,
# the 60-second timer will outlive this watchdog. A recovered failure is quiet.
set -euo pipefail
root=$(cd "$(dirname "$0")/.." && pwd)
compiler=${OPAL_COMPILER:-$root/target/debug/opalescent}
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
cp -r "$root/test-projects/async-supervision/"{opal.toml,src} "$tmp/"
cd "$tmp"
timeout 20 "$compiler" build >build.log 2>&1 || { head -30 build.log; exit 1; }
status=0
timeout 4 target/program >output 2>report || status=$?
[[ $status == 1 && ! -s output ]] || { echo "wrong status or output: $status"; exit 1; }
awk '
    NR==1 && /invalid digit/ {primary=1}
    NR==2 && /Origin: load.op:9 .*load_snapshot/ {origin=1}
    NR==3 && /Supervised by: main.op:8 .*start propagate load_snapshot/ {site=1}
    NR==4 && /Interrupted wait: main.op:9 .*await.*sleep_ms/ {wait=1}
    END {exit !(NR==4 && primary && origin && site && wait)}
' report || { head -20 report; exit 1; }
echo 'supervision: interrupted 60s wait and preserved all three sites'
mkdir ordered
cd ordered
cp -r "$root/test-projects/async-supervision-order/"{opal.toml,src} .
timeout 20 "$compiler" build >build.log 2>&1 || { head -30 build.log; exit 1; }
status=0
timeout 4 target/program >output 2>report || status=$?
[[ $status == 1 && ! -s output ]] || { echo "wrong status or output: $status"; exit 1; }
# An earlier timer has already been consumed. Its location must not appear.
awk '
    NR==1 && /invalid digit .z./ {primary=1}
    NR==2 && /Origin: main.op:5 .*parse/ {origin=1}
    NR==3 && /Supervised by: main.op:14 .*start propagate parse/ {site=1}
    NR==4 && /Suppressed: invalid digit .a./ {first=1}
    NR==5 && /Suppressed: invalid digit .b./ {second=1}
    END {exit !(NR==5 && primary && origin && site && first && second)}
' report || { head -20 report; exit 1; }
echo 'supervision: ordered suppressions, no stale wait'

# A successful cancellation must not silently drop an interrupted worker's
# unread failures, nor invent checked errors on its caller.
mkdir "$tmp/cancellation"
cd "$tmp/cancellation"
cp -r "$root/test-projects/async-cancel-report/"{opal.toml,src} .
timeout 20 "$compiler" build >build.log 2>&1 || { head -30 build.log; exit 1; }
timeout 4 target/program >output 2>report
[[ ! -s output ]]
awk '
    NR==1 && /^Opalescent: async cancellation report$/ {header=1}
    NR==2 && /Suppressed: invalid digit .a./ {first=1}
    NR==3 && /Suppressed: invalid digit .b./ {second=1}
    END {exit !(NR==3 && header && first && second)}
' report || { head -20 report; exit 1; }
echo 'cancellation: reported unread failures once, without failing the caller'
