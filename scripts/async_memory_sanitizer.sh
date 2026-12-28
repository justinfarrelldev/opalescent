#!/usr/bin/env bash
# Compile fixtures serially. Instrument the runtime and check its per-kind
# counters at process teardown, even when a registry keeps a leak reachable.
set -euo pipefail
ulimit -c 0
root=$(cd "$(dirname "$0")/.." && pwd)
compiler=${OPAL_COMPILER:-$root/target/debug/opalescent}
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
export OPAL_REAL_CC=$(command -v cc)
export OPAL_RC_AUDIT="$root/tests/async_rc_audit.c"
# Status 1 belongs to ordinary cancellation, never to a sanitizer failure.
export ASAN_OPTIONS=detect_leaks=1:halt_on_error=1:exitcode=86
export LSAN_OPTIONS=exitcode=86
export UBSAN_OPTIONS=halt_on_error=1:exitcode=86
"$root/scripts/async_scheduler_test.sh"
if [[ $# == 0 ]]; then
    OPAL_COMPILER="$compiler" "$root/scripts/async_worker_text_test.sh"
fi
printf '%s\n' '#!/usr/bin/env bash' \
    'args=()' \
    'for arg in "$@"; do' \
    '  if [[ $arg == */opal_runtime.c ]]; then' \
    '    printf "#include \"%s\"\n#include \"%s\"\n" "$arg" "$OPAL_RC_AUDIT" > audit.c' \
    '    if [[ -n ${WORKER_AUDIT:-} ]]; then' \
    '      if [[ -n ${HOLD_PARSER:-} ]]; then args+=(-DOPAL_HOLD_PARSER); fi' \
    '      printf "#include \"%s\"\n" "$WORKER_AUDIT" >>audit.c' \
    '      args+=(-Wl,--wrap=opal_async_helper_poll -Wl,--wrap=opal_async_take_helper_stop)' \
    '    fi' \
    '    if [[ -n ${STREAM_AUDIT:-} ]]; then' \
    '      printf "#include \"%s\"\n" "$STREAM_AUDIT" >>audit.c' \
    '      args+=(-Wl,--wrap=main)' \
    '    fi' \
    '    if [[ -n ${ACQUISITION_AUDIT:-} ]]; then' \
    '      printf "#include \"%s\"\n" "$ACQUISITION_AUDIT" >>audit.c' \
    '      args+=(-Wl,--wrap=main -Wl,--wrap=opal_async_child_cancelled -Wl,--wrap=__opal_using_cleanup_cancellation_source_drop -Wl,--wrap=__opal_using_cleanup_terminal_session_close_sync -Wl,--wrap=terminal_session_close_sync)' \
    '    fi' \
    '    if [[ -n ${CANCEL_AUDIT:-} ]]; then' \
    '      printf "#include \"%s\"\n" "$CANCEL_AUDIT" >>audit.c' \
    '      if [[ ${CHECK_TCP_ACQUISITION:-} == 1 ]]; then args+=(-DCHECK_TCP_ACQUISITION); fi' \
    '      if [[ ${CHECK_TEXT_CHARGE:-} == 1 ]]; then args+=(-DCHECK_TEXT_CHARGE -Wl,--wrap=opal_std_channel_product); fi' \
    '      if [[ ${CHECK_REGISTRATION:-} == 1 ]]; then args+=(-DCHECK_REGISTRATION -Wl,--wrap=__opal_using_cleanup_system_wait_set_drop); fi' \
    '      if [[ ${CHECK_CAPTURE_TRANSFER:-} == 1 ]]; then args+=(-DCHECK_CAPTURE_TRANSFER); fi' \
    '      args+=(-Wl,--wrap=opal_async_loop_stop -Wl,--wrap=opal_async_helper_poll -Wl,--wrap=opal_async_cancel_requested -Wl,--wrap=opal_async_child_cancelled -Wl,--wrap=opal_async_run -Wl,--wrap=opal_rc_release_module_roots)' \
    '    fi' \
    '    arg=audit.c' \
    '  fi' \
    '  args+=("$arg")' \
    'done' \
    'exec "$OPAL_REAL_CC" -no-pie -fsanitize=address,undefined -fno-omit-frame-pointer "${args[@]}"' >"$tmp/cc"
chmod +x "$tmp/cc"
export PATH="$tmp:$PATH"
if [[ $# == 0 ]]; then
    set -- threaded-parser threaded-deadline channel-text-stop entry-fallible-pair entry-product expression-result array-edit array-copy array-prefix lazy-deadline uri-deadline range-deadline decode-deadline byte-scans share-bytes-callback path-deadline repeat-deadline replace-deadline strip-deadline take-deadline integer-deadline float-deadline trim-deadline split-deadline search-deadline scan-callback scan-fallible map-concurrent error-inspect settled choice dynamic-choice conditional-owner channel-owner channel-send channel reply stream each task-group all batch-cold using manual-close using-late using-registration import-bounds defer defer-stop defer-await defer-generic defer-callee defer-cold defer-results defer-failure label-export branch-labels start start-drain propagate-suppression cancel cancel-report timeout loop-deadline helper-deadline recursive-deadline map-deadline inline-deadline immediate-deadline immediate-ref sync-immediate-ref array-checkpoints generic-continuation unsigned-await yield timer child pair fallible frame-owners frame-lexeme partial cold-unwind factory argument-unwind console cold-argument diagnostic cancel-prefix break-once break-owners import callback callback-errors wait-owners guard-array guard-pair return-prefix variant forward-void late-stop closure sync-callback guarded-factory forward-fallible annotated-output recover shadow-yield builtin-values short-circuit await-receiver diagnostic-values short-guard weak-result repeat-guard closure-abi generic-result generic-import
fi
for project in "$@"; do
    echo "async-$project"
    mkdir -p "$tmp/$project"
    cd "$tmp/$project"
    cp -r "$root/test-projects/async-$project/"{opal.toml,src} .
    unset HOLD_PARSER WORKER_AUDIT STREAM_AUDIT CHECK_TEXT_CHARGE CHECK_TCP_ACQUISITION OPAL_TEST_PULL ACQUISITION_AUDIT CHECK_REGISTRATION CANCEL_AUDIT OPAL_TEST_MAPPER CHECK_CAPTURE_TRANSFER OPAL_TEST_PARKED OPAL_TEST_AFTER_WAIT OPAL_TEST_ENTRY OPAL_TEST_CHECKPOINT
    if [[ $project == late-stop || $project == start-drain || $project == label-export ]]; then export OPAL_TEST_AFTER_WAIT=1; fi
    if [[ $project == wait-owners ]]; then export OPAL_TEST_PARKED=1; fi
    if [[ $project == cancel-prefix ]]; then export CHECK_CAPTURE_TRANSFER=1; fi
    case "$project" in
        # Existing 16 loop/callback checks, plus three render interpolations
        # (4 checks each), three comparisons, and two joins (10 checks each).
        array-checkpoints) export OPAL_TEST_CHECKPOINT=1; edges=51 ;;
        # Existing 11 entry/callback checks and count scans. The helper's
        # interpolation adds 7 checks per pass: three %s pairs and one literal.
        scan-callback) export OPAL_TEST_CHECKPOINT=1; edges=25 ;;
        # URI: 74 bytes twice; extract seeks byte 66 and copies 65.
        scan-fallible) export OPAL_TEST_CHECKPOINT=1; edges=12 ;;
        # Scan and copy chunks: extract 5, insert 7, delete 4, replace 7.
        array-edit) export OPAL_TEST_CHECKPOINT=1; edges=8 ;;
        array-copy) export OPAL_TEST_CHECKPOINT=1; edges=14 ;;
        array-prefix) export OPAL_TEST_CHECKPOINT=1; edges=10 ;;
        # Existing 10 lazy-cache checks plus three interpolations: URI input
        # (4 checks), provider's make result (8), and the local cache value (6).
        lazy-deadline) export OPAL_TEST_CHECKPOINT=1; edges=28 ;;
        decode-deadline) export OPAL_TEST_CHECKPOINT=1; edges=26 ;;
        byte-scans) export OPAL_TEST_CHECKPOINT=1; edges=34 ;;
        # Two hex-decoder checkpoints, then one inside the stored callback.
        share-bytes-callback) export OPAL_TEST_CHECKPOINT=1; edges=3 ;;
        path-deadline) export OPAL_TEST_CHECKPOINT=1; edges=40 ;;
        repeat-deadline) export OPAL_TEST_CHECKPOINT=1; edges=12 ;;
        strip-deadline) export OPAL_TEST_CHECKPOINT=1; edges=8 ;;
        take-deadline) export OPAL_TEST_CHECKPOINT=1; edges=9 ;;
        integer-deadline) export OPAL_TEST_CHECKPOINT=1; edges=16 ;;
        float-deadline) export OPAL_TEST_CHECKPOINT=1; edges=4 ;;
        trim-deadline) export OPAL_TEST_CHECKPOINT=1; edges=20 ;;
        split-deadline) export OPAL_TEST_CHECKPOINT=1; edges=23 ;;
        replace-deadline) export OPAL_TEST_CHECKPOINT=1; edges=48 ;;
        search-deadline) export OPAL_TEST_CHECKPOINT=1; edges=56 ;;
        uri-deadline) export OPAL_TEST_CHECKPOINT=1; edges=6 ;;
        range-deadline) export OPAL_TEST_CHECKPOINT=1; edges=23 ;;
        cold-argument) export OPAL_TEST_ENTRY=1; edges=2 ;;
        closure-abi|argument-unwind|forward-void|guarded-factory|sync-callback) edges=1 ;;
        break-once) export OPAL_TEST_AFTER_WAIT=1; edges=1 ;;
        break-owners|wait-owners|guard-pair|return-prefix|recover|short-circuit) edges=2 ;;
        guard-array|short-guard|variant) edges=3 ;;
        label-export|weak-result|start-drain|forward-fallible|await-receiver) edges=4 ;;
        closure) edges=7 ;;
        repeat-guard|generic-continuation) edges=2 ;;
        expression-result|generic-import) edges=3 ;;
        map-concurrent) export OPAL_TEST_MAPPER=1; edges=6 ;;
        settled) edges=4 ;;
        choice) export OPAL_TEST_AFTER_WAIT=1; edges=4 ;;
        dynamic-choice) edges=3 ;;
        conditional-owner) edges=5 ;;
        channel-owner) edges=2 ;;
        channel-text-stop) export CHECK_TEXT_CHARGE=1; edges=5 ;;
        channel-send) edges=3 ;;
        reply) edges=1 ;;
        each) edges=2 ;;
        task-group) export OPAL_TEST_CHECKPOINT=1; edges=5 ;;
        # Explicit loopback selection: bind, yield, return address, print.
        tcp) export CHECK_TCP_ACQUISITION=1; edges=4 ;;
        threaded-parser) export HOLD_PARSER=1 WORKER_AUDIT="$root/tests/async_worker_deadline.c"; edges=0 ;;
        threaded-deadline) export WORKER_AUDIT="$root/tests/async_worker_deadline.c"; edges=0 ;;
        stream) export STREAM_AUDIT="$root/tests/async_stream.c"; edges=0 ;;
        channel) export OPAL_TEST_PULL=1; edges=3 ;;
        all) export OPAL_TEST_AFTER_WAIT=1; edges=3 ;;
        batch-cold|using) edges=2 ;;
        manual-close) edges=4 ;;
        using-registration) export CHECK_REGISTRATION=1; edges=4 ;;
        using-late) export ACQUISITION_AUDIT="$root/tests/async_acquisition.c"; edges=0 ;;
        timeout) edges=1 ;;
        generic-result) edges=3 ;;
        cancel-prefix|late-stop) edges=5 ;;
        cold-unwind) edges=20 ;;
        frame-owners) edges=150 ;;
        frame-lexeme|entry-product) edges=1 ;;
        partial) edges=200 ;;
        *) edges=0 ;;
    esac
    if ((edges)); then export CANCEL_AUDIT="$root/tests/async_cancel_audit.c"; fi
    export OPAL_TEST_EXPECT_EDGES=$edges
    # Diagnostics only target nonblocking-capable sinks. Capture through a
    # pipe, not a regular file whose write can stall indefinitely.
    timeout 30 "$compiler" run 2>audit.log | tee output.log >/dev/null || { head -50 audit.log; exit 1; }
    if ((edges)); then
        echo "auditing all $edges cancellation edges"
        for ((edge=1; edge<=edges; edge++)); do
            status=0
            OPAL_TEST_CANCEL_EDGE=$edge timeout 5 target/program >cancel.out 2>cancel.log || status=$?
            if [[ $status != 1 ]]; then echo "unexpected exit $status at edge $edge"; head -35 cancel.log; exit 1; fi
            if [[ $project == late-stop && $edge == 5 || $project == start-drain && $edge -le 3 ]]; then
                [[ $(<cancel.log) == *"Suppressed: invalid digit 'i' in input"* ]] || { head -15 cancel.log; exit 1; }
            fi
            awk '/Sanitizer|runtime error:/{bad=1} /^async RC audit passed$/{ok=1} /^cancel drained$/{drained=1} /^Opalescent: async entry cancelled$/{reported=1} END{exit !(!bad && ok && drained && reported)}' cancel.log || { head -35 cancel.log; exit 1; }
        done
    fi
    case "$project" in
        tcp) awk 'NR==1 && $0=="target/program" {built=1} NR==2 && /^127\.0\.0\.1:[1-9][0-9]*$/ {bound=1} END{exit !(built && bound && NR==2)}' output.log ;;
        threaded-parser|threaded-deadline) printf 'target/program\nTimeoutError\n' | cmp - output.log ;;
        entry-product) printf 'target/program\n' | cmp - output.log ;;
        entry-fallible-pair)
            printf 'target/program\n' | cmp - output.log
            status=0
            timeout 5 target/program fail >failure.out 2>failure.log || status=$?
            [[ $status == 1 && ! -s failure.out ]] || { head -35 failure.log; exit 1; }
            printf "invalid digit 'b' in input\nasync RC audit passed\n" | cmp - failure.log ;;
        frame-lexeme) printf 'target/program\noriginal7 -> name42: 0 at 7\n' | cmp - output.log ;;
        channel) printf 'target/program\nAda\nGrace\n' | cmp - output.log ;;
        dynamic-choice) printf 'target/program\nitem 3: EmptyBatchError\n' | cmp - output.log ;;
        each) printf 'target/program\nfirst 1\nsecond 2\n' | cmp - output.log ;;
        map-concurrent) printf 'target/program\nvalue 1\nvalue 3\nvalue 1\nfailed\nvalue 3\nInvalidConcurrencyLimitError\n' | cmp - output.log ;;
        settled) printf 'target/program\nresult 1\nfallback 4\nresult 10\nfailed: InvalidDurationError\nready 3\n' | cmp - output.log ;;
        defer) printf 'target/program\nbody\nsecond 2\nfirst 1\n' | cmp - output.log ;;
        sync-immediate-ref) printf 'target/program\nnumber 7\n' | cmp - output.log ;;
        defer-failure) printf "target/program\ninvalid digit 'b' in input: 1\ninvalid digit 'a' in input\ninvalid digit 'z' in input: 2\ninvalid digit 'b' in input\n" | cmp - output.log ;;
        defer-results) printf 'target/program\nbody\nasync\nsync\n' | cmp - output.log ;;
        defer-cold) printf 'target/program\nexpired\nexpired\nregistered 7\ncaught\n' | cmp - output.log ;;
        defer-callee) printf 'target/program\nactual\nfactory\nbody\nsaved 1: message 2\n' | cmp - output.log ;;
        defer-generic) printf 'target/program\nbody\nreceive\nreceive\n' | cmp - output.log ;;
        defer-await) printf 'target/program\nnew 7\nbatch old 42\nold 42\njoined\nroot\n' | cmp - output.log ;;
        defer-stop) printf 'target/program\nnext 2\nsaved 1\njoined\n' | cmp - output.log ;;
        propagate-suppression)
            printf "target/program\ninvalid digit 'z' in input: 2\ninvalid digit 'a' in input; invalid digit 'b' in input\n" | cmp - output.log
            [[ $(<audit.log) != *'async cancellation report'* ]] ;;
        cancel) printf "target/program\nargument\nobserved invalid digit 'i' in input\n" | cmp - output.log ;;
        console) printf 'target/program\nanswer: 42\nhello\ntrue\n0.500000\nwriter 42' | cmp - output.log ;;
        shadow-yield) printf 'target/program\ncalled generic\ncalled generic\ncalled actual\n' | cmp - output.log ;;
        builtin-values) printf 'target/program\nhello\n42\ntrue\n24\n12\n6\ndone\n' | cmp - output.log ;;
        annotated-output) printf 'target/program\nhello\nagain\n' | cmp - output.log ;;
        diagnostic-values) printf 'target/program\nhello\n42\ntrue\n24\n12\n' | cmp - output.log ;;
        diagnostic) printf 'target/program\nhello\n42\ntrue\n' | cmp - output.log ;;
        using-late) printf 'target/program\n34 acquisition decisions\n' | cmp - output.log ;;
        stream) printf 'target/program\nbefore\nAda\nGrace\n' | cmp - output.log ;;
        cold-argument) printf 'target/program\nsecond\nfirst 1\n' | cmp - output.log ;;
    esac
    awk '/^async RC audit passed$/{ok=1} END{exit !ok}' audit.log || { head -50 audit.log; exit 1; }
done
