#!/usr/bin/env bash
# Build a separate executable with linked host adapters. No live location or GET.
set -euo pipefail
root=$(cd "$(dirname "$0")/.." && pwd)
compiler=${OPAL_COMPILER:-$root/target/debug/opalescent}
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
ulimit -c 0
# The showcase is pure Opalescent. Keep host instrumentation and the
# separate account-management utility outside its installable sources.
if compgen -G "$root/test-projects/weather-greeting/*.py" >/dev/null ||
   compgen -G "$root/test-projects/weather-greeting/host/*.py" >/dev/null; then
    echo 'unexpected host script inside weather-greeting' >&2
    exit 1
fi
/usr/bin/python3 -I -S -B "$root/tests/async_device.py"
cp -r "$root/test-projects/weather-greeting/"{opal.toml,src} "$tmp/"
cp "$root/tests/async_weather_permission.py" "$tmp/permission.py"
export REAL_CC=$(command -v cc) FIXTURE="$root/tests/async_device_host.c" AUDIT="$root/tests/async_rc_audit.c"
printf '%s\n' '#!/usr/bin/env bash' 'set -eu' 'args=()' \
    'for arg in "$@"; do' \
    '  if [[ $arg == */opal_runtime.c ]]; then' \
    '    printf "#include \"%s\"\n#include \"%s\"\n#include \"%s\"\n" "$arg" "$FIXTURE" "$AUDIT" >device.c' \
    '    arg=device.c' \
    '    args+=(-no-pie -fsanitize=address,undefined -Wl,--wrap=posix_spawn,--wrap=pthread_create,--wrap=opal_async_get_bounded)' \
    '  fi' \
    '  args+=("$arg")' \
    'done' 'exec "$REAL_CC" "${args[@]}"' >"$tmp/cc"
chmod +x "$tmp/cc"
cd "$tmp"
# Shorten only the location budget in this disposable application so the
# real deadline can also be exercised against a sleeping dialog.
python3 - <<'PY'
from pathlib import Path
source = Path('src/live.op')
text = source.read_text()
assert text.count('timeout(locate(), 15000)') == 1
source.write_text(text.replace('timeout(locate(), 15000)', 'timeout(locate(), 1000)'))
PY
PATH="$tmp:$PATH" timeout 30 "$compiler" build
export ASAN_OPTIONS=detect_leaks=1:halt_on_error=1 UBSAN_OPTIONS=halt_on_error=1
timeout 5 target/program >result 2>audit
awk '/\. Orlando,FL: rain\.$/ {ok=1} END {exit !ok || NR!=1}' result
awk '/async RC audit passed/ {ok=1} END {exit !ok}' audit
# Run the same executable repeatedly; each approved run needs a fresh fix.
launch() {
    FIXTURE_CHOICE="$1" timeout 5 "${3:-target/program}" >result 2>audit
    awk -v expected="$2" 'index($0, expected) {ok=1} END {exit !ok || NR!=1}' result
    awk '/async RC audit passed/ {ok=1} END {exit !ok}' audit
}
launch 'Allow once' 'Orlando,FL: rain'
launch 'Deny' 'Have a lovely'
launch 'Always allow' 'Orlando,FL: rain'
launch 'Deny' 'Orlando,FL: rain'
FIXTURE_CHOICE=Deny timeout 5 target/program --live >result 2>audit
awk '/\. Orlando,FL: rain\.$/ {ok=1} END {exit !ok || NR!=1}' result
awk '/async RC audit passed/ {ok=1} END {exit !ok}' audit
[[ $(wc -l <dialogs) == 3 && $(wc -l <fixes) == 4 ]]
FIXTURE_OFFLINE=1 timeout 5 target/program '' >result 2>audit
awk '/Have a lovely/ {ok=1} END {exit !ok || NR!=1}' result
awk '/async RC audit passed/ {ok=1} END {exit !ok}' audit
cp target/program target/other
launch 'Deny' 'Have a lovely' target/other
HOME="$tmp/elsewhere" /usr/bin/python3 -I -S -B - "$root/scripts/weather_forget_location.py" <<'PY'
from pathlib import Path
from types import SimpleNamespace
import os, pwd, runpy, sys
profile = Path.cwd() / 'profile'
assert Path(os.environ['HOME']) != profile
pwd.getpwuid = lambda uid: SimpleNamespace(pw_dir=str(profile))
runpy.run_path(sys.argv[1], run_name='__main__')
assert not list((profile / '.opalescent-location').glob('wttr.in-*.allow'))
PY
launch 'Deny' 'Have a lovely'
[[ $(wc -l <dialogs) == 5 && $(wc -l <fixes) == 4 ]]
FIXTURE_OFFLINE=1 timeout 5 target/program --live '51.5,0.1' --plain >result 2>audit
awk '/Have a lovely/ {ok=1} END {exit !ok || NR!=1}' result
awk '/async RC audit passed/ {ok=1} END {exit !ok}' audit
FIXTURE_OVERRIDE=1 timeout 5 target/program --live 'Orlando,FL' --plain >result 2>audit
awk '/\. Orlando,FL: rain\.$/ {ok=1} END {exit !ok || NR!=1}' result
awk '/async RC audit passed/ {ok=1} END {exit !ok}' audit
for flag in --plain --snapshot --reduced-motion; do
    FIXTURE_OFFLINE=1 timeout 5 target/program "$flag" Paris >result 2>audit
    awk '/Paris/ {exit 1}' result
    awk '/async RC audit passed/ {ok=1} END {exit !ok}' audit
done
FIXTURE_OFFLINE=1 timeout 5 /usr/bin/env --ignore-signal=CHLD target/program >result 2>audit
awk '/Have a lovely/ {ok=1} END {exit !ok || NR!=1}' result
awk '/async RC audit passed/ {ok=1} END {exit !ok}' audit
FIXTURE_DENY=1 timeout 5 target/program >result 2>audit
awk '/Have a lovely/ {ok=1} END {exit !ok || NR!=1}' result
awk '/async RC audit passed/ {ok=1} END {exit !ok}' audit
python3 - <<'PY'
import ctypes, os, pathlib, re, signal, subprocess, time, termios
# Take responsibility for any orphan if the regression recurs.
assert ctypes.CDLL(None).prctl(36, 1, 0, 0, 0) == 0  # PR_SET_CHILD_SUBREAPER
os.mkfifo('catalog.fifo')
with subprocess.Popen(['target/program'], env=dict(os.environ, FIXTURE_CATALOG='1'),
                      stdout=subprocess.PIPE, stderr=subprocess.PIPE) as lookup:
    try:
        output, audit = lookup.communicate(timeout=3)
    except subprocess.TimeoutExpired:
        # Unblock the reader even when the production cancellation regresses.
        os.close(os.open('catalog.fifo', os.O_RDWR | os.O_NONBLOCK))
        lookup.communicate(timeout=3)
        raise AssertionError('stalled catalog survived cancellation')
    assert pathlib.Path('approved').exists(), 'did not reach the post-consent catalog'
    assert lookup.returncode == 0 and b'Have a lovely' in output and b'async RC audit passed' in audit
master, slave = os.openpty()
try:
    termios.tcsetwinsize(slave, (15, 54))
    # Two small stills fit in the PTY buffer. The first is the loading frame;
    # the second must contain both the approved city and the rain reveal.
    result = subprocess.run(['target/program', '--reduced-motion'], env=dict(os.environ, TERM='xterm'),
                            stdout=slave, stderr=subprocess.PIPE, timeout=6, check=True)
    assert b'async RC audit passed' in result.stderr
    animation, retained = os.read(master, 4096).split(b'\x1b[?1049l')
    frames = animation.split(b'\x1b[H')[1:]
    assert len(frames) == 2 and b'Orlando' not in frames[0]
    assert b'Orlando,FL' in frames[1] and b'/' in frames[1].split(b'\x1b[E')[-6]
    assert re.search(rb'LIVE  /  sent [0-2][0-9]:[0-5][0-9]:[0-5][0-9]', retained)
    assert retained.replace(b'\r', b'') == b'\n' + frames[1].replace(b'\x1b[E', b'\n') + b'\n'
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
        marker = pathlib.Path('dialog.pid')
        while not marker.exists() and time.monotonic() < deadline:
            time.sleep(.01)
        dialog = pathlib.Path('/proc', marker.read_text())
        assert dialog.exists()
        app.send_signal(signal.SIGINT)
        output, audit = app.communicate(timeout=4)
        assert app.returncode == 0 and not output and b'async RC audit passed' in audit, (app.returncode, output, audit)
        assert not child.exists(), 'location not joined'
        assert not dialog.exists(), 'permission dialog not joined'
    finally:
        if child and child.exists():
            os.kill(int(child.name), signal.SIGKILL)
        if app.poll() is None:
            app.kill()
        app.wait()
        if 'dialog' in globals() and dialog.exists():
            os.kill(int(dialog.name), signal.SIGKILL)
            os.waitpid(int(dialog.name), 0)
PY
rm dialog.pid
FIXTURE_STALL=1 timeout 5 target/program >result 2>audit
[[ -s dialog.pid && ! -d /proc/$(<dialog.pid) ]]
awk '/Have a lovely/ {ok=1} END {exit !ok || NR!=1}' result
awk '/async RC audit passed/ {ok=1} END {exit !ok}' audit
FIXTURE_BUSY=1 timeout 5 target/program >result 2>audit
awk '/Have a lovely/ {ok=1} END {exit !ok || NR!=1}' result
awk '/async RC audit passed/ {ok=1} END {exit !ok}' audit
echo 'weather: no arguments, consented city, one bounded GET, denial, cancellation, busy worker, balanced owners'
