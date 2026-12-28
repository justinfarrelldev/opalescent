#!/usr/bin/env bash
# Run a real-time application. If supervision merely waits for observation,
# the 60-second timer will outlive this watchdog. A recovered failure is quiet.
set -euo pipefail
root=$(cd "$(dirname "$0")/.." && pwd)
compiler=${OPAL_COMPILER:-$root/target/debug/opalescent}
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
run_report() {
    local fixture=$1 expected=$2 status=0
    mkdir "$tmp/$fixture"
    cd "$tmp/$fixture"
    cp -r "$root/test-projects/async-$fixture/"{opal.toml,src} .
    timeout 20 "$compiler" build >build.log 2>&1 || { head -30 build.log; exit 1; }
    timeout 4 target/program >output 2>report || status=$?
    [[ $status == "$expected" && ! -s output ]] || { echo "$fixture: wrong status or output: $status"; exit 1; }
}

# The bounded diagnostic lane writes to pipes, never blocking regular files.
if [[ $(uname -s) == Linux ]]; then
    mkdir "$tmp/stall"
    cd "$tmp/stall"
    cp -r "$root/test-projects/async-stall/"{opal.toml,src} .
    timeout 20 "$compiler" build
    python3 - <<'PY'
import os, resource, signal, subprocess
resource.setrlimit(resource.RLIMIT_CORE, (0, 0))
result = subprocess.run(['target/program'], capture_output=True, text=True, timeout=4)
assert result.returncode == -signal.SIGABRT and not result.stdout, result
report = result.stderr
assert 'private' not in report and len(report.encode()) < 33000, report
for evidence in ('async stall', 'ready=0 timers=0', 'main.op:13 — await producer',
                 'main.op:6 — await sender.send', 'waiting to send on channel',
                 'wait cycle:', 'drain the channel before awaiting the producer'):
    assert evidence in report, report
print('supervision: closed cycle reported both sites and drain advice without an observer')
read_fd, write_fd = os.pipe()
try:
    os.set_blocking(write_fd, False)
    try:
        while True:
            os.write(write_fd, b'x' * 4096)
    except BlockingIOError:
        pass
    os.set_blocking(write_fd, True)
    result = subprocess.run(['target/program'], stderr=write_fd, timeout=4)
    assert result.returncode == -signal.SIGABRT and os.get_blocking(write_fd)
finally:
    os.close(read_fd)
    os.close(write_fd)
print('supervision: full stderr pipe did not block the terminal invariant or change descriptor flags')
PY
    mkdir "$tmp/service"
    cd "$tmp/service"
    cp -r "$root/test-projects/async-service-cleanup/"{opal.toml,src} .
    timeout 20 "$compiler" build
    timeout 4 target/program | awk '
        /^shutdown cleanup pending: task #[1-9][0-9]* resource=timer last progress=turn [1-9][0-9]*/ {if (!seen[$5]++) timers++; reports++}
        /^joined: retained 42, other 43, last 44$/ {joined++}
        END {exit !(timers == 3 && reports > 3 && joined == 1)}
    '
    echo 'shutdown: repeated cleanup diagnostics and retained reply through join'
fi

mkdir "$tmp/service-loop"
cd "$tmp/service-loop"
cp -r "$root/test-projects/async-service-loop/"{opal.toml,src} .
if [[ $(uname -s) == Linux ]]; then
    # Link a host reader, not a test switch or thread in ordinary programs.
    mkdir host
    cc -std=gnu11 -Wall -Wextra -Werror -I"$root/runtime" -c "$root/tests/async_watchdog.c" -o host/watch.o
    printf '%s\n' '#!/bin/sh' 'exec "$WATCH_CC" "$@" "$PWD/host/watch.o"' > host/cc
    chmod +x host/cc
    WATCH_CC=$(command -v cc) PATH="$PWD/host:$PATH" timeout 20 "$compiler" build
else
    timeout 20 "$compiler" build
fi
timeout 4 target/program </dev/null >output
printf 'joined\n' | cmp - output
echo 'shutdown: descendant loop observed grace expiry without yielding'
if [[ $(uname -s) == Linux ]]; then
    # Only the external watchdog may terminate this deliberately stuck
    # fixture. No join or scheduler turn is possible inside its cleanup.
    timeout 5 python3 - <<'PY'
import subprocess
with subprocess.Popen(['target/program', 'stall'], stdin=subprocess.PIPE,
                      stdout=subprocess.PIPE, stderr=subprocess.PIPE) as child:
    try:
        for _ in range(6):
            line = child.stdout.readline()
            assert line.startswith(b'shutdown cleanup pending: task #'), line
        for signal, expected in [(b'F', b'progress: turn='), (b'S', b'unchanged: [stale]')]:
            child.stdin.write(signal)
            child.stdin.flush()
            report = child.stderr.readline()
            assert report.startswith(b'watchdog ' + expected), report
        assert child.poll() is None
    finally:
        child.kill()
        child.wait()
PY
    echo 'shutdown: diagnostics reached a pipe during non-yielding cleanup'
    echo 'watchdog: independent reader observed published progress and a stale snapshot'
fi

run_report supervision 1
awk '
    NR==1 && /invalid digit/ {primary=1}
    NR==2 && /Origin: load.op:9 .*load_snapshot/ {origin=1}
    NR==3 && /Supervised by: main.op:8 .*start propagate load_snapshot/ {site=1}
    NR==4 && /Interrupted wait: main.op:9 .*await.*sleep_ms/ {wait=1}
    END {exit !(NR==4 && primary && origin && site && wait)}
' report || { head -20 report; exit 1; }
echo 'supervision: interrupted 60s wait and preserved all three sites'

run_report supervision-native 1
awk '
    NR==1 && /InvalidDurationError/ {primary=1}
    NR==2 && /Origin: main.op:7 .*sleep_ms/ {origin=1}
    NR==3 && /Supervised by: main.op:9 .*start propagate moved/ {site=1}
    NR==4 && /Interrupted wait: main.op:10 .*await sleep_ms/ {wait=1}
    END {exit !(NR==4 && primary && origin && site && wait)}
' report || { head -20 report; exit 1; }
echo 'supervision: native failure retained its constructor site through moves'

# Exercise the native callback protocol, not just the application reporter.
cp -r "$root/test-projects/async-supervision-native/tests" .
status=0
timeout 30 "$compiler" test >native.log 2>&1 || status=$?
[[ $status == 1 ]] || { head -20 native.log; exit 1; }
awk '
    /^application_error:/ {cases++}
    /^  attempt 1 phase / {primaries++}
    /Origin:/ {origins++}
    /Supervised by:/ {starts++}
    /Interrupted wait:/ {waits++}
    NR==3 && /: InvalidDurationError$/ {first=1}
    NR==4 && /Origin: tests\/uncaught.test.op:11 — construct sleep_ms$/ {ctor=1}
    NR==5 && /Supervised by: tests\/uncaught.test.op:12 — start propagate work$/ {direct=1}
    NR==6 && /Interrupted wait: tests\/uncaught.test.op:13 — await sleep_ms$/ {wait=1}
    NR==9 && /: invalid digit .z. in input$/ {second=1}
    NR==10 && /Origin: tests\/uncaught.test.op:5 — parse$/ {parse=1}
    NR==11 && /Supervised by: tests\/uncaught.test.op:20 — start propagate parse$/ {child=1}
    NR==14 && /: InvalidDurationError$/ {third=1}
    NR==15 && /Origin: tests\/uncaught.test.op:34 — construct sleep_ms$/ {later=1}
    NR==16 && /Supervised by: tests\/uncaught.test.op:27 — start propagate recover_then_fail$/ {relay=1}
    NR==17 && /Interrupted wait: tests\/uncaught.test.op:28 — await sleep_ms$/ {next_wait=1}
    NR==21 && /Origin: tests\/uncaught.test.op:39 — construct sleep_ms$/ {inner=1}
    NR==22 && /Supervised by: tests\/uncaught.test.op:52 — start propagate supervise$/ {outer=1}
    NR==23 && /Interrupted wait: tests\/uncaught.test.op:53 — await sleep_ms$/ {timer=1}
    NR==27 && /Origin: tests\/uncaught.test.op:44 — construct sleep_ms$/ {committed=1}
    NR==28 && /Supervised by: tests\/uncaught.test.op:59 — start propagate cancel_committed$/ {cancel=1}
    NR==29 && /Interrupted wait: tests\/uncaught.test.op:60 — await sleep_ms$/ {pending=1}
    NR==33 && /Origin: tests\/uncaught.test.op:65 — construct sleep_ms$/ {settled=1}
    NR==34 && /Supervised by: tests\/uncaught.test.op:75 — start propagate relay_settled$/ {guarded=1}
    NR==35 && /Interrupted wait: tests\/uncaught.test.op:76 — await sleep_ms$/ {last_wait=1}
    NR==36 && /^0 passed, 0 flaky, 6 failed/ {summary=1}
    END {exit !(cases==6 && primaries==6 && origins==6 && starts==6 && waits==5 &&
        settled && guarded && last_wait &&
        inner && outer && timer && committed && cancel && pending &&
        first && ctor && direct && wait && second && parse && child && third && later &&
        relay && next_wait && summary)}
' native.log || { head -20 native.log; exit 1; }
echo 'supervision: native workers captured one primary and only live wait sites'

# A 443-byte relative path placed the first byte of the em dash exactly
# at the old truncation limit. Exercise constructor, relay and wait labels.
printf -v component '%0200d' 0
nested="tests/$component/$component/012345678901234567"
mkdir -p "$nested"
mv tests/uncaught.test.op "$nested/"
status=0
timeout 30 "$compiler" test >long.log 2>&1 || status=$?
[[ $status == 1 ]] || { head -20 long.log; exit 1; }
awk '
    /^application_error:/ {cases++}
    /Origin: .*uncaught.test.op:11 — construct sleep_ms$/ {ctor=1}
    /Origin: .*uncaught.test.op:34 — construct sleep_ms$/ {relay=1}
    /Supervised by: .*uncaught.test.op:27 — start propagate recover_then_fail$/ {start=1}
    /Interrupted wait: .*uncaught.test.op:28 — await sleep_ms$/ {wait=1}
    /Origin: .*uncaught.test.op:65 — construct sleep_ms$/ {member=1}
    END {exit !(cases==6 && ctor && relay && start && wait && member)}
' long.log || { head -20 long.log; exit 1; }
echo 'supervision: bounded UTF-8 sites retained native paths and lines'

run_report supervision-forward 1
awk '
    NR==1 && /InvalidDurationError/ {primary=1}
    NR==2 && /Origin: main.op:11 .*sleep_ms/ {origin=1}
    NR==3 && /Supervised by: main.op:15 .*start propagate moved/ {site=1}
    NR==4 && /Interrupted wait: main.op:16 .*await sleep_ms/ {wait=1}
    END {exit !(NR==4 && primary && origin && site && wait)}
' report || { head -20 report; exit 1; }
echo 'supervision: deadline, race and ordinary relays preserved the original failing operation'

run_report supervision-order 1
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

run_report supervision-shield 1
awk '
    NR==1 && /invalid digit .z./ {primary=1}
    NR==2 && /Origin: main.op:6 .*parse/ {origin=1}
    NR==3 && /Supervised by: main.op:16 .*start propagate parse/ {site=1}
    END {exit !(NR==3 && primary && origin && site)}
' report || { head -20 report; exit 1; }
echo 'supervision: protected cleanup was not interrupted'

# A successful cancellation must not silently drop an interrupted worker's
# unread failures, nor invent checked errors on its caller.
run_report cancel-report 0
awk '
    NR==1 && /^Opalescent: async cancellation report$/ {header=1}
    NR==2 && /Suppressed: invalid digit .a./ {first=1}
    NR==3 && /Suppressed: invalid digit .b./ {second=1}
    END {exit !(NR==3 && header && first && second)}
' report || { head -20 report; exit 1; }
echo 'cancellation: reported unread failures once, without failing the caller'

# The explicitly infallible parent has a guard, but cancellation wins before it.
if ! timeout 4 target/program infallible >output 2>report || [[ -s output ]] ||
    ! printf '%s\n' 'Opalescent: async cancellation report' "  Suppressed: invalid digit 'z' in input" | cmp - report; then
    head -20 report
    exit 1
fi
echo 'cancellation: infallible parent reported its unread child failure exactly once'

run_report choice 0
awk '
    NR==1 && /^Opalescent: async choice diagnostics$/ {header=1}
    NR==2 && /Suppressed: invalid digit .a./ {first=1}
    NR==3 && /Suppressed: invalid digit .b./ {second=1}
    END {exit !(NR==3 && header && first && second)}
' report || { head -20 report; exit 1; }
echo 'choice: successful groups reported loser failures once after drain'
