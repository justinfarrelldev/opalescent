"""Two bounded Linux fixture lanes. Never build the compiler or share audit objects."""
import os
from pathlib import Path
import shutil
import signal
import subprocess
import sys
import tempfile


# Keep all worker and host replay suites together. The other lane only runs
# small, serial C probes and ordinary programs in disposable directories.
ORDINARY = {'memory_sanitizer', 'output_test', 'output_parity', 'storage_test'}


def can_overlap():
    if os.environ.get('OPAL_ASYNC_SERIAL') == '1' or len(os.sched_getaffinity(0)) < 4:
        return False
    try:
        available = next(line for line in Path('/proc/meminfo').read_text().splitlines()
                         if line.startswith('MemAvailable:'))
        if int(available.split()[1]) < 3 * 1024 * 1024:
            return False
        limit = Path('/sys/fs/cgroup/memory.max')
        if limit.exists() and (cap := limit.read_text().strip()) != 'max':
            used = int(limit.with_name('memory.current').read_text())
            if int(cap) - used < 2 * 1024**3:
                return False
        return True
    except (OSError, ValueError, StopIteration):
        return False


def report(name, log, passed):
    with log.open('rb') as source:
        shutil.copyfileobj(source, sys.stdout.buffer)
    if passed:
        sys.stdout.buffer.write(f'verified {name}\n'.encode())
    sys.stdout.buffer.flush()


def run(suites, scratch):
    cache = Path(os.environ['OPAL_FIXTURE_OBJECTS'])
    ordinary = scratch / 'ordinary'
    ordinary.mkdir()
    # A lane owns the same store throughout, but never races a second link
    # against a .pending object. No worker executes cached test results.
    lanes = [[name for name in suites if name not in ORDINARY],
             [name for name in suites if name in ORDINARY]] if can_overlap() else [suites.copy()]
    active = {}
    completed = {}
    reports = suites.copy()
    failure = 0
    try:
        while active or (not failure and any(lanes)):
            for index, pending in enumerate(lanes):
                if not pending or index in active or failure:
                    continue
                name = pending.pop(0)
                store = ordinary if name in ORDINARY else cache
                env = dict(os.environ, OPAL_FIXTURE_OBJECTS=str(store))
                with (scratch / name).open('wb') as log:
                    child = subprocess.Popen([f'scripts/async_{name}.sh'], env=env,
                                             stdout=log, stderr=subprocess.STDOUT,
                                             start_new_session=True)
                active[index] = (name, child)
            # Reap either lane immediately. On failure, stop admitting work
            # but let the other fixture finish and run its EXIT trap.
            pid, status = os.wait()
            index = next(key for key, (_, child) in active.items() if child.pid == pid)
            name, child = active.pop(index)
            child.returncode = os.waitstatus_to_exitcode(status)
            if child.returncode:
                failure = failure or (child.returncode if child.returncode > 0 else 128 - child.returncode)
            completed[name] = child.returncode == 0
            # Report in the same order as serial execution, without keeping
            # whole fixture logs in memory or interleaving diagnostics.
            while reports and reports[0] in completed:
                ready = reports.pop(0)
                report(ready, scratch / ready, completed[ready])
    finally:
        for _, child in active.values():
            try:
                os.killpg(child.pid, signal.SIGTERM)
            except ProcessLookupError:
                pass
        for _, child in active.values():
            child.wait()
    for name in reports:
        if name in completed:
            report(name, scratch / name, completed[name])
    return failure


def interrupted(number, _frame):
    raise SystemExit(128 + number)


if __name__ == '__main__':
    signal.signal(signal.SIGTERM, interrupted)
    signal.signal(signal.SIGINT, interrupted)
    with tempfile.TemporaryDirectory() as tmp:
        sys.exit(run(sys.argv[1:], Path(tmp)))
