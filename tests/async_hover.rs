//! The editor must display the complete deadline contract at use sites,
//! even when a cold operation is named and consumed on another line.
#[cfg(test)]
mod tests {
    use opalescent::lsp::{hover::get_hover, protocol::Position};

    #[test]
    fn scheduler_alias_respects_lexical_shadowing() {
        let source = "import timeout as limit from standard.async\nentry main = async f(): void =>\n    let a = limit(work(), 1)\n    let limit = helper\n    let b = limit(work(), 2)\n    return void\n";
        let deadline = |line| {
            get_hover(
                source,
                Position {
                    line,
                    character: 13,
                },
            )
            .is_some_and(|hover| hover.contents.contains("sets a deadline"))
        };
        assert!(deadline(2));
        assert!(!deadline(4));
    }

    #[test]
    fn threaded_hover_shows_the_full_contextual_keyword_contract() {
        let proposal =
            include_str!("../docs/design/language-proposals/structured-async/proposal.md");
        let summary = proposal
            .lines()
            .find(|line| line.starts_with("> **`threaded`**"))
            .expect("keyword contract");
        for (example, contextual) in [
            ("let call = threaded checksum(data)", true),
            ("let call = start threaded checksum(data)", true),
            ("let value = await threaded checksum(data)", true),
            ("let value = await threaded(1)", false),
            ("# start threaded checksum(data)", false),
        ] {
            let source =
                format!("entry main = async f(): void =>\n    {example}\n    return void\n");
            let position = Position {
                line: 1,
                character: 4 + example.find("threaded").expect("keyword") + 1,
            };
            let has_contract = get_hover(&source, position)
                .is_some_and(|hover| hover.contents.contains(summary.trim_start_matches("> ")));
            assert_eq!(has_contract, contextual, "{example}");
        }
        let reference = include_str!("../STDLIB.md");
        assert!(reference.contains(summary));
        assert!(reference.contains("let left_job = start threaded checksum(left_bytes)"));
        assert!(reference.contains("let job = start threaded fill_builder(builder)"));
    }

    #[test]
    fn cancellation_limits_are_visible_at_the_call() {
        let reference =
            include_str!("../docs/design/language-proposals/structured-async/proposal.md");
        for (name, prefix, call) in [
            (
                "timeout",
                "timeout(operation, milliseconds)",
                "propagate await timeout(work(), 5000)",
            ),
            (
                "timeout",
                "timeout(operation, milliseconds)",
                "let pending = timeout(work(), 5000)\n    propagate await pending",
            ),
            (
                "cancel_operation",
                "await cancel_operation(operation)",
                "propagate await cancel_operation(handle)",
            ),
        ] {
            let quote = format!("> **`{prefix}`");
            let expected = reference
                .lines()
                .find(|line| line.starts_with(&quote))
                .expect("inline contract");
            assert!(
                include_str!("../STDLIB.md")
                    .lines()
                    .any(|line| line == expected),
                "standard library reference missing the inline {name} contract"
            );
            let source = format!(
                "import {name} from standard.async\n\nentry main = async f(): void =>\n    {call}\n    return void\n"
            );
            let position = Position {
                line: 3,
                character: 4 + call.find(name).expect("call") + 1,
            };
            let hover = get_hover(&source, position).expect("hover at call");
            assert!(
                hover.contents.contains(expected.trim_start_matches("> ")),
                "{call}: {}",
                hover.contents
            );
        }
    }
}
