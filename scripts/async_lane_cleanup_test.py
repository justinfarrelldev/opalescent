"""Exercise real Linux gate interruption without compiling projects or using the network."""
import os
from pathlib import Path
import signal
import shutil
import subprocess
import tempfile
import time


with tempfile.TemporaryDirectory() as directory:
    root = Path(directory)
    scripts = root / 'scripts'
    scripts.mkdir()
    for name in ['async_local_test.sh', 'async_local_lanes.py', 'async_native_fixture.sh',
                 'async_fixture_link.py', 'test_host_path.sh']:
        shutil.copy2(Path(__file__).with_name(name), scripts)
    # GNU timeout creates its own process group. Its nested child must not
    # survive a signal sent to the gate PID alone, even when TERM is ignored.
    (root / 'waiter').write_text('''#!/bin/bash
trap '' TERM
printf '%s %s %s\\n' "$$" "$OPAL_FIXTURE_OBJECTS" "$TMPDIR" > "$1.pid"
exec sleep 20
''')
    (root / 'waiter').chmod(0o755)
    for suite in ['provider_test', 'perceus_differential', 'memory_sanitizer', 'storage_test']:
        probe = scripts / f'async_{suite}.sh'
        probe.write_text(f'#!/bin/bash\ntimeout 18 ./waiter {suite}\n')
        probe.chmod(0o755)
    gate = subprocess.Popen([scripts / 'async_local_test.sh'], cwd=root,
                            env=dict(os.environ, TMPDIR=directory, OPAL_COMPILER='/bin/true'),
                            start_new_session=True)
    try:
        deadline = time.monotonic() + 5
        while not (root / 'provider_test.pid').exists():
            assert time.monotonic() < deadline and gate.poll() is None
            time.sleep(0.01)
        gate.terminate()
        time.sleep(0.03)
        if gate.poll() is None:
            gate.send_signal(signal.SIGTERM)
        status = gate.wait(timeout=4)
        assert status == 143, status
        for probe in root.glob('*.pid'):
            pid, store, _ = probe.read_text().split()
            assert not Path('/proc', pid).exists(), f'surviving descendant {pid}'
            assert not Path(store).exists(), store
    finally:
        # This fixture must clean up even when testing the old broken runner.
        for probe in root.glob('*.pid'):
            try:
                pid = int(probe.read_text().split()[0])
                os.killpg(os.getpgid(pid), signal.SIGKILL)
            except ProcessLookupError:
                pass
        if gate.poll() is None:
            os.killpg(gate.pid, signal.SIGKILL)
            gate.wait()
    print('async lanes: PID-only termination reaped nested timeout workers and removed both stores')

    # Force overlap only in a synthetic runner with tiny shell fixtures. Keep
    # stdout open but unread until the reporter has filled the pipe.
    probe = '''import async_local_lanes as lanes, sys
lanes.can_overlap = lambda: True
sys.exit(lanes.main(['provider_test', 'perceus_differential']))'''
    (scripts / 'async_provider_test.sh').write_text('''#!/bin/bash
while [[ ! -s blocked.pid ]]; do sleep .01; done
head -c 1048576 /dev/zero
''')
    (scripts / 'async_perceus_differential.sh').write_text('#!/bin/bash\ntimeout 18 ./waiter blocked\n')
    env = dict(os.environ, PYTHONPATH=str(scripts), TMPDIR=directory, OPAL_COMPILER='/bin/true')
    gate = subprocess.Popen(['python3', '-B', '-c', probe], cwd=root, env=env,
                            stdout=subprocess.PIPE, start_new_session=True)
    try:
        import select
        assert select.select([gate.stdout], [], [], 5)[0] and (root / 'blocked.pid').exists()
        pid, store, _ = (root / 'blocked.pid').read_text().split()
        gate.terminate()
        assert gate.wait(timeout=4) == 143
        assert not Path('/proc', pid).exists() and not Path(store).exists()
    finally:
        gate.stdout.close()
        if gate.poll() is None:
            gate.terminate()
            gate.wait(timeout=4)
    print('async lanes: undrained output did not prevent descendant cleanup')
