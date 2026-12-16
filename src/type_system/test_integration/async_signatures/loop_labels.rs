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
