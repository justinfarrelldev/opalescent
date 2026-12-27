"""Incremental GCC objects for the Linux gate. Never store linked programs or outcomes."""
import hashlib
import os
from pathlib import Path
import re
import shutil
import subprocess
import tempfile


ASAN_OUTLINE_PARAMETER = '--param=asan-instrumentation-with-call-threshold='


def digest(path):
    with path.open('rb') as source:
        check = hashlib.sha256()
        for data in iter(lambda: source.read(262144), b''):
            check.update(data)
        return check.hexdigest()


def toolchain(driver):
    """Only the known system GCC path; custom wrappers remain one-run builds."""
    binary = Path(driver).resolve()
    if binary.parent != Path('/usr/bin') or not re.fullmatch(r'(?:[\w-]+-)?gcc-[0-9]+', binary.name):
        return None
    if any(key in os.environ for key in ('GCC_EXEC_PREFIX', 'COMPILER_PATH', 'GCC_SPECS', 'LD_PRELOAD')):
        return None
    key = hashlib.sha256(Path(__file__).read_bytes())
    for entry in ['cc1', 'as']:
        name = subprocess.check_output([driver, '-print-prog-name=' + entry], text=True).strip()
        path = shutil.which(name)
        if not path:
            return None
        key.update(digest(Path(path)).encode())
    key.update(digest(binary).encode())
    key.update(subprocess.check_output([driver, '-dumpspecs']))
    return key.hexdigest()


def supports_asan_outlining(driver):
    result = subprocess.run([driver, '--help=params'], stdout=subprocess.PIPE, stderr=subprocess.DEVNULL)
    return result.returncode == 0 and ASAN_OUTLINE_PARAMETER.encode() in result.stdout


def prune(directory):
    # Other checkouts and the other lane never share this directory. Keep
    # only the most recently used 128 units, removed by normal cargo clean.
    directory.mkdir(mode=0o700, parents=True, exist_ok=True)
    files = []
    for path in directory.glob('*.o'):
        try:
            files.append((path.stat().st_mtime_ns, path))
        except FileNotFoundError:
            continue  # Evicted concurrently.
    for _, path in sorted(files, reverse=True)[128:]:
        path.unlink(missing_ok=True)
        path.with_suffix('.sha256').unlink(missing_ok=True)


    for stamp in directory.glob('*.sha256'):
        if not stamp.with_suffix('.o').exists():
            stamp.unlink(missing_ok=True)


def setup(root, stores):
    """Own all pending writes until the supervisor has reaped its children."""
    try:
        for store in stores:
            directory = root / store
            prune(directory)
            with tempfile.TemporaryFile(dir=directory):
                pass
        return tempfile.TemporaryDirectory(dir=root, prefix='building-')
    except OSError:
        return None  # A read-only checkout can still run the serial gate.


def build(driver, flags, source, destination, ephemeral=()):
    """Fingerprint *actual* expanded inputs including transitive system headers.

    Only compiler line markers for disposable roots are normalized. A path
    appearing in program data (e.g. __FILE__) remains part of the key. Compile
    the exact expansion used to compute the fingerprint, never a second read.
    """
    directory = Path(os.environ['OPAL_FIXTURE_BUILD'])
    if os.environ.get('OPAL_FIXTURE_OUTLINE_ASAN') == '1' and '-fsanitize=address,undefined' in flags:
        # Keep the same ASan accesses and UBSan checks; emit ASan accesses
        # as libasan calls rather than recompiling inline check sequences.
        flags = [*flags, ASAN_OUTLINE_PARAMETER + '0']
    result = subprocess.run([driver, *flags, '-E', source], stdout=subprocess.PIPE)
    result.check_returncode()
    expanded = result.stdout
    # Unlike __FILE__, GCC's builtin is expanded after preprocessing.
    if b'__builtin_FILE' in expanded:
        ephemeral = ()
    for index, root in enumerate(ephemeral):
        prefix = re.escape(os.fsencode(Path(root).absolute()))
        expanded = re.sub(rb'(?m)^(# [0-9]+ ")' + prefix + rb'/',
                          rb'\g<1>fixture-' + str(index).encode() + b'/', expanded)
    settings = [os.environ['OPAL_FIXTURE_TOOLCHAIN'],
                *(str(flag) for flag in flags if not isinstance(flag, Path))]
    key = hashlib.sha256(os.fsencode(repr(settings)) + b'\0' + expanded).hexdigest()
    obj = directory / (key + '.o')
    checksum = obj.with_suffix('.sha256')
    try:
        directory.mkdir(mode=0o700, parents=True, exist_ok=True)
        shutil.copyfile(obj, destination)
        if digest(destination).encode() == checksum.read_bytes():
            os.utime(obj, None)
            return
    except OSError:
        pass  # Missing or inaccessible cache: compile the private object.
    subprocess.run([driver, *flags, '-x', 'cpp-output', '-c', '-', '-o', destination],
                   input=expanded, check=True)
    try:
        publish(destination, obj, checksum)
    except OSError:
        pass  # Cache failure cannot invalidate a successful private build.


def publish(destination, obj, checksum):
    # Never expose a partially written file. Another gate may rebuild or
    # evict it; a missing/mismatched checksum always forces recompilation.
    with tempfile.TemporaryDirectory(dir=os.environ['OPAL_FIXTURE_STAGE']) as scratch:
        pending = Path(scratch) / 'unit.o'
        shutil.copyfile(destination, pending)
        stamp = pending.with_suffix('.sha256')
        stamp.write_text(digest(pending))
        pending.replace(obj)
        stamp.replace(checksum)


def standalone(driver, args):
    """Only the repository's standalone sanitized C probes, not registries."""
    if '-fsanitize=address,undefined' not in args or args.count('-o') != 1:
        return False
    flags, units, roots = [], [], []
    output = Path(args[args.index('-o') + 1])
    skip = False
    for index, arg in enumerate(args):
        if skip:
            skip = False
        elif arg == '-o':
            skip = True
        elif arg == '-I':
            if args[index + 1] not in ('runtime', 'tests'):
                return False
            flags.extend([arg, args[index + 1]])
            skip = True
        elif not arg.startswith('-') and arg.endswith('.c'):
            path = Path(arg)
            if path.parent == output.parent and path.name in ('cases.c', 'output.c'):
                roots = [path.parent]
            elif not (arg.startswith(('tests/async_', 'runtime/opal_')) and path.parent in (Path('tests'), Path('runtime'))):
                return False
            units.append(index)
        elif (arg in ('-c', '-ldl', '-lm') or arg.startswith('-Wl,')
              or (not arg.startswith('-') and arg.endswith('.o'))):
            continue
        elif arg.startswith('-D') or arg in ('-std=gnu11', '-pthread', '-no-pie', '-ffunction-sections',
                     '-Werror=return-type', '-fno-builtin-memset', '-fsanitize=address,undefined',
                     '-DOPAL_VIRTUAL_TEST_REPLAY'):
            flags.append(arg)
        else:
            return False
    if not units or ('-c' in args and len(units) != 1):
        return False
    for index in units:
        obj = output if '-c' in args else output.with_name(f'{output.name}.{index}.o')
        build(driver, flags, Path(args[index]), obj, roots)
        args[index] = str(obj)
    return '-c' in args
