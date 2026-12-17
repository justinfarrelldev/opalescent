use super::{accepted, check};

#[test]
fn grouped_guards_consume_moved_settled_items() {
    accepted(&iteration(
        "let moved = item\n        guard (moved) else err =>\n            continue",
    ));
    accepted(
        &include_str!("../../../../test-projects/async-settled/src/main.op")
            .replace("guard outcome", "guard (outcome)"),
    );
}

#[test]
fn ordinary_arguments_cannot_discharge_settlements() {
    for (import, call) in [("diagnostic", "diagnostic"), ("diagnostic as log", "log")] {
        for value in ["item", "results"] {
            let source = iteration(&format!("{call}({value})")).replace(
                "import all_settled",
                &format!("import {import}, all_settled"),
            );
            let source = if value == "results" {
                source.replace("    for item in results:\n        ", "    ")
            } else {
                source
            };
            let err = check(&source).expect_err("consumer must be guard or iteration");
            assert!(err.contains("checked outcome"), "{err}");
        }
    }
}

#[test]
fn batch_rejects_multiple_success_fields_before_observation() {
    let source = "import all_settled, discard_promise from standard.async\n\nlet pair = async f(): left: int64, right: int64 =>\n    return left: 1, right: 2\n\nentry main = async f(): void =>\n    discard_promise(all_settled([pair()]))\n    return void\n";
    assert!(check(source).unwrap_err().contains("one success"));
}

#[test]
fn mapper_checks_admission_and_deferred_validation() {
    let source = include_str!("../../../../test-projects/async-map-concurrent/src/main.op");
    accepted(source);
    for (replacement, diagnostic) in [
        ("inputs, 0, parse", "positive int32"),
        ("inputs, -1, parse", "positive int32"),
        ("inputs, 2147483648, parse", "positive int32"),
        ("inputs, 1, string_to_int64", "async function"),
        ("inputs, 1, yield_now", "async function"),
        ("inputs, 1, start independent parse('1')", "async function"),
        ("[1,2], 2, parse", "async function"),
    ] {
        let err =
            check(&source.replace("inputs, 1, parse", replacement)).expect_err("invalid mapper");
        assert!(err.contains(diagnostic), "{replacement}: {err}");
    }
    let unchecked = source.replace(
        "propagate await concurrent(inputs, limit",
        "await concurrent(inputs, limit",
    );
    assert!(
        check(&unchecked)
            .unwrap_err()
            .contains("InvalidConcurrencyLimitError")
    );
}

fn iteration(body: &str) -> String {
    format!(
        "import all_settled, sleep_ms from standard.async\n\nentry main = async f(): void =>\n    let results = await all_settled([sleep_ms(5)])\n    for item in results:\n        {body}\n    return void\n"
    )
}

#[test]
fn settlement_transfers_one_obligation_per_iteration() {
    accepted(include_str!(
        "../../../../test-projects/async-settled/src/main.op"
    ));
    let observe = "guard item else err =>\n            continue";
    accepted(&iteration(observe));
    accepted(&iteration(&format!(
        "{observe}\n        loop =>\n            break"
    )));
    for (body, diagnostic) in [
        ("continue".to_owned(), "item"),
        (format!("{observe}\n        break"), "unread"),
        (format!("{observe}\n        return void"), "unread"),
        (format!("{observe}\n        {observe}"), "already consumed"),
    ] {
        let error = check(&iteration(&body)).expect_err("cannot abandon checked outcomes");
        assert!(error.contains(diagnostic), "{body}: {error}");
    }
    let twice = iteration(observe).replace("    return void", "    for other in results:\n        guard other else err =>\n            continue\n    return void");
    assert!(check(&twice).unwrap_err().contains("already consumed"));
}

#[test]
fn batch_literals_move_cold_members_only_once() {
    accepted(include_str!(
        "../../../../test-projects/async-batch-cold/src/main.op"
    ));
    for (input, diagnostic) in [
        ("[first, first]", "already consumed"),
        ("[first, number()]", "same success"),
        ("first", "batch literal"),
        ("[start first]", "cold promise"),
    ] {
        let source = format!(
            "import all_settled, discard_promise, yield_now from standard.async\n\nlet number = async f(): int64 => 3\n\nentry main = async f(): void =>\n    let first = yield_now()\n    discard_promise(all_settled({input}))\n    return void\n"
        );
        let error = check(&source).expect_err("invalid batch input");
        assert!(error.contains(diagnostic), "{input}: {error}");
    }
}
