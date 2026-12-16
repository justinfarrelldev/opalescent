//! Backedge provenance follows reaching definitions, not all earlier stores.
use super::{accepted, check};

const SOURCE: &str = include_str!("../../../../test-projects/async-label-after-break/src/main.op");

fn ambiguous(source: &str) {
    let error = check(source).expect_err("a reaching copy can change labels on later iterations");
    assert!(error.contains("ambiguous awaited result labels"), "{error}");
}

#[test]
fn later_writes_do_not_retroactively_change_await_sources() {
    let source = include_str!("../../../../test-projects/async-label-loop/src/main.op");
    let read = source
        .replace("        selected = other", "        selected = original")
        .replace(
            "        let first:",
            "        selected = other\n        let first:",
        );
    ambiguous(&read);
    let definite = source.replace(
        "        let first:",
        "        selected = original\n        let first:",
    );
    accepted(&definite);
}

#[test]
fn timeout_preserves_the_wrapped_producer_before_duration_writebacks() {
    let body = SOURCE
        .split("    let mutable turn")
        .next()
        .expect("producer declarations");
    let source = format!("import timeout as deadline from standard.async
let install = f<T>(mutable ref dst: T, src: T): int32 =>
    dst = src
    return 5000 as int32

{body}    let first: a, second: b = propagate await ((deadline))(selected(), install(mutable ref selected, replacement))
    let left: x, right: y = await selected()
    return void
").replace("entry main = async f(): void =>", "entry main = async f(): void errors TimeoutError, InvalidDurationError =>");
    accepted(&source);
    assert!(check(&source.replace("first: a, second: b", "left: a, right: b")).is_err());
    accepted(
        &source
            .replace(
                "propagate await ((deadline))(",
                "propagate await deadline((deadline)(",
            )
            .replace("replacement))", "replacement)), 12)"),
    );
}

#[test]
fn grouped_timeout_observes_wrapped_loop_reads() {
    let source = include_str!("../../../../test-projects/async-label-loop/src/main.op");
    let source = format!("import timeout as deadline from standard.async\n{source}")
        .replace(
            "entry main = async f(): void =>",
            "entry main = async f(): void errors TimeoutError, InvalidDurationError =>",
        )
        .replace(
            "await selected()",
            "propagate await ((deadline))(selected(), 5000)",
        );
    ambiguous(&source);
}

#[test]
fn discarded_operations_need_no_result_label_order() {
    let source = include_str!("../../../../test-projects/async-label-loop/src/main.op");
    let source = format!("import discard_promise, timeout from standard.async\n{source}");
    let observe = "let first: a, second: b = await selected()";
    for discard in [
        "discard_promise(selected())",
        "let job = selected()\n        discard_promise(job)",
        "discard_promise(timeout(selected(), 5))",
    ] {
        accepted(&source.replace(observe, discard));
    }
    for observed in [
        "let job = selected()\n        let moved = job\n        let first: a, second: b = await moved",
        "let job = start selected()\n        let first: a, second: b = await job",
    ] {
        ambiguous(&source.replace(observe, observed));
    }
}

#[test]
fn captured_invocations_keep_enclosing_loop_reads() {
    let source = include_str!("../../../../test-projects/async-label-loop/src/main.op");
    let captured = source.replace(
        "        let first: a, second: b = await selected()",
        "        let copy = selected
        let run = async f(): void =>
            let first: a, second: b = await copy()
            return void
        await run()",
    );
    accepted(&captured.replace("let copy = selected", "let copy = original"));
    ambiguous(&captured);
}

#[test]
fn unobserved_callback_copies_do_not_constrain_labels() {
    let source = include_str!("../../../../test-projects/async-label-loop/src/main.op");
    let copied = source.replace("        selected = other", "        selected = original")
        .replace("        let first:", "        selected = other\n        let mutable copy = selected\n        copy = original\n        let first:")
        .replace("await selected()", "await copy()");
    accepted(&copied);
    ambiguous(&copied.replace("        copy = original\n", ""));
}

#[test]
fn only_reaching_copies_can_change_loop_header_labels() {
    let copies = SOURCE.replace(
        "    let mutable turn",
        "    let mutable other = original\n    let mutable turn",
    );
    for writes in [
        "selected = other\n            selected = original",
        "loop =>\n                selected = other\n                selected = original\n                break",
    ] {
        accepted(&copies.replace(
            "selected = replacement",
            &format!("{writes}\n            other = replacement"),
        ));
    }
    ambiguous(&copies.replace(
        "selected = replacement",
        "selected = other\n            other = replacement",
    ));
}

#[test]
fn definite_writebacks_follow_the_supplied_callback_not_the_old_pointee() {
    let source = format!(
        "let install = f<T>(mutable ref dst: T, src: T): void =>\n    dst = src\n    return void\n\n{}",
        SOURCE.replace(
            "        break",
            "        install(mutable ref selected, original)\n        break"
        )
    );
    accepted(&source);
    let changed = source.replace("selected, original", "selected, replacement");
    accepted(&changed.replace("first: a, second: b", "left: a, right: b"));
    assert!(check(&changed).is_err());
    let conditional = source.replace("    dst = src", "    if true:\n        dst = src");
    ambiguous(&conditional);
    let uncertain = source
        .replace("    dst = src", "    if true:\n        dst = src")
        .replace("selected, original", "selected, replacement");
    ambiguous(&uncertain);
}

#[test]
fn repeated_identical_writeback_inputs_share_predecessors() {
    let body = SOURCE
        .split("    let mutable turn")
        .next()
        .expect("producers");
    let calls = "    keep(mutable ref copy, copy)\n".repeat(32);
    let source = format!(
        "let keep = f<T>(mutable ref dst: T, src: T): void =>
    if true:
        dst = src
    return void

let update = f<T>(mutable ref dst: T, src: T): void =>
    let mutable copy = src
{calls}    dst = copy
    return void

{body}    update(mutable ref selected, replacement)
    let left: a, right: b = await selected()
    return void
"
    );
    accepted(&source);
    assert!(check(&source.replace("left: a, right: b", "first: a, second: b")).is_err());
}

#[test]
fn condition_writebacks_reach_both_the_body_and_the_false_exit() {
    let body = SOURCE
        .split("    let mutable turn")
        .next()
        .expect("producers");
    for invoke in [
        "update(mutable ref selected, replacement)",
        "while install(mutable ref selected, replacement):
        let left: x, right: y = await selected()
        break",
        "while install(mutable ref selected, replacement):
        selected = original
        continue",
    ] {
        let source = format!(
            "let update = f<T>(mutable ref dst: T, src: T): void =>
    while install(mutable ref dst, src):
        break
    return void

let install = f<T>(mutable ref dst: T, src: T): boolean =>
    dst = src
    return false

{body}    {invoke}
    let left: a, right: b = await selected()
    return void
"
        );
        assert!(
            check(&source.replace("left: a, right: b", "first: a, second: b")).is_err(),
            "stale labels: {source}"
        );
        accepted(&source);
    }
}

#[test]
fn helper_local_loops_preserve_identity_writebacks() {
    let body = SOURCE
        .split("    let mutable turn")
        .next()
        .expect("producer declarations");
    let source = format!(
        "let keep = f<T>(mutable ref value: T): void =>
    let mutable n: int64 = 0
    while n < 1:
        n = n + 1
    return void

{body}    keep(mutable ref selected)
    let first: a, second: b = await selected()
    return void
"
    );
    accepted(&source);
    let possible_write = source
        .replace("mutable ref value: T", "mutable ref value: T, other: T")
        .replace(
            "        n = n + 1",
            "        value = other\n        n = n + 1",
        )
        .replace(
            "mutable ref selected)",
            "mutable ref selected, replacement)",
        );
    ambiguous(&possible_write);
}

#[test]
fn identity_writeback_preserves_loop_header_labels() {
    let keep = format!(
        "let keep = f<T>(mutable ref value: T): void =>\n    return void\n\n{}",
        SOURCE.replace(
            "        break",
            "        keep(mutable ref selected)\n        break"
        )
    );
    ambiguous(&keep);
    accepted(&keep.replace(
        "        keep(",
        "        selected = original\n        keep(",
    ));
}
