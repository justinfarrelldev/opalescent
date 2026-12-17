//! A registered resource needs a lexical close owner, not a transferable job.
use super::{accepted, check};

#[test]
fn synchronous_system_resources_cannot_cross_a_stop_unprotected() {
    let source = include_str!("../../../../test-projects/async-using-unprotected/src/main.op");
    let error = check(source).expect_err("unprotected source");
    assert!(error.contains("using source = propagate"), "{error}");
    accepted(&source.replace("let source", "using source"));
}

#[test]
fn helper_acquisition_is_checked_only_when_scheduled() {
    let source = include_str!("../../../../test-projects/async-using-helper/src/main.op");
    for call in [
        "propagate acquire()",
        "let run = acquire\n    propagate run()",
    ] {
        let scheduled = source.replace("propagate acquire()", call);
        let error = check(&scheduled).expect_err("scheduler-reachable resource without close");
        assert!(
            error.contains("main -> acquire") && error.contains("using source = propagate"),
            "{error}"
        );
        accepted(&scheduled.replace("let source", "using source"));
        accepted(&scheduled.replace("async f()", "f()"));
    }
}

#[test]
fn resource_producing_operations_belong_only_to_direct_using() {
    for expression in [
        "discard_promise(open())",
        "let source = propagate await open()",
        "let pending = open()\n    using source = propagate await pending",
        "using source = propagate await timeout(open(), 1)",
        "let running = start independent open()\n    using source = propagate await running",
        "let running = start propagate open()\n    using source = await running",
        "using source = propagate await open()",
    ] {
        let source = format!("import discard_promise, timeout from standard.async
import cancellation_source_new from standard.system

let run = async f(open: f(): Promise<CancellationSource errors AllocationFailureError>): void errors AllocationFailureError, TimeoutError, InvalidDurationError =>
    {expression}
    return void

entry main = f(): void =>
    return void
");
        if expression == "using source = propagate await open()" {
            accepted(&source);
        } else {
            let error = check(&source).expect_err("must not detach close authority");
            assert!(
                error.contains("using source = propagate await"),
                "{expression}: {error}"
            );
        }
    }
}
