#!/usr/bin/env bash
# Linux: pass the integration_e2e executable from `cargo test --no-run
# --features integration --test integration_e2e`. Count work, not wall time.
set -euo pipefail
cd "$(dirname "$0")/.."
exe=${1:?expected the integration_e2e test executable}
REAL_CC=$(command -v cc)
export REAL_CC
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
export CALLS="$tmp/calls" FAIL_ONCE="$tmp/fail-once"
tee "$tmp/cc" >/dev/null <<'DRIVER'
#!/usr/bin/env bash
set -eu
for arg in "$@"; do
    case "$arg" in
        */opal_runtime.c)
            echo runtime >> "$CALLS"
            if awk '/^#define OPAL_SCRIPTED_TERMINAL_FIXTURE/ {found=1} END {exit !found}' "$arg"; then
                echo scripted >> "$CALLS"
            fi
            if [[ -e $FAIL_ONCE ]]; then
                rm "$FAIL_ONCE"
                echo runtime-probe >&2
                exit 17
            fi ;;
        */program.o) echo fixture >> "$CALLS" ;;
        */opal_fs.c|*/opal_fs.o)
            case " $* " in
                *" -fsanitize=address,leak "*) mode=sanitized ;;
                *" -DOPAL_ENABLE_INTERNAL_TESTING "*) mode=counter ;;
                *) mode=filesystem ;;
            esac
            if [[ $arg == *.o ]]; then
                symbols=$(nm -u "$arg")
                if [[ $mode == sanitized ]]; then
                    [[ $symbols == *__asan_* ]]
                else
                    [[ $symbols != *__asan_* ]]
                fi
            fi
            echo "$mode ${arg##*.}" >> "$CALLS"
            if [[ ${SLOW_PROBE:-} == yes ]]; then sleep 6 >/dev/null 2>&1; fi ;;
    esac
done
exec "$REAL_CC" "$@"
DRIVER
chmod +x "$tmp/cc"
export PATH="$tmp:$PATH"
# Each process starts cold. The four different programs must still be linked
# and executed independently, even if two tests request the runtime together.
for threads in 1 2; do
    : > "$CALLS"
    "$exe" --test-threads="$threads" tests::bytes_stdlib::
    awk '$1=="runtime" {r++} $1=="fixture" {f++}
         END {print r+0, "runtime compiles,", f+0, "fixture links"; exit !(r==1 && f==4)}' "$CALLS"
done

# One process, two independent profiles. Every generated executable must
# still run its own real or scripted inputs with the matching runtime.
: > "$CALLS"
"$exe" --test-threads=1 tests::bytes_stdlib:: generated_terminal_fixture_uses_injected_fake_backend \
    generated_terminal_typed_fake_events_expose_variants_and_payloads
awk '$1=="runtime" {r++} $1=="scripted" {s++} $1=="fixture" {f++}
     END {print r+0, "runtime compiles,", s+0, "scripted,", f+0, "fixture links"; exit !(r==2 && s==1 && f==6)}' "$CALLS"

# A failed first compile must fail that test, not poison or populate the cache.
: > "$FAIL_ONCE"
: > "$CALLS"
if "$exe" --test-threads=1 tests::bytes_stdlib:: >"$tmp/retry" 2>&1; then
    echo 'expected the injected runtime compile failure' >&2
    exit 1
fi
awk '/runtime-probe/ {diagnostic=1} /3 passed; 1 failed/ {retried=1}
     END {exit !(diagnostic && retried)}' "$tmp/retry" || { head -40 "$tmp/retry"; exit 1; }
awk '$1=="runtime" {r++} $1=="fixture" {f++} END {exit !(r==2 && f==3)}' "$CALLS"

# opal_fs.c is present in all three standalone harness profiles. Never share
# its object between those profiles or skip the sanitizer flags at link time.
: > "$CALLS"
"$exe" --test-threads=1 read_file_to_lines_lf read_file_to_lines_crlf \
    scope_leak_block_exit perceus_exported_function_preserves_host_observers \
    call_temp_owned_arg_freed_on_return call_temp_owned_arg_freed_on_propagate
for mode in filesystem counter sanitized; do
    awk -v mode="$mode" '$1==mode && $2=="c" {c++} $1==mode && $2=="o" {o++}
        END {print mode, c+0, "compiles,", o+0, "links"; exit !(c==1 && o==2)}' "$CALLS"
done

# Each command alone fits in ten seconds; together they must time out.
if SLOW_PROBE=yes "$exe" --test-threads=1 read_file_to_lines_lf >"$tmp/slow" 2>&1; then
    echo 'cold compile and link exceeded the shared 10s budget without failing' >&2
    exit 1
fi
awk '/timed_out: true/ {timeout=1} END {exit !timeout}' "$tmp/slow" || { head -40 "$tmp/slow"; exit 1; }

# The filesystem rerun needs a new libtest process and new fixture builds,
# not another Cargo graph resolution or a test executable from another build.
printf '#!/bin/sh\necho unexpected nested cargo >&2\nexit 17\n' > "$tmp/cargo"
chmod +x "$tmp/cargo"
"$exe" --test-threads=1 --exact tests::fs_rerunnability::fs_rerunnability
