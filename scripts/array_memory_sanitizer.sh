#!/usr/bin/env bash
# Build the test executables once, then run the actual generated applications
# under sanitizers. No retry-on-failure or leak suppression is permitted.
set -euo pipefail
root=$(cd "$(dirname "$0")/.." && pwd)
cd "$root"
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
unset LSAN_OPTIONS
export ASAN_OPTIONS=detect_leaks=1:halt_on_error=1:strict_string_checks=1
cargo build --features integration
cargo test --features integration --lib --test array_integration --test integration_e2e \
    --no-run --message-format=json >"$tmp/artifacts"
python3 - "$tmp" <<'PY'
import json, pathlib, sys
root = pathlib.Path(sys.argv[1])
for line in (root/'artifacts').read_text().splitlines():
    artifact = json.loads(line)
    if artifact.get('reason') != 'compiler-artifact' or not artifact['profile']['test']:
        continue
    if artifact.get('executable'):
        (root/artifact['target']['name']).symlink_to(artifact['executable'])
PY
opal=${CARGO_TARGET_DIR:-$root/target}/debug/opalescent
bash scripts/perceus_stack.sh "$(realpath "$opal")"
bash scripts/perceus_inventory.sh "$(realpath "$opal")"

run_tests() {
    local binary=$1
    shift
    "$tmp/$binary" "$@" --nocapture --test-threads=1 2>&1 | tee "$tmp/report"
    grep -Eq 'test result: ok\. [1-9][0-9]* passed' "$tmp/report"
    if grep -Eq 'ERROR: (AddressSanitizer|LeakSanitizer)|detected memory leaks' "$tmp/report"; then exit 1; fi
}

# The compiler links its embedded runtime using cc. Limit this wrapper to
# generated binaries and C harnesses. Match the inventory's non-PIE links:
# Linux clang 14 ASan can fault at startup with randomized PIE addresses.
if command -v clang >/dev/null; then
    printf '%s\n' '#!/usr/bin/env bash' 'exec clang -no-pie -fsanitize=address,leak -fno-omit-frame-pointer "$@"' >"$tmp/cc"
    chmod +x "$tmp/cc"
    export PATH="$tmp:$PATH"
    run_tests array_integration array_memory_churn_sanitizer_fixture \
        array_game_of_life_churn_sanitizer_fixture array_push_cow_alias \
        array_pop_rc_element_ownership_transfer array_clear array_reserve_noop_when_within_capacity \
        array_index_assignment_cow_alias array_index_assignment_rc_nested_row_rebind \
        array_nested_assignment_shared_inner_row_cow array_self_assignment_rc_safe \
        array_rebind_releases_old_preserves_alias
    grep -Fq '11 passed' "$tmp/report"
    run_tests opalescent string_builder_push_overflow_returns_allocation_failure_error
fi
for group in memory_model_counters rc_counter_negative_fixture rc_store_leak_regressions call_temp_leak_regressions scope_leak_counters; do
    run_tests integration_e2e "tests::$group::"
done
if [[ ${OPAL_RUN_STRESS:-0} == 1 ]]; then
    run_tests integration_e2e game_of_life_full_memory_stress:: --ignored
    grep -Fq '2 passed' "$tmp/report"
fi
