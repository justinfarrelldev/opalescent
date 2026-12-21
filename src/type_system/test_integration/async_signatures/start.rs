//! Starting a child and observing it are separate error-checking boundaries.
use super::{accepted, check};

#[test]
fn start_requires_both_fixes_at_admission_for_direct_and_named_work() {
    let named = include_str!("../../../../test-projects/async-start-policy/src/main.op");
    let direct = named
        .replace("    let pending = sleep_ms(1)\n", "")
        .replace("start pending", "start sleep_ms(1)");
    for source in [named, &direct] {
        let error = check(source).expect_err("unqualified fallible start");
        assert!(
            error.contains("start independent") && error.contains("start propagate"),
            "{error}"
        );
        accepted(&source.replace("start ", "start independent "));
        accepted(
            &source
                .replace("start ", "start propagate ")
                .replace("propagate await running", "await running"),
        );
    }
}

#[test]
fn missing_supervised_leaf_is_attributed_to_start_not_observation() {
    let source = "import sleep_ms from standard.async
import string_to_int64 from standard
let read = async f(): int64 errors InvalidDurationError, ParseError =>
    propagate await sleep_ms(10)
    return propagate string_to_int64('bad')
##
  Description: The parent handles only timer failures.
##
entry main = async f(): void errors InvalidDurationError =>
    let named = read()
    let running = start propagate named
    let _value = await running
    return void
";
    let error = check(source).expect_err("missing ParseError");
    let start = source.find("start propagate").expect("start site");
    assert!(
        error.contains("ParseError") && error.contains(&format!("SourceOffset({start})")),
        "{error}"
    );
    accepted(&source.replace(
        "void errors InvalidDurationError",
        "void errors InvalidDurationError, ParseError",
    ));
}
