//! Hover provider for Opalescent LSP.

extern crate alloc;

use crate::lexer::Lexer;
use crate::lsp::completion::get_completions;
use crate::lsp::definition::word_at_position;
use crate::lsp::protocol::{HoverResult, Position};
use crate::parser::Parser;
use crate::token::TokenType;
use crate::type_system::checker::TypeChecker;

/// Ignore imported metadata inside a shadowing lexical scope. Hover must
/// also work while a call is incomplete, before checking can resolve it.
fn locally_bound(tokens: &[crate::token::Token], word: &str, position: Position) -> bool {
    let mut depth = 0_usize;
    let mut binding = None;
    let mut parameter = false;
    let mut previous = None;
    for (index, token) in tokens.iter().enumerate() {
        let start = token.span.start;
        if (start.line, start.column)
            > (
                position.line.saturating_add(1),
                position.character.saturating_add(1),
            )
        {
            break;
        }
        match token.token_type {
            TokenType::Indent => {
                depth = depth.saturating_add(1);
                if parameter && binding.is_none() {
                    binding = Some(depth);
                }
                parameter = false;
            }
            TokenType::Dedent => {
                depth = depth.saturating_sub(1);
                if binding.is_some_and(|level| level > depth) {
                    binding = None;
                }
            }
            TokenType::Identifier(ref name) if name == word => {
                if matches!(previous, Some(&TokenType::Let | &TokenType::Into)) {
                    binding.get_or_insert(depth);
                } else if matches!(previous, Some(&TokenType::LeftParen | &TokenType::Comma))
                    && tokens
                        .get(index.saturating_add(1))
                        .is_some_and(|next| next.token_type == TokenType::Colon)
                {
                    parameter = true;
                }
            }
            TokenType::Mutable => continue,
            _ => {}
        }
        previous = Some(&token.token_type);
    }
    binding.is_some() || parameter
}

/// The warning is part of each API's contract, not an optional link. The
/// integration tests compare the entire text against the language reference.
fn scheduler_contract(program: &crate::ast::Program, word: &str) -> Option<HoverResult> {
    use crate::ast::{Decl, ImportItem};
    let name = program.declarations.iter().find_map(|decl| {
        let Decl::Import {
            ref source,
            ref items,
            ..
        } = *decl
        else {
            return None;
        };
        if source != "standard.async" {
            return None;
        }
        items.iter().find_map(|item| match *item {
            ImportItem::Named {
                ref name,
                ref alias,
                ..
            } if alias.as_ref().unwrap_or(name) == word => Some(name.as_str()),
            _ => None,
        })
    })?;
    let contract = match name {
        "timeout" => {
            "**`timeout(operation, milliseconds)` sets a deadline, not a maximum wait.** The clock starts when the wrapper starts. If the deadline wins, the runtime requests cancellation and waits for the operation, its children and cleanup to finish before returning `TimeoutError`. A 5,000 ms timeout can therefore take longer than five seconds. Cancellation cannot undo an accepted write."
        }
        "cancel_operation" => {
            "**`await cancel_operation(operation)`** asks this started operation and its children to stop, then waits until they have finished and released their resources. It consumes the handle. It cannot undo a write or forcibly stop a thread. A completed success is discarded. Use `guard` or `propagate` for errors remaining on the handle. Failures covered by `start propagate` already propagate through the owner."
        }
        _ => return None,
    };
    Some(HoverResult {
        contents: contract.to_owned(),
        range: None,
    })
}

/// Return hover content for symbol at `position`.
#[must_use]
pub fn get_hover(source: &str, position: Position) -> Option<HoverResult> {
    let hovered_word = word_at_position(source, position)?;

    let lexer = Lexer::new(source);
    let (tokens, lex_errors) = lexer.tokenize();
    if !lex_errors.is_empty() {
        return None;
    }

    // This prefix has no import. Match the parser's identifier lookahead
    // rather than stealing hover from an ordinary function named threaded.
    if hovered_word == "threaded"
        && tokens.windows(2).any(|pair| {
            let [ref prefix, ref target] = *pair else {
                return false;
            };
            let start = prefix.span.start;
            matches!(prefix.token_type, TokenType::Identifier(ref name) if name == "threaded")
                && matches!(target.token_type, TokenType::Identifier(_))
                && start.line == position.line.saturating_add(1)
                && position
                    .character
                    .saturating_add(1)
                    .checked_sub(start.column)
                    .is_some_and(|offset| offset < hovered_word.len())
        })
    {
        return Some(HoverResult {
            contents: "**`threaded`** prepares an isolated call on the runtime’s worker pool. `start` schedules it; `await` starts it if needed and waits for the result. The compiler rejects unsafe sharing of mutable state. No dedicated thread, fixed thread identity or separate CPU core is guaranteed. Use it on a synchronous call, not a function declaration.".to_owned(),
            range: None,
        });
    }
    let parser = Parser::new(tokens.clone());
    let (program, _parse_errors) = parser.parse();

    if let Some(parsed_program) = program {
        if let Some(result) = scheduler_contract(&parsed_program, &hovered_word) {
            if !locally_bound(&tokens, &hovered_word, position) {
                return Some(result);
            }
        }
        let mut checker = TypeChecker::new();
        if checker.type_check_program(&parsed_program).is_ok() {
            if let Some(members) = checker.expanded_error_set_members(&hovered_word) {
                return Some(HoverResult {
                    contents: format!("`{}`: error set = {}", hovered_word, members.join(", ")),
                    range: None,
                });
            }
            if let Some(symbol) = checker.symbol_table().lookup(&hovered_word) {
                return Some(HoverResult {
                    contents: format!("`{}`: {}", symbol.name, symbol.core_type),
                    range: None,
                });
            }
        }
    }

    for completion in get_completions(source, position) {
        if completion.label == hovered_word {
            return Some(HoverResult {
                contents: format!("`{}`", completion.label),
                range: None,
            });
        }
    }

    for token in tokens {
        if let TokenType::Identifier(name) = token.token_type {
            if name == hovered_word {
                return Some(HoverResult {
                    contents: format!("identifier `{name}`"),
                    range: None,
                });
            }
        }
    }

    Some(HoverResult {
        contents: format!("identifier `{hovered_word}`"),
        range: None,
    })
}
