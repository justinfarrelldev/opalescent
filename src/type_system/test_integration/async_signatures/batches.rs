use super::{accepted, check};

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
