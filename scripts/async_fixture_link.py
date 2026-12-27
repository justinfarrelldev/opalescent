#!/usr/bin/env python3
"""One serial test gate, one compiler, one private temporary object store.

This sits *below* the audit drivers, so it sees their final sanitizer flags,
wrapped runtime source and extra declarations. Never cache program objects,
registries, executables, or results. Unknown driver shapes pass through.
"""
import hashlib
import os
from pathlib import Path
import sys


def profile(args):
    if args.count('-I') != 1 or args.count('-o') != 1 or args[-1] in ('-I', '-o'):
        return None
    include = Path(args[args.index('-I') + 1])
    if not include.name.startswith('opal_runtime_') or not (include / 'opal_runtime.c').is_file():
        return None
    flags = []
    inputs = iter(args)
    for arg in inputs:
        if arg in ('-I', '-o'):
            next(inputs)
        elif (not arg.startswith('-') and arg.endswith(('.c', '.o'))) or arg.startswith(('-Wl,', '-l')):
            continue
        elif arg in ('-no-pie', '-pthread', '-fno-omit-frame-pointer') or arg.startswith(('-D', '-fsanitize=')):
            flags.append(arg)
        else:
            return None
    return include, flags, ['-I', include]


def reload_profile(args):
    """Only the Linux checked-image command; leave its export map on the link."""
    if (args[:5] != ['-shared', '-Wl,-Bsymbolic,-z,defs', '-Xlinker', '--version-script', '-Xlinker']
            or args[6:7] != ['-fPIC'] or args[-5:-1] != ['-pthread', '-lm', '-ldl', '-o']):
        return None
    objects = args[7:-6]
    if not objects or any(arg.startswith('-') or not arg.endswith('.o') for arg in objects):
        return None
    source = Path(args[-6])
    if source.name != 'opal_runtime.c' or not source.parent.name.startswith('opal_runtime_'):
        return None
    return source.parent, ['-shared', '-fPIC', '-pthread'], []


def runtime_input(source, include):
    if source.parent == include and (source.name == 'opal_runtime.c' or source.name.startswith('opal_testing_')):
        return source.read_bytes()
    if source.name not in ('runtime.c', 'audit.c'):
        return None
    # The wrappers include the ephemeral translation unit first, followed
    # by fixed audit files from this checkout. Normalize only that first path.
    first, _, rest = source.read_bytes().partition(b'\n')
    runtime = include / 'opal_runtime.c'
    if first != os.fsencode(f'#include "{runtime}"'):
        return None
    inputs = [runtime.read_bytes(), rest]
    for line in rest.splitlines():
        if line.startswith(b'#include "') and line.endswith(b'"'):
            inputs.append(Path(os.fsdecode(line[10:-1])).read_bytes())
    return b'\0'.join(inputs)


def prepare(driver, args, include, flags, include_flags):
    cache = Path(os.environ['OPAL_FIXTURE_OBJECTS'])
    common = hashlib.sha256(os.fsencode(repr(flags)))
    for header in sorted(include.glob('*.h')):
        common.update(os.fsencode(header.name) + b'\0')
        common.update(hashlib.sha256(header.read_bytes()).digest())
    for index, arg in enumerate(args):
        if arg.startswith('-') or not arg.endswith('.c'):
            continue
        source = Path(arg)
        contents = runtime_input(source, include)
        if contents is None:
            continue
        key = common.copy()
        key.update(os.fsencode(source.name) + b'\0' + contents)
        obj = cache / (key.hexdigest() + '.o')
        if not obj.exists():
            import tempfile
            with tempfile.TemporaryDirectory(dir=cache) as scratch:
                pending = Path(scratch) / source.with_suffix('.o').name
                if incremental:
                    import async_fixture_objects as objects
                    objects.build(driver, [*flags, *include_flags], source, pending, [include, source.parent])
                else:
                    import subprocess
                    result = subprocess.run([driver, *flags, *include_flags, '-c', source, '-o', pending])
                    if result.returncode:
                        sys.exit(result.returncode)
                pending.replace(obj)
        args[index] = str(obj)


if __name__ == '__main__':
    driver = os.environ['OPAL_FIXTURE_CC']
    args = sys.argv[1:]
    if args == ['--version']:
        os.execv(driver, [driver, *args])
    incremental = all('OPAL_FIXTURE_' + key in os.environ for key in ('BUILD', 'TOOLCHAIN', 'STAGE'))
    sys.dont_write_bytecode = True
    if (selected := reload_profile(args)) is not None:
        prepare(driver, args, *selected)
    elif (selected := profile(args)) is not None:
        prepare(driver, args, *selected)
        if incremental and os.environ.get('OPAL_FIXTURE_GOLD') == '1':
            args.insert(0, '-fuse-ld=gold')
    elif incremental and '-fsanitize=address,undefined' in args:
        import async_fixture_objects as objects
        if objects.standalone(driver, args):
            sys.exit(0)
    os.execv(driver, [driver, *args])
