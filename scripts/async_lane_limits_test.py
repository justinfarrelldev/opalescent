"""Admission and simultaneous failures with synthetic limits and tiny fixture shells."""
import os
from pathlib import Path
import subprocess
import sys
import tempfile

sys.dont_write_bytecode = True
import async_local_lanes as lanes


with tempfile.TemporaryDirectory() as directory:
    root = Path(directory)
    leaf = root / 'tenant/worker'
    leaf.mkdir(parents=True)
    # The global cgroup2 root has no per-group cgroup.type or quota files.
    # A private namespace can mount its own root at '/' with 'max' limits.
    (root / 'cgroup.controllers').write_text('cpu memory')
    for scope in [leaf.parent, leaf]:
        for name, value in [('memory.max', 'max'), ('memory.high', 'max'),
                            ('cpu.max', 'max 100000'), ('memory.current', '0')]:
            (scope / name).write_text(value)
    assert lanes.sufficient_limits(root, '/tenant/worker')
    (root / 'cgroup.type').write_text('domain')
    assert not lanes.sufficient_limits(root, '/tenant/worker')
    (root / 'cgroup.type').unlink()
    for scope in [leaf, leaf.parent]:
        for name, value in [('memory.max', '1048576'), ('memory.high', '100000'),
                            ('cpu.max', '150000 100000')]:
            limit = scope / name
            previous = limit.read_text()
            limit.write_text(value)
            assert not lanes.sufficient_limits(root, '/tenant/worker')
            limit.write_text(previous)
    assert not lanes.sufficient_limits(root, '/tenant/../worker')
    (leaf / 'cpu.max').unlink()
    assert not lanes.sufficient_limits(root, '/tenant/worker')

    scripts = root / 'scripts'
    scripts.mkdir()
    for name, code in [('native_owners', 17), ('memory_sanitizer', 39)]:
        script = scripts / f'async_{name}.sh'
        script.write_text(f'#!/bin/sh\nexit {code}\n')
        script.chmod(0o755)
    # Only the synthetic two-exit probe forces both lanes. The real gate
    # cannot override an unsafe or unknown resource decision.
    probe = '''import async_local_lanes as lanes,sys
lanes.can_overlap = lambda: True
sys.exit(lanes.main(['native_owners','memory_sanitizer']))'''
    result = subprocess.run([sys.executable, '-B', '-c', probe], cwd=root, timeout=5,
                            env=dict(os.environ, PYTHONPATH=str(Path(lanes.__file__).parent),
                                     OPAL_COMPILER='/bin/false'), capture_output=True)
    assert result.returncode in (17, 39), result
    assert result.stdout.splitlines() == [b'failed native_owners: status 17',
                                         b'failed memory_sanitizer: status 39'], result
    print('async lanes: effective limits and both failure statuses checked')
    (scripts / 'async_input_test.py').write_text('import os,signal;os.kill(os.getpid(),signal.SIGKILL)')
    result = subprocess.run([sys.executable, '-B', lanes.__file__], cwd=root, timeout=5,
                            env=dict(os.environ, OPAL_COMPILER='/bin/false'))
    assert result.returncode == 137, result
    print('async lanes: final signal status preserved')
