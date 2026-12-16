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
fn await_binds_to_call_before_addition() {
    let expression = parser("await read_number(path) + 1").parse_expression();
    assert!(
        matches!(expression, Ok(Expr::Binary { ref left, .. }) if matches!(**left,
            Expr::Unary { operator: UnaryOp::Await, ref operand, .. } if matches!(**operand, Expr::Call { .. })
        )),
        "{expression:?}"
    );
}
