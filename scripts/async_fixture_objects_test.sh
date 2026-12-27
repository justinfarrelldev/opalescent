#!/usr/bin/env bash
# Separate cold and warm gate stores; always link and run a fresh executable.
set -euo pipefail
cd "$(dirname "$0")/.."
root=$PWD
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
cd "$tmp"
export OPAL_FIXTURE_CC=$(command -v cc) OPAL_FIXTURE_BUILD=$tmp/target
export OPAL_FIXTURE_TOOLCHAIN=synthetic OPAL_FIXTURE_STAGE=$tmp/stage
mkdir "$OPAL_FIXTURE_STAGE"
export OPAL_FIXTURE_OBJECTS=$tmp/one
mkdir one two tests runtime
printf 'int probe(int n){return n+2147483647;}\n' >runtime/probe.h
printf '#include "../runtime/probe.h"\nint main(int argc, char **argv){return probe(argc);}\n' > tests/async_example.c
cc_fixture() { python3 "$root/scripts/async_fixture_link.py" "$@"; }
probe() {
    rm -f program
    cc_fixture -std=gnu11 -no-pie -fsanitize=address,undefined tests/async_example.c -o program "$@"
    local status=0
    UBSAN_OPTIONS=halt_on_error=1:exitcode=86 ./program 2>log || status=$?
    [[ $status == 86 && $(<log) == *'signed integer overflow'* ]]
}
count() {
    local objects=(target/*.o)
    [[ -f ${objects[0]} && ${#objects[@]} == "$1" ]] || { echo "expected $1 instrumented objects" >&2; exit 1; }
}
probe
count 1
export OPAL_FIXTURE_OBJECTS=$tmp/two
probe
count 1
probe -DSECOND_PROFILE
count 2
printf 'int probe(int n){return n+2147483646;}\n' >runtime/probe.h
cc_fixture -std=gnu11 -no-pie -fsanitize=address,undefined tests/async_example.c -o program
status=0
UBSAN_OPTIONS=halt_on_error=1:exitcode=86 ./program || status=$?
[[ $status == 255 ]]
count 3
# A damaged object must be recompiled, not handed to the linker.
for object in target/*.o; do printf 'damaged' >"$object"; done
cc_fixture -std=gnu11 -no-pie -fsanitize=address,undefined tests/async_example.c -o program
status=0
./program || status=$?
[[ $status == 255 ]]
count 3
printf 'int main(void){return 0;}\n' >native-registry.c
cc_fixture -std=gnu11 -no-pie -fsanitize=address,undefined native-registry.c -o program
./program
count 3
# Use another pair of per-run stores and disposable runtime paths. Even a
# warm runtime must link the current registry, never the previous executable.
for revision in 1 2; do
    dir=$tmp/opal_runtime_$revision
    export OPAL_FIXTURE_OBJECTS=$tmp/build-$revision
    mkdir "$dir" "$OPAL_FIXTURE_OBJECTS"
    printf 'int value(void) { return 40; }\n' >"$dir/opal_runtime.c"
    printf '#include "%s/opal_runtime.c"\n' "$dir" >audit.c
    printf 'int value(void); int main(void){return value()+%d;}\n' "$revision" >native-registry.c
    cc_fixture -I "$dir" -no-pie -fsanitize=address,undefined native-registry.c audit.c -o program
    status=0
    ./program || status=$?
    [[ $status == $((40+revision)) ]]
    count 4
done
# An option whose spelling ends in .o is not a link input.
printf '#define FORCED 1\n' >forced.o
printf '#ifndef FORCED\n#error lost preprocessor option\n#endif\nint main(void){return 0;}\n' >tests/async_forced.c
cc_fixture -std=gnu11 -no-pie -fsanitize=address,undefined -Wp,-include,forced.o tests/async_forced.c -o program
./program
count 4
printf '#include <stdio.h>\nint main(void){puts(__builtin_FILE());return 0;}\n' >output.c
cc_fixture -std=gnu11 -no-pie -fsanitize=address,undefined "$tmp/output.c" -o "$tmp/program"
[[ $(./program) == "$tmp/output.c" ]]
PYTHONPATH="$root/scripts" python3 -B - <<'PY'
import os
import subprocess
from pathlib import Path
from unittest.mock import patch
import async_fixture_objects as objects
with patch.object(Path, 'glob', return_value=[Path('already-evicted.o')]):
    objects.prune(Path('target'))
driver = os.environ['OPAL_FIXTURE_CC']
source = Path('late.c')
source.write_text('int main(void){return 17;}')
with patch.object(Path, 'replace', side_effect=OSError('cache full')):
    objects.build(driver, [], source, Path('late.o'))
subprocess.run([driver, 'late.o', '-o', 'late'], check=True)
assert subprocess.run(['./late']).returncode == 17
orphan = Path('target/evicted.sha256')
orphan.touch()
objects.prune(orphan.parent)
assert not orphan.exists()
Path('unwritable').touch()
assert objects.setup(Path('unwritable/cache'), ['native', 'ordinary']) is None
PY
echo 'async objects: warm sanitizer, flags, transitive header, corruption and fresh registry checked'

# A cold fixture object can use calls instead of inline ASan access checks.
# Check the lowering in the object and provoke the check in a fresh link.
if [[ $($OPAL_FIXTURE_CC --help=params 2>/dev/null || :) == *asan-instrumentation-with-call-threshold* ]]; then
    export OPAL_FIXTURE_OUTLINE_ASAN=1
    tee tests/async_asan_access.c >/dev/null <<'C'
#include <stdlib.h>
static int read_value(const volatile int *values) { return *values; }
int main(int argc, char **argv) {
    int *values = calloc(1, sizeof(*values));
    if (!values) return 2;
    if (argc > 2) return 0;
    int value = read_value(values + (argc - 1));
    free(values);
    return value;
}
C
    cc_fixture -std=gnu11 -no-pie -fsanitize=address,undefined -c tests/async_asan_access.c -o access.o
    nm -u access.o | awk '$NF == "__asan_load4" {found=1} END {exit !found}'
    cc_fixture -std=gnu11 -no-pie -fsanitize=address,undefined access.o -o program
    ASAN_OPTIONS=detect_leaks=1:halt_on_error=1 ./program
    status=0
    ASAN_OPTIONS=detect_leaks=1:halt_on_error=1:exitcode=86 ./program overflow 2>log || status=$?
    [[ $status == 86 && $(<log) == *'AddressSanitizer: heap-buffer-overflow'* ]]
    status=0
    ASAN_OPTIONS=detect_leaks=1:halt_on_error=1:exitcode=86 ./program leave allocated 2>log || status=$?
    [[ $status == 86 && $(<log) == *'LeakSanitizer: detected memory leaks'* ]]
    printf 'int probe(int n){return n+2147483647;}\n' >runtime/probe.h
    probe
    echo 'async objects: outlined GCC profile detects ASan, LSan and UBSan failures'
fi
