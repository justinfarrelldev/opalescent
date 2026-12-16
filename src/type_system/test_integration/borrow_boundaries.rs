//! Expression boundaries cannot silently convert borrows into owned values.
use super::{TypeChecker, parse_pipeline};

fn rejected(source: &str, expected: &str) {
    let errors = TypeChecker::new()
        .type_check_program(&parse_pipeline(source))
        .expect_err("invalid call or value boundary must be rejected");
    assert!(format!("{errors:?}").contains(expected), "{errors:?}");
}

#[test]
fn guard_fallback_cannot_erase_callback_modes() {
    rejected(
        "let increment = f(ref n: int64): int64 => n + 1
let owned = f(n: int64): int64 => n + 1

entry main = async f(): void =>
    let callbacks = [owned]
    let alias = guard callbacks.at(0) into selected else increment
    let _answer = alias(7)
    return void
",
        "borrowed parameters",
    );
}

#[test]
fn guard_fallback_cannot_export_a_borrowed_parameter() {
    let source = "entry main = async f(): void =>
    let numbers: int64[] = [1]
    let n: int64 = 3
    let fallback = f(ref value: int64): int64 =>
        let saved = guard numbers.at(9) into value else value
        return saved
    let _answer = fallback(ref n)
    return void
";
    rejected(source, "guard fallback");
    rejected(
        &source.replace("into value", "into selected"),
        "guard fallback",
    );
}

#[test]
fn inner_guard_shadow_cannot_erase_an_outer_borrow() {
    rejected(
        "let escape = f(ref value: int64): int64 =>
    let numbers: int64[] = [1]
    let _n = guard numbers.at(0) into outer else (guard numbers.at(1) into value else 2)
    return value

entry main = f(): void =>
    let n: int64 = 7
    let _copy = escape(ref n)
    return void
",
        "second-class borrow 'value'",
    );
}

#[test]
fn grouping_preserves_member_writebacks() {
    let source = include_str!("../../../test-projects/async-blocking-grouped/src/main.op");
    rejected(source, "display -> print");
    rejected(
        &source.replace("choices.at", "(choices.at)"),
        "display -> print",
    );
}

#[test]
fn grouping_preserves_borrowed_call_preconditions() {
    rejected(
        "let noisy = f(ref n: int64): int64 =>
    print(n)
    return n + 1

pure caller = f(n: int64): int64 =>
    return ((noisy))(ref n)

entry main = f(): void =>
    let _n = caller(2)
    return void
",
        "PurityViolation",
    );
}

#[test]
fn destructured_calls_require_the_same_purity_as_scalar_calls() {
    let source = "let noisy = f(ref n: int64): left: int64, right: int64 =>
    print(n)
    return left: n + 1, right: n + 2

pure caller = f(n: int64): int64 =>
    let left: x, right: y = ((noisy))(ref n)
    return x + y

entry main = f(): void =>
    let _n = caller(2)
    return void
";
    rejected(source, "PurityViolation");
    rejected(&source.replace("((noisy))", "noisy"), "PurityViolation");
}

#[test]
fn function_cast_cannot_erase_callback_modes() {
    rejected(
        "let increment = f(ref n: int64): int64 => n + 1

entry main = async f(): void =>
    let alias = increment as f(int64): int64
    let _answer = alias(7)
    return void
",
        "InvalidCast",
    );
}
