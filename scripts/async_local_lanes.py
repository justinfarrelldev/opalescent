"""Two bounded Linux fixture lanes. Never build the compiler or share audit objects."""
import ctypes
from contextlib import ExitStack
import os
from pathlib import Path
import shutil
import signal
import subprocess
import sys
import tempfile
import time


# One lane owns all native-test invocations and explicit worker probes. The
# second runs ordinary programs and their independent sanitizer fixtures.
ORDINARY = {'memory_sanitizer', 'perceus_differential'}
stop = 0


def interrupted(number, _frame):
    # Never unwind through Popen or cleanup. A newly spawned child must first
    # be registered, and another signal must not interrupt the final joins.
    global stop
    stop = stop or 128 + number


def supervise():
    # GNU timeout and fixture workers can create new process groups. Adopt
    # descendants if a shell exits before its watchdog, even across sessions.
    pr_set_child_subreaper = 36
    if ctypes.CDLL(None, use_errno=True).prctl(pr_set_child_subreaper, 1, 0, 0, 0):
        raise OSError(ctypes.get_errno(), 'cannot supervise fixture descendants')
    signal.signal(signal.SIGTERM, interrupted)
    signal.signal(signal.SIGINT, interrupted)
    signal.signal(signal.SIGHUP, interrupted)


def retire_children():
    # This process is single-threaded and the sole reaper. Each PID below is
    # still our child (possibly a zombie), so it cannot be recycled before
    # the next wait. Killing a parent exposes its surviving children to us.
    children = Path(f'/proc/self/task/{os.getpid()}/children')
    deadline = time.monotonic() + 0.5
    while True:
        try:
            while os.waitpid(-1, os.WNOHANG)[0]:
                pass
        except ChildProcessError:
            return
        action = signal.SIGTERM if time.monotonic() < deadline else signal.SIGKILL
        for pid in children.read_text().split():
            try:
                os.kill(int(pid), action)
            except ProcessLookupError:
                pass
        time.sleep(0.01)


def sufficient_limits(root, membership):
    """Check every cgroup v2 ancestor, including shared memory headroom."""
    parts = Path(membership).parts
    if not parts or parts[0] != '/' or '..' in parts:
        return False
    scope = root
    try:
        # Mountinfo can show '/' for a delegated namespace. The kernel
        # exposes cgroup.type and resource knobs only below the global
        # root. Inspect the directory as a whole so unreadable != absent.
        names = {entry.name for entry in root.iterdir()}
        if 'cgroup.controllers' not in names or names & {'cgroup.type', 'cpu.max', 'memory.max'}:
            return False
        for part in parts[1:]:
            scope /= part
            quota, period = (scope / 'cpu.max').read_text().split()
            if int(period) <= 0 or (quota != 'max' and int(quota) < 4 * int(period)):
                return False
            used = int((scope / 'memory.current').read_text())
            for name in ['memory.max', 'memory.high']:
                cap = (scope / name).read_text().strip()
                if cap != 'max' and int(cap) - used < 2 * 1024**3:
                    return False
        return True
    except (OSError, ValueError):
        return False


def can_overlap():
    try:
        if os.environ.get('OPAL_ASYNC_SERIAL') == '1' or len(os.sched_getaffinity(0)) < 4:
            return False
        available = next(line for line in Path('/proc/meminfo').read_text().splitlines()
                         if line.startswith('MemAvailable:'))
        if int(available.split()[1]) < 3 * 1024 * 1024:
            return False
        # Unknown, hybrid or delegated mount layout: stay serial.
        membership, = Path('/proc/self/cgroup').read_text().splitlines()
        if not membership.startswith('0::/'):
            return False
        mounts = Path('/proc/self/mountinfo').read_text().splitlines()
        mount, = [line.split() for line in mounts if ' - cgroup2 ' in line]
        return mount[3] == '/' and sufficient_limits(Path(mount[4]), membership[3:])
    except (OSError, ValueError, StopIteration):
        return False


def shell_status(code):
    return code if code >= 0 else 128 - code


def supervised(command, env):
    child = subprocess.Popen(command, env=env, start_new_session=True)
    while not stop:
        code = child.poll()
        if code is not None:
            return shell_status(code)
        time.sleep(0.01)
    return stop


def report(name, log, status):
    # A slow consumer can block even the final flush. Keep all writes to
    # inherited stdout in a supervised child, without changing the caller's
    # file status flags or relying on Python interrupting a buffered write.
    result = f'failed {name}: status {status}' if status else f'verified {name}'
    with log.open('ab') as output:
        output.write(f'{result}\n'.encode())
    copy = 'import shutil,sys; shutil.copyfileobj(open(sys.argv[1], "rb"), sys.stdout.buffer)'
    return supervised([sys.executable, '-I', '-S', '-c', copy, log], os.environ)


def run(suites, scratch, env, resources):
    driver = scratch / 'driver'
    driver.mkdir()
    # Native builds ask for the compiler version before each fresh link.
    # Preserve the probe verbatim without starting a Python VM for it.
    shim = driver / 'cc'
    shim.write_text('''#!/bin/sh
if [ "$#" = 1 ] && [ "$1" = --version ]; then exec "$OPAL_FIXTURE_CC" "$@"; fi
exec python3 -BS "$OPAL_FIXTURE_LINK" "$@"
''')
    shim.chmod(0o700)
    stores = [scratch / 'native', scratch / 'ordinary']
    for store in stores:
        store.mkdir()
    instrumented = dict(env, OPAL_FIXTURE_CC=shutil.which('cc'), PATH=f"{driver}:{env['PATH']}",
                        OPAL_FIXTURE_LINK=str(Path(__file__).resolve().with_name('async_fixture_link.py')))
    if Path(__file__).with_name('async_fixture_objects.py').is_file():
        sys.dont_write_bytecode = True
        import async_fixture_objects as objects
        identity = objects.toolchain(instrumented['OPAL_FIXTURE_CC'])
        stage = identity and objects.setup(Path('target/async-fixtures'), [s.name for s in stores])
        if stage:
            instrumented['OPAL_FIXTURE_STAGE'] = str(Path(resources.enter_context(stage)).resolve())
            instrumented['OPAL_FIXTURE_TOOLCHAIN'] = identity
            if objects.supports_asan_outlining(instrumented['OPAL_FIXTURE_CC']):
                instrumented['OPAL_FIXTURE_OUTLINE_ASAN'] = '1'
            # Keep custom toolchains untouched. On system GCC use GNU gold
            # only for this gate's fresh links, never for production builds.
            if shutil.which('ld.gold') == '/usr/bin/ld.gold' and shutil.which('ld') == '/usr/bin/ld':
                instrumented['OPAL_FIXTURE_GOLD'] = '1'
    lanes = [[name for name in suites if name not in ORDINARY],
             [name for name in suites if name in ORDINARY]] if can_overlap() else [suites.copy()]
    active = {}
    completed = {}
    reports = suites.copy()
    failure = 0
    while not stop and (active or (not failure and any(lanes))):
        for index, pending in enumerate(lanes):
            if not pending or index in active or failure or stop:
                continue
            name = pending.pop(0)
            store = stores[int(name in ORDINARY)]
            if 'OPAL_FIXTURE_TOOLCHAIN' in instrumented:
                instrumented['OPAL_FIXTURE_BUILD'] = str(Path('target/async-fixtures', store.name).resolve())
            with (scratch / name).open('wb') as log:
                child = subprocess.Popen([f'scripts/async_{name}.sh'], start_new_session=True,
                                         env=dict(instrumented, OPAL_FIXTURE_OBJECTS=str(store)),
                                         stdout=log, stderr=subprocess.STDOUT)
            active[index] = (name, child)
        # Nonblocking waits keep cancellation responsive even if a child has
        # started a new session. Never reap an unrelated adopted descendant
        # as the successful completion of a suite.
        for index, (name, child) in list(active.items()):
            code = child.poll()
            if code is not None:
                del active[index]
                completed[name] = shell_status(code)
                failure = failure or completed[name]
        while not stop and reports and reports[0] in completed:
            ready = reports.pop(0)
            error = report(ready, scratch / ready, completed[ready])
            failure = failure or error
        if active:
            time.sleep(0.01)
    for name in reports:
        if not stop and name in completed:
            error = report(name, scratch / name, completed[name])
            failure = failure or error
    return stop or failure


def main(suites):
    supervise()
    with tempfile.TemporaryDirectory() as tmp, ExitStack() as resources:
        env = dict(os.environ, TMPDIR=tmp)
        env.pop('OPAL_FIXTURE_CC', None)
        env.pop('OPAL_FIXTURE_OBJECTS', None)
        env.pop('OPAL_FIXTURE_BUILD', None)
        env.pop('OPAL_FIXTURE_TOOLCHAIN', None)
        env.pop('OPAL_FIXTURE_OUTLINE_ASAN', None)
        env.pop('OPAL_FIXTURE_GOLD', None)
        env.pop('OPAL_FIXTURE_STAGE', None)
        try:
            status = run(suites, Path(tmp), env, resources)
            # Use the original toolchain, not the instrumented cc, for the
            # real input and weather gates. Keep supervising their children.
            for command in [['python3', 'scripts/async_input_test.py'],
                            ['timeout', '30', env['OPAL_COMPILER'], 'test', '--root',
                             'test-projects/weather-greeting']]:
                if status or stop:
                    break
                status = supervised(command, env)
        finally:
            retire_children()
        return stop or status


if __name__ == '__main__':
    sys.exit(main(sys.argv[1:]))
