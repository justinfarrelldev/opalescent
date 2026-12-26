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
