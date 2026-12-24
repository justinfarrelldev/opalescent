#!/usr/bin/env bash
# The isolated compiler shim may reuse runtime inputs, not generated fixtures.
set -euo pipefail
cd "$(dirname "$0")/.."
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
export REAL_DRIVER=$(command -v cc) RECORD=$tmp/calls
tee "$tmp/record" >/dev/null <<'DRIVER'
#!/usr/bin/env bash
set -eu
for arg in "$@"; do
    case "$arg" in
        */opal_runtime.c|*/audit.c) echo runtime >> "$RECORD" ;;
        */opal_testing_worker.c) echo worker >> "$RECORD" ;;
        */native-registry.c) echo registry >> "$RECORD" ;;
    esac
done
exec "$REAL_DRIVER" "$@"
DRIVER
chmod +x "$tmp/record"
export OPAL_FIXTURE_CC=$tmp/record OPAL_FIXTURE_OBJECTS=$tmp/objects
mkdir "$OPAL_FIXTURE_OBJECTS"
link() {
    local dir=$tmp/opal_runtime_$1
    mkdir "$dir"
    printf '#define VERSION %s\n' "$2" > "$dir/opal_runtime.h"
    printf '#include "opal_runtime.h"\n#include <limits.h>\nint runtime(void){return VERSION + PROFILE;}\nint probe(int n){return INT_MAX + n;}\n' > "$dir/opal_runtime.c"
    printf 'int worker(void){return 7;}\n' > "$dir/opal_testing_worker.c"
    printf '#include "%s/opal_runtime.c"\nint audit(void){return %s;}\n' "$dir" "$3" > "$dir/audit.c"
    printf 'int worker(void), runtime(void), audit(void), probe(int); int main(int argc, char **argv){if(argc>1)return probe(argc); return worker()!=7 || runtime()!=%s || audit()!=%s;}\n' "$(($2+$4))" "$3" > "$dir/native-registry.c"
    python3 scripts/async_fixture_link.py -I "$dir" -DPROFILE="$4" -no-pie -fsanitize=address,undefined \
        "$dir/opal_testing_worker.c" "$dir/native-registry.c" "$dir/audit.c" -o "$dir/program"
    "$dir/program"
}
link one 1 2 3
link two 1 2 3
# Trigger a deliberate diagnostic inside a cached translation unit. Merely
# adding sanitizer libraries to the final link must not satisfy this check.
status=0
UBSAN_OPTIONS=halt_on_error=1:exitcode=86 "$tmp/opal_runtime_two/program" probe 2>"$tmp/report" || status=$?
[[ $status == 86 ]] || { echo "expected UBSan status 86, got $status" >&2; exit 1; }
awk '/opal_runtime.c.*runtime error: signed integer overflow/ {found=1} END {exit !found}' "$tmp/report"
link audit 1 4 3
link flag 1 4 5
link header 2 4 5
awk '{n[$1]++} END { print n["runtime"], "runtimes,", n["worker"], "worker compiles,", n["registry"], "fresh registries";
    exit !(n["runtime"]==4 && n["worker"]==3 && n["registry"]==5) }' "$RECORD"
