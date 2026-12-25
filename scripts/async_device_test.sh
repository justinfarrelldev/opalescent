#!/usr/bin/env bash
# Build a separate executable with linked host adapters. No live location or GET.
set -euo pipefail
root=$(cd "$(dirname "$0")/.." && pwd)
compiler=${OPAL_COMPILER:-$root/target/debug/opalescent}
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
ulimit -c 0
/usr/bin/python3 -I -S -B "$root/tests/async_device.py"
cp -r "$root/test-projects/weather-greeting/"{opal.toml,src} "$tmp/"
export REAL_CC=$(command -v cc) FIXTURE="$root/tests/async_device_host.c" AUDIT="$root/tests/async_rc_audit.c"
printf '%s\n' '#!/usr/bin/env bash' 'set -eu' 'args=()' \
    'for arg in "$@"; do' \
    '  if [[ $arg == */opal_runtime.c ]]; then' \
    '    printf "#include \"%s\"\n#include \"%s\"\n#include \"%s\"\n" "$arg" "$FIXTURE" "$AUDIT" >device.c' \
    '    arg=device.c' \
    '    args+=(-no-pie -fsanitize=address,undefined -Wl,--wrap=posix_spawn,--wrap=opal_async_get_bounded)' \
    '  fi' \
    '  args+=("$arg")' \
    'done' 'exec "$REAL_CC" "${args[@]}"' >"$tmp/cc"
chmod +x "$tmp/cc"
cd "$tmp"
PATH="$tmp:$PATH" timeout 30 "$compiler" build
export ASAN_OPTIONS=detect_leaks=1:halt_on_error=1 UBSAN_OPTIONS=halt_on_error=1
timeout 5 target/program >result 2>audit
awk '/\. Orlando,FL: rain\.$/ {ok=1} END {exit !ok || NR!=1}' result
awk '/async RC audit passed/ {ok=1} END {exit !ok}' audit
for flag in --plain --snapshot --reduced-motion; do
    timeout 5 target/program "$flag" Paris >result 2>audit
    awk '/Paris/ {exit 1}' result
    awk '/async RC audit passed/ {ok=1} END {exit !ok}' audit
done
FIXTURE_DENY=1 timeout 5 target/program >result 2>audit
awk '/Have a lovely/ {ok=1} END {exit !ok || NR!=1}' result
awk '/async RC audit passed/ {ok=1} END {exit !ok}' audit
python3 - <<'PY'
import os, pathlib, signal, subprocess, time, termios
master, slave = os.openpty()
try:
    termios.tcsetwinsize(slave, (15, 54))
    # Two small stills fit in the PTY buffer. The first is the loading frame;
    # the second must contain both the approved city and the rain reveal.
    result = subprocess.run(['target/program', '--reduced-motion'], env=dict(os.environ, TERM='xterm'),
                            stdout=slave, stderr=subprocess.PIPE, timeout=6, check=True)
    assert b'async RC audit passed' in result.stderr
    frames = os.read(master, 4096).split(b'\x1b[H')[1:]
    assert len(frames) == 2 and b'Orlando' not in frames[0]
    assert b'Orlando,FL' in frames[1] and b'/' in frames[1]
finally:
    os.close(master)
    os.close(slave)
with subprocess.Popen(['target/program'], env=dict(os.environ, FIXTURE_STALL='1'),
                      stdout=subprocess.PIPE, stderr=subprocess.PIPE) as app:
    deadline = time.monotonic() + 4
    child = None
    try:
        while time.monotonic() < deadline:
            for path in pathlib.Path('/proc', str(app.pid), 'task').glob('*/children'):
                ids = path.read_text().split()
                if ids:
                    child = pathlib.Path('/proc', ids[0])
                    break
            if child:
                break
            time.sleep(.01)
        assert child, 'location never started'
        app.send_signal(signal.SIGINT)
        output, audit = app.communicate(timeout=4)
        assert app.returncode == 0 and not output and b'async RC audit passed' in audit, (app.returncode, output, audit)
        assert not child.exists(), 'location not joined'
    finally:
        if child and child.exists():
            os.kill(int(child.name), signal.SIGKILL)
        if app.poll() is None:
            app.kill()
PY
echo 'weather: no arguments, consented city, one bounded GET, denial, cancellation, balanced owners'
