//! Async syntax must survive parsing in declarations and expression position.
use super::Parser;
use crate::ast::{Decl, Expr, UnaryOp};
use crate::lexer::Lexer;

fn parser(source: &str) -> Parser {
    let (tokens, errors) = Lexer::new(source).tokenize();
    assert!(errors.is_empty(), "{errors:?}");
    Parser::new(tokens)
}

#[test]
fn async_entry_and_cold_callable_keep_their_effect() {
    let entry = parser("entry main = async f(): void =>\n    await yield_now()\n    return void\n")
        .parse_declaration();
    assert!(
        matches!(entry, Ok(Decl::Function { ref metadata, .. }) if metadata.is_async),
        "{entry:?}"
    );
    for prefix in ["async ", ""] {
        let lambda = parser(&format!("{prefix}f(): int64 => 1")).parse_expression();
        assert!(
            matches!(lambda, Ok(Expr::Lambda { ref metadata, .. }) if metadata.is_async != prefix.is_empty()),
            "{lambda:?}"
        );
    }
}

#[test]
fn start_policies_are_single_prefixes_not_early_propagation() {
    for prefix in ["start", "start independent", "start propagate"] {
        let source = format!("{prefix} read(path)");
        let parsed = parser(&source)
            .parse_expression()
            .expect("valid scheduler syntax");
        let Expr::Unary {
            operator, operand, ..
        } = parsed
        else {
            unreachable!("missing operation: {source}");
        };
        assert_eq!(operator.to_string(), prefix);
        assert!(matches!(*operand, Expr::Call { .. }));
    }
    let formatter = crate::formatter::printer::Formatter::with_defaults();
    for keyword in ["threaded", "isolated"] {
        for prefix in ["await", "start", "start independent", "start propagate"] {
            let source = [prefix, keyword, "checksum(data)"].join(" ");
            let Expr::Unary {
                operator, operand, ..
            } = parser(&source)
                .parse_expression()
                .expect("scheduler prefix")
            else {
                unreachable!("expected outer operation");
            };
            assert_eq!(operator.to_string(), prefix);
            let Expr::Unary {
                operator: boundary,
                operand: call,
                ..
            } = *operand
            else {
                unreachable!("expected worker boundary");
            };
            assert_eq!(boundary.to_string(), keyword);
            assert!(matches!(*call, Expr::Call { .. }));
            let program = [
                "entry main = async f(): void =>\n    let job = ",
                source.as_str(),
                "\n    return void\n",
            ]
            .concat();
            assert_eq!(
                formatter
                    .format_source(&program)
                    .expect("worker call")
                    .trim(),
                program.trim()
            );
        }
        assert!(matches!(
            parser(&[keyword, "(1)"].concat()).parse_expression(),
            Ok(Expr::Call { .. })
        ));
    }
    let ty = "StartedPromise<string errors ParseError, InvalidDurationError>";
    assert_eq!(
        parser(ty)
            .parse_type()
            .expect("valid scheduler syntax")
            .to_signature_string(),
        ty
    );
    assert!(matches!(
        parser("start + 1").parse_expression(),
        Ok(Expr::Binary { .. })
    ));
}

#[test]
fn using_declarations_own_the_remainder_of_their_block() {
    use crate::ast::Stmt;
    let formatter = crate::formatter::printer::Formatter::with_defaults();
    let source = "entry main = async f(): void =>
    if true:
        using first = propagate await open_reader(source)
        using second = propagate await open_writer(output)
        await yield_now()
    return void
";
    let printed = formatter
        .format_source(source)
        .expect("scoped acquisitions");
    assert_eq!(printed.trim(), source.trim());
    let Decl::Function { body, .. } = parser(source).parse_declaration().expect("entry") else {
        unreachable!()
    };
    let Stmt::Block {
        statements: outer, ..
    } = body
    else {
        unreachable!()
    };
    let &[
        Stmt::If {
            ref then_branch, ..
        },
        Stmt::Return { .. },
    ] = outer.as_slice()
    else {
        unreachable!()
    };
    let mut scope = then_branch.as_ref();
    for expected in ["first", "second"] {
        let &Stmt::Block { ref statements, .. } = scope else {
            unreachable!()
        };
        let &[
            Stmt::Using {
                ref binding,
                body: ref inner,
                ..
            },
        ] = statements.as_slice()
        else {
            unreachable!()
        };
        assert_eq!(binding.name, expected);
        scope = inner;
    }
    assert!(
        matches!(*scope, Stmt::Block { ref statements, .. } if matches!(statements.as_slice(), &[Stmt::Expression { .. }]))
    );
}

#[test]
fn defer_preserves_one_call_and_its_observation_policy() {
    let formatter = crate::formatter::printer::Formatter::with_defaults();
    for action in [
        "release(lease)",
        "sender.close()",
        "await finish()",
        "propagate close()",
        "propagate await remove(path)",
    ] {
        let source =
            format!("entry main = async f(): void =>\n    defer {action}\n    return void\n");
        let printed = formatter.format_source(&source).expect("deferred call");
        assert!(
            printed.contains(&format!("    defer {action}\n")),
            "{printed}"
        );
    }
    for invalid in [
        "defer value",
        "defer close() + 1",
        "defer await pending",
        "defer start close()",
    ] {
        assert!(parser(invalid).parse_statement().is_err(), "{invalid}");
    }
    assert!(matches!(
        parser("defer(value)").parse_statement(),
        Ok(crate::ast::Stmt::Expression {
            expr: Expr::Call { .. },
            ..
        })
    ));
}

#[test]
fn explicit_generic_calls_bind_before_scheduler_prefixes() {
    for prefix in ["await", "start", "start independent", "start propagate"] {
        let source = format!("{prefix} receive<string[]>(items)");
        let parsed = parser(&source).parse_expression().expect("generic call");
        assert!(
            matches!(parsed, Expr::Unary { ref operand, .. } if matches!(**operand, Expr::Call { generic_args: Some(_), .. })),
            "{source}: {parsed:?}"
        );
    }
    let comparison = parser("await value() < count")
        .parse_expression()
        .expect("comparison");
    assert!(
        matches!(comparison, Expr::Binary { ref left, .. } if matches!(**left, Expr::Unary { operator: UnaryOp::Await, .. }))
    );
}

#[test]
fn await_binds_to_call_before_addition() {
    let expression = parser("await read_number(path) + 1").parse_expression();
    assert!(
        matches!(expression, Ok(Expr::Binary { ref left, .. }) if matches!(**left,
            Expr::Unary { operator: UnaryOp::Await, ref operand, .. } if matches!(**operand, Expr::Call { .. })
        )),
        "{expression:?}"
    );
}
