#!/usr/bin/env bash
# Exercise project resolution rather than a single-file `check`. An error
# from parsing, linking or codegen is not evidence of an effect diagnostic.
set -euo pipefail
root=$(cd "$(dirname "$0")/.." && pwd)
compiler=${OPAL_COMPILER:-$root/target/debug/opalescent}
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
reject() {
    local case=$1 mode=$2
    shift 2
    mkdir "$tmp/$case-$mode"
    cd "$tmp/$case-$mode"
    cp "$root/test-projects/async-$case/opal.toml" .
    mkdir src
    if [[ -d $root/test-projects/async-$case/src ]]; then cp -r "$root/test-projects/async-$case/src/." src; fi
    if [[ $mode == test ]]; then cp -r "$root/test-projects/async-$case/tests" .; fi
    local status=0
    timeout 20 "$compiler" "$mode" >actual 2>&1 || status=$?
    if ((status != 1 && status != 2)); then
        echo "async-$case unexpected exit $status" >&2; head -24 actual >&2; exit 1
    fi
    local output
    output=$(<actual)
    for expected in "$@"; do
        [[ $output == *"$expected"* ]] || { printf 'async-%s: missing %s\n%s\n' "$case" "$expected" "$output" >&2; exit 1; }
    done
    echo "async-$case: expected diagnostic"
}
reject using-nested build 'resource acquisition cannot move through a promise parameter' 'using source = propagate await'
reject using-generic build 'resource acquisition' 'using source = propagate await'
reject using-parameter build 'resource acquisition cannot move through a promise parameter' 'using source = propagate await'
reject using-unprotected build 'resource acquisition requires a scoped close' 'using source = propagate'
reject error-loop build 'cannot break with a tagged payload from an error identity'
reject error-argument build 'cannot pass a tagged payload from an error identity'
reject error-member build 'cannot read a payload field from an error identity'
reject error-payload build 'cannot extract a variant payload from an error identity'
reject using-helper build 'main -> acquire' 'using source = propagate'
# Require checker errors, not a later failure to lower a guard identity.
for name in membership payload; do
    project="$root/test-projects/async-task-group"
    mkdir -p "$tmp/group-$name/tests"
    cd "$tmp/group-$name"
    cp -r "$project/"{opal.toml,src} .
    cp "$project/negative/$name.test.op" tests/
    status=0
    timeout 20 "$compiler" test >actual 2>&1 || status=$?
    output=$(<actual)
    [[ $status == 2 ]] || { head -15 actual; exit 1; }
    if [[ $name == membership ]]; then
        [[ $output == *'TypeMismatch'*'GuardErrorContext<'*'::JobError>'*'::OtherError'* ]]
    else
        [[ $output == *'ConstraintSolvingFailed'*'cannot extract a variant payload from an error identity'* ]]
    fi
    echo "async-task-group: rejected $name during checking"
done
reject double-await build "'pending' already consumed at line 8; created at line 7"
reject missing-await build "'running' created at line 7, first moved at line 8" 'guard await running' 'propagate await running'
reject blocking-transitive build 'display -> print' 'print_async'
reject blocking-offset build 'render -> display -> print' 'print_async'
reject blocking-process build 'current_working_directory_sync' 'outside the scheduler'
reject blocking-system build 'observe -> block -> system_wait_set_wait_sync' 'outside the scheduler'
reject native-pty test 'finish -> close -> terminal_process_stop' 'outside the scheduler'
reject native-workspace test 'temporary_directory_create' 'finish -> cleanup -> temporary_directory_remove' 'synchronous World setup and cleanup'
reject native-poll-helper test 'poll -> expect eventually' 'make the polling helper async'
reject blocking-generic-assign build 'display -> print' 'print_async'
reject blocking-zip build 'display -> print' 'print_async'
reject blocking-weak build 'display -> print' 'print_async'
reject blocking-for build 'display -> print' 'print_async'
reject blocking-at build 'main -> display -> print' 'print_async'
reject blocking-grouped build 'main -> display -> print' 'print_async'
reject blocking-push build 'main -> display -> print' 'print_async'
reject blocking-borrow-keep build 'keep -> replace -> display -> print' 'print_async'
reject blocking-borrow-late build 'invoke -> replace -> display -> print' 'print_async'
reject blocking-later-argument build 'invoke -> replace -> display -> print' 'print_async'
reject blocking-push-reset build 'display -> print' 'print_async'
reject blocking-pop build 'main -> display -> print' 'print_async'
reject blocking-reduce build 'display -> print' 'print_async'
reject blocking-at-write build 'main -> display -> print' 'print_async'
reject blocking-ref build 'main -> invoke -> display -> print' 'print_async'
reject blocking-ref-write build 'main -> replace -> display -> print' 'print_async'
reject blocking-skipped-write build 'main -> display -> print' 'print_async'
reject blocking-ref-import build 'main -> update -> install -> display -> print' 'print_async'
reject blocking-handler build 'main -> display -> print' 'print_async'
reject label-handler build "expected label 'first'"
reject blocking-destructure-loop build 'main -> display -> print' 'print_async'
reject label-destructure-loop build 'ambiguous awaited result labels across a loop backedge'
reject label-iteration build 'ambiguous awaited result labels'
reject label-after-break build 'ambiguous awaited result labels'
reject label-continue build 'ambiguous awaited result labels'
reject poll-move test 'polling retry'
reject array-ref build 'array callbacks require owned parameters' 'by-value callback'
reject defer-unchecked build 'defer propagate' 'ParseError' 'cleanup helper'
reject defer-unchecked-await build 'defer propagate await' 'InvalidDurationError' 'cleanup helper'
reject defer-cold-result build 'defer cannot discard an operation' 'defer await'
reject defer-running build 'defer cannot cancel a started handle after join' 'await cancel_operation directly'
reject cancel-moved build 'must be directly awaited'
reject cancel-error build 'InvalidDurationError' 'guard' 'propagate'
reject discard-running build 'requires a cold promise' 'cancel_operation'
reject start-policy build 'requires a policy' 'start independent' 'start propagate'
reject start-uncovered build 'outside a function that declares errors'
reject start-twice build 'already started handle'
reject start-escape build 'cannot escape its lexical scope'
reject channel-tags build 'Duplicate variant ID 1' 'Data' 'Count'
reject channel-tags test 'Duplicate variant ID 1' 'Data' 'Count'
reject channel-unsafe build 'channel payload must be safe to drop'
reject channel-duplicate build "'sender' already consumed at line 6"
reject stream-array build 'for await requires an asynchronous stream'
reject start-expression build 'cannot escape its lexical scope'
reject start-nested build 'cannot leave its admitting scope'
reject start-capture build 'captured promise cannot escape'
reject start-branch build 'inconsistent obligation' 'created at line 4' 'first consumed at line 6' 'main.op:5:5'
reject unobserved-group build 'unobserved promise' 'created at line 8' 'first moved at line 9' 'main.op:17:'
for tail in exit propagate; do
    reject "unobserved-$tail" build 'unobserved promise' 'created at line 8' 'first moved at line 9' 'main.op:16:'
done
reject blocking-random build 'work -> choose -> random_int32' 'outside the scheduler'
reject blocking-projected build 'display -> print' 'print_async'
reject blocking-return-arg build 'display -> print' 'print_async'
reject blocking-destructure build 'pair -> display -> print' 'print_async'
reject blocking-generic build 'identity -> display -> print' 'print_async'
reject blocking-files build 'load -> read_text_sync' 'outside the scheduler'
reject label-guard build 'ambiguous awaited result labels'
reject blocking-output build 'main -> render -> display -> println' 'println_async'
reject blocking-import build 'main -> render -> display -> print' 'print_async'
reject blocking-callback build 'main -> forward -> display -> print' 'print_async'
reject blocking-callback-import build 'main -> forward -> call_render -> display -> print' 'print_async'
reject blocking-prelude build 'main -> forward -> print' 'print_async'
reject guarded-discard build 'unobserved promise'
reject generic-copy build 'single-use promise requires an explicit Promise parameter'
reject blocking-local build 'main -> render -> print' 'print_async'
reject nested-generic build 'single-use promise'
reject label-loop build 'ambiguous awaited result labels'
reject blocking-concrete build 'dispatch -> apply -> display -> print' 'print_async'
reject blocking-guard-expression build 'later -> display -> print' 'print_async'
reject blocking-transferred build 'later -> display -> print' 'print_async'
reject blocking-input build 'take_input' 'outside the scheduler'
reject generic-provider build 'aggregate cannot own a synchronous callback provider'
reject blocking-chain build 'make -> print' 'print_async'
reject blocking-guarded build 'later -> display -> print' 'print_async'
reject blocking-observed build 'later -> display -> print' 'print_async'
reject blocking-higher-import build 'dispatch -> apply -> display -> print' 'print_async'
reject nested-callback build 'aggregate cannot own a synchronous callback provider'
reject label-formal build 'ambiguous awaited result labels'
reject recover-void build "expected 'int64'"
reject blocking-nested-return build 'make -> later -> display -> print' 'print_async'
reject blocking-expression build 'identity -> display -> print' 'print_async'
reject factory-map build 'single-use promise'
reject discard-nested build 'cannot erase a nested promise' 'await' 'main.op:12:5'
reject discard-nested test 'initializer.test.op' 'cannot erase a nested promise'
reject blocking-predicate build 'noisy -> print' 'print_async'
reject blocking-returned-import build 'make -> later -> display -> print' 'print_async'
reject blocking-returned build 'later -> display -> print' 'print_async'
reject blocking-backedge build 'main -> forward -> display -> print' 'print_async'
reject blocking-map build 'display -> print' 'print_async'
reject blocking-unsigned build 'print_async(uint16_to_string(high))'
reject return-width build 'integer result' 'int64' 'convert it explicitly'
reject return-width test 'integer result' 'int64' 'convert it explicitly'
reject lifted-result test 'explicit `return`'
reject native-import-blocking test 'invoke -> render -> print' 'print_async'
reject label-reassign build "expected label 'left'"
reject blocking-size build 'print_int64' 'propagate await print_async(42)'
reject blocking-session build 'terminal_session_open_sync' 'outside the scheduler'
reject blocking-capture build 'main -> forward -> invoke -> display -> print' 'print_async'
reject blocking-reassign build 'main -> forward -> display -> print' 'print_async'
reject blocking-cold build 'main -> forward -> display -> print' 'print_async'
reject deadline-output build 'opalescent::type_system::unsupported_deadline' 'prepare -> invoke -> deliver -> print_text_async' 'main.op:8:17' 'move output outside the deadline'
reject deadline-import build 'opalescent::type_system::unsupported_deadline' 'prepare -> forward -> run -> display -> print' 'main.op:14:17' 'print_async'
reject blocking-cold-import build 'main -> forward -> call_render -> display -> print' 'print_async'
reject native-mapper-capture test 'aggregate cannot own a synchronous callback provider'
reject native-blocking test 'identity -> render -> print' 'print_async'
reject compare-operation build 'unobserved promise'
reject world-borrow test 'async parameters must be owned'
reject native-abort test 'assertion_failed:' "actual='saved 42', expected string='deliberately wrong'" '1 failed'
