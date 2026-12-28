#!/usr/bin/env bash
# Native tests run in a child process. An expected assertion must not mask
# a leaked owner, sanitizer exit, or a teardown callback that never ran.
set -euo pipefail
ulimit -c 0
root=$(cd "$(dirname "$0")/.." && pwd)
compiler=${OPAL_COMPILER:-$root/target/debug/opalescent}
. "$root/scripts/async_native_fixture.sh"
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
# The aggregate gate already installs its private compiler driver. When
# invoked directly use the same object reuse below (not instead of) the
# instrumentation wrapper. Keep its cc separate from the audit cc below.
if [[ $(uname -s) == Linux && -z ${OPAL_FIXTURE_CC:-} ]]; then
    use_fixture_objects "$root" "$tmp"
fi
export OPAL_REAL_CC=$(command -v cc) OPAL_AUDIT_TMP=$tmp
export OPAL_RC_AUDIT="$root/tests/async_rc_audit.c"
export ASAN_OPTIONS=detect_leaks=1:halt_on_error=1:log_path=$tmp/asan
export UBSAN_OPTIONS=halt_on_error=1:log_path=$tmp/ubsan
printf '%s\n' '#!/usr/bin/env bash' 'set -eu' 'args=()' \
    'for arg in "$@"; do' \
    '  if [[ $arg == */opal_runtime.c ]]; then' \
    '    printf "#include \"%s\"\n#include \"%s\"\n" "$arg" "$OPAL_RC_AUDIT" > "$OPAL_AUDIT_TMP/runtime.c"' \
    '    arg="$OPAL_AUDIT_TMP/runtime.c"' \
    '    if [[ -n ${OPAL_LOCALITY_FIXTURE:-} ]]; then printf "#include \"%s\"\n" "$OPAL_LOCALITY_FIXTURE" >> "$arg"; fi' \
    '    if [[ -n ${OPAL_HELPER_STOP:-} ]]; then' \
    '      printf "#include \"%s\"\n" "$OPAL_HELPER_STOP" >> "$arg"' \
    '      args+=(-Wl,--wrap=opal_async_helper_poll -Wl,--wrap=opal_async_take_helper_stop)' \
    '    fi' \
    '  fi' \
    '  args+=("$arg")' \
    'done' \
    'exec "$OPAL_REAL_CC" -no-pie -fsanitize=address,undefined -fno-omit-frame-pointer "${args[@]}"' >"$tmp/cc"
chmod +x "$tmp/cc"
export PATH="$tmp:$PATH"
run() {
    local case=$1 expected=$2 message=$3 status=0 output
    local project=${4:-$root/test-projects/async-$case}
    export OPAL_NATIVE_BALANCE="$tmp/$case.checked"
    run_native_fixture "$tmp" 30 "$compiler" "$project" >"$tmp/log" 2>&1 || status=$?
    output=$(<"$tmp/log")
    if [[ $status != "$expected" || $output != *"$message"* || $output == *worker_crashed* || ! -s $OPAL_NATIVE_BALANCE ]] || compgen -G "$tmp/*san.*" >/dev/null; then
        printf '%s\n' "$output" >&2
        for log in "$tmp/"*san.*; do if [[ -e $log ]]; then head -60 "$log" >&2; fi; done
        echo "$case: expected status $expected and a balanced worker" >&2; exit 1
    fi
    echo "async-$case: native worker balanced"
}
# Only the Linux/glibc process backend can execute the positive launch cases.
if [[ $(uname -s) == Linux ]] && printf '%s\n' '#include <features.h>' \
    '#if !__GLIBC_PREREQ(2, 34)' '#error unsupported' '#endif' | cc -E -x c - >/dev/null 2>&1; then
    run isolated 0 '8 passed'
fi
run threaded 0 '9 passed'
run map-threaded 0 '5 passed'
run run-blocking 0 '6 passed'
run worker-bytes 0 '2 passed'
run download 0 '1 passed'
run http 0 '17 passed'
run http-server 0 '11 passed'
run tcp 0 '10 passed'
run tcp-each 0 '2 passed'
run input 0 '2 passed'
run storage 0 '17 passed'
run frame-lexeme 0 '7 passed'
run mutations 0 '28 passed' "$root/test-projects/small-database-mutations"
run database 0 '82 passed' "$root/test-projects/small-database-extended"
weather="$root/test-projects/weather-greeting"
run weather-greeting 0 '74 passed' "$weather"
host="$tmp/weather-host"
mkdir "$host"
cp -r "$weather/src" "$weather/opal.toml" "$host/"
cp -r "$weather/host" "$host/tests"
OPAL_LOCALITY_FIXTURE="$root/tests/async_locality_host.c" run weather-host 0 '1 passed' "$host"
# Keep intentional failures outside discovery. Exercise precisely the same
# transport and application sources as the passing cases, under the RC audit.
negative="$tmp/weather-negative"
mkdir -p "$negative/tests"
cp -R "$weather/src" "$weather/opal.toml" "$negative/"
cp "$weather"/{negative/requests.test.op,tests/routes.op,tests/transport.op,tests/transport.types.op} "$negative/tests/"
run weather-contracts 1 '0 passed, 0 flaky, 5 failed' "$negative"
awk '
    /^assertion_failed:/ { ++cases; name=$0 }
    /unexpected weather request step 0[^0-9]/ && name ~ /missing script$/ { ++missing }
    /unexpected weather request step 999[^0-9]/ && name ~ /unknown script step$/ { ++unknown }
    /unexpected invocation of active double/ && name ~ /wrong URI$/ { ++uri }
    /call count failed: actual \(uint64\) 2; expected \(uint64\) 1/ && name ~ /extra call$/ { ++extra }
    /configured exact double rule was never exercised/ && name ~ /unmet expectation$/ { ++unmet }
    END { exit !(cases == 5 && missing == 1 && unknown == 1 && uri == 1 && extra == 1 && unmet == 1) }
' "$tmp/log" || { echo 'weather mock failed for an unexpected reason' >&2; exit 1; }
OPAL_HELPER_STOP="$root/tests/async_native_helper_stop.c" run native-helper-stop 0 '5 passed'
for fixture in native-cold-stop inline-deadline; do
    OPAL_HELPER_STOP="$root/tests/async_native_helper_stop.c" run "$fixture" 0 '1 passed'
done
# Select the expected primary independently of the observed runtime outcome.
for fixture in index-deadline scan-deadline range-deadline uri-deadline decode-deadline byte-scans path-deadline repeat-deadline replace-deadline strip-deadline take-deadline integer-deadline float-deadline trim-deadline split-deadline search-deadline lazy-deadline array-prefix array-copy array-edit scan-callback scan-fallible helper-cleanup; do
    run "$fixture" 0 '1 passed'
    project="$root/test-projects/async-$fixture"
    injected="$tmp/$fixture-injected"
    mkdir -p "$injected/tests"
    cp "$project/opal.toml" "$injected/"
    awk '{n+=sub(/let injected = false/, "let injected = true"); print} END{exit n != 1}' \
        "$project"/tests/*.test.op >"$injected/tests/stop.test.op"
    if [[ $fixture == lazy-deadline ]]; then
        cp -r "$project/src" "$injected/"
        export OPAL_EXPECT_LAZY_RETRY=1
    fi
    if [[ $fixture == helper-cleanup ]]; then export OPAL_EXPECT_NESTED_CLEANUP=1; fi
    if [[ $fixture == index-deadline ]]; then export OPAL_EXPECT_INDEX_STOP=1; fi
    if [[ $fixture == replace-deadline ]]; then export OPAL_EXPECT_REPLACE_STOP=1; fi
    if [[ $fixture == path-deadline ]]; then
        # Size, private fill and in-place compaction for each operation.
        for checkpoint in 3 5 8 13 15 18; do
            OPAL_EXPECT_PATH_STOP=$checkpoint OPAL_HELPER_STOP="$root/tests/async_native_helper_stop.c" run "$fixture-$checkpoint" 0 '1 passed' "$injected"
        done
        continue
    fi
    if [[ $fixture == byte-scans ]]; then
        for checkpoint in 8 12 16; do
            OPAL_EXPECT_BYTE_STOP=$checkpoint OPAL_HELPER_STOP="$root/tests/async_native_helper_stop.c" run "$fixture-$checkpoint" 0 '1 passed' "$injected"
        done
        continue
    fi
    if [[ $fixture == split-deadline ]]; then
        OPAL_EXPECT_SPLIT_STOP=1 OPAL_HELPER_STOP="$root/tests/async_native_helper_stop.c" run "$fixture-copy" 0 '1 passed' "$injected"
    fi
    if [[ $fixture == take-deadline ]]; then
        OPAL_EXPECT_TAKE_STOP=1 OPAL_HELPER_STOP="$root/tests/async_native_helper_stop.c" run "$fixture-copy" 0 '1 passed' "$injected"
    fi
    if [[ $fixture == strip-deadline ]]; then
        OPAL_EXPECT_SUFFIX_STOP=1 OPAL_HELPER_STOP="$root/tests/async_native_helper_stop.c" run "$fixture-suffix" 0 '1 passed' "$injected"
    fi
    if [[ $fixture == trim-deadline ]]; then
        OPAL_EXPECT_TRIM_STOP=1 OPAL_HELPER_STOP="$root/tests/async_native_helper_stop.c" run "$fixture-both" 0 '1 passed' "$injected"
    fi
    if [[ $fixture == decode-deadline ]]; then
        OPAL_EXPECT_HEX_STOP=1 OPAL_HELPER_STOP="$root/tests/async_native_helper_stop.c" run "$fixture-hex" 0 '1 passed' "$injected"
        OPAL_EXPECT_ENCODE_STOP=1 OPAL_HELPER_STOP="$root/tests/async_native_helper_stop.c" run "$fixture-encode" 0 '1 passed' "$injected"
        export OPAL_EXPECT_DECODE_STOP=1
    fi
    OPAL_HELPER_STOP="$root/tests/async_native_helper_stop.c" run "$fixture-injected" 0 '1 passed' "$injected"
    unset OPAL_EXPECT_REPLACE_STOP OPAL_EXPECT_NESTED_CLEANUP OPAL_EXPECT_INDEX_STOP OPAL_EXPECT_LAZY_RETRY OPAL_EXPECT_DECODE_STOP
done
OPAL_ASYNC_LONG_TURN_MS=1 run long-turn 0 'without suspension; split work and await yield_now()'
run immediate-ref 0 '3 passed'
run timeout 0 '4 passed'
run settled 0 '15 passed'
run choice 0 '10 passed'
run dynamic-choice 0 '8 passed'
run conditional-owner 0 '7 passed'
run channel-owner 0 '3 passed'
run channel-send 0 '2 passed'
run channel 0 '58 passed'
run reply 0 '19 passed'
run all 0 '7 passed'
run map-concurrent 0 '9 passed'
run each 0 '8 passed'
run shutdown 0 '2 passed'
run task-group 0 '26 passed'
run snapshot 0 '11 passed'
run entry-fallible-pair 0 '2 passed'
(
    unset OPAL_NATIVE_BALANCE
    mkdir "$tmp/snapshot-program"
    cd "$tmp/snapshot-program"
    cp -r "$root/test-projects/async-snapshot/"{src,opal.toml} .
    "$compiler" build >/dev/null
    timeout 10 target/program >out 2>err
    start_line=$(awk '/let pending = start propagate sleep_ms/ {print NR}' src/main.op)
    [[ $(<out) == *'await inspect_archive'*"created=main.op:$start_line — construct sleep_ms admitted=main.op:$start_line — start sleep_ms"* ]]
    [[ $(<err) == 'async RC audit passed' ]]
)
run wrapper-family 0 '1 passed'
# Ordinary import aliases use a different type map from native callbacks.
(
    unset OPAL_NATIVE_BALANCE
    mkdir "$tmp/wrapper-program"
    cd "$tmp/wrapper-program"
    cp -r "$root/test-projects/async-wrapper-family/"{src,opal.toml} .
    "$compiler" build >/dev/null
    timeout 10 target/program >out 2>err
    [[ $(<out) == matched && $(<err) == 'async RC audit passed' ]]
)
run defer-await 0 '4 passed'
run defer-failure 0 '19 passed'
run propagate-suppression 0 '2 passed'
run poll-retry 1 'equality failed: actual (int64) 7; expected (int64) 8'
run start 0 '9 passed'
run native-import-alias 0 '1 passed'
run expression-result 0 '2 passed'
run cancel 0 '3 passed'
run world 0 '2 passed'
run native-abort 1 "actual='saved 42', expected string='deliberately wrong'"
check_cleanup_order() {
    awk -v channel="$1" '/invalid digit .c. in input/{order=order "c"}
        /invalid digit .l. in input/{order=order "l"}
        index($0, "phase 4 " channel " duration_ms="){n++}
        END{exit order != "cl" || n != 1}' "$tmp/log"
}
run unhandled-cleanup 1 "invalid digit 'c' in input"
check_cleanup_order application_error
run abort-cleanup 1 "actual='original', expected string='deliberate failure'"
check_cleanup_order aborted
awk '/actual=.original./{order=order "a"} /actual=.secondary 42./{order=order "b"}
    /invalid digit .c. in input/{order=order "c"} /invalid digit .l. in input/{order=order "l"}
    END{exit order != "abcl"}' "$tmp/log"
run joined-abort 1 "actual='joined cleanup', expected string='deliberate failure'"
awk '/actual=.joined cleanup., expected string=.deliberate failure./{n++} END{exit n != 11}' "$tmp/log"
awk '/actual=.joined 2., expected string=.deliberate failure./{n++} END{exit n != 1}' "$tmp/log"
awk '/actual=.group member., expected string=.deliberate failure./{member++}
     /actual=.group owner., expected string=.deliberate failure./{owner++}
     /uninterrupted member|worker_crashed|unreachable/{late++}
     /4 passed, 0 flaky, 17 failed/{ok=1}
     END{exit !ok || member != 3 || owner != 1 || late}' "$tmp/log"
awk '/nominal variant failed: actual \(string\) "Failed"; expected \(string\) CleanupError.Reading/{n++} END{exit n != 1}' "$tmp/log"
run closure 0 '3 passed'
run generic-result 0 '4 passed'
run callback 0 '2 passed'
run builtin-values 0 '1 passed'
run diagnostic-values 0 '1 passed'
