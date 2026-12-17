use super::{accepted, check};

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
