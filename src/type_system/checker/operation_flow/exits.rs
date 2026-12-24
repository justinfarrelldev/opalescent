//! Locate the source exit of an affine obligation, even under a dedent.
use super::{Body, Expr, LambdaBody, Span, Stmt};
use crate::ast::AstNode;

impl Body<'_> {
    /// Parameter obligations live until the entire callable exits.
    pub(super) fn exit(self) -> Span {
        match self {
            Self::Statement(stmt) => executable_end(stmt),
            Self::Lambda(LambdaBody::Block(stmts), span) => implicit_exit(stmts, span),
            Self::Lambda(LambdaBody::Expression(expr), _) => Span::single(expr.span().end),
        }
    }
}

/// Report creation and any transfer separately from the failing exit.
pub(super) fn unobserved(slot: &super::Obligation, span: Span) -> super::TypeError {
    super::invalid(
        span,
        &format!(
            "unobserved promise '{}' {}; {} before leaving this scope",
            slot.name,
            slot.origins.describe(),
            slot.observation.advice(&slot.name)
        ),
    )
}

/// The first source position after the final executable statement, not
/// the next declaration following the dedent or an unrelated comment.
pub(super) fn implicit_exit(statements: &[Stmt], span: Span) -> Span {
    statements
        .iter()
        .rfind(|stmt| !matches!(stmt, Stmt::Comment { .. }))
        .map_or_else(|| Span::single(span.end), executable_end)
}

/// A compound statement can end at the next statement's dedent. Follow
/// the final lexical child rather than highlighting that unrelated token.
pub(super) fn executable_end(stmt: &Stmt) -> Span {
    match stmt {
        Stmt::Block {
            statements, span, ..
        } => implicit_exit(statements, *span),
        Stmt::If {
            then_branch,
            else_branch,
            ..
        } => executable_end(else_branch.as_deref().unwrap_or(then_branch)),
        Stmt::While { body, .. }
        | Stmt::For { body, .. }
        | Stmt::Loop { body, .. }
        | Stmt::Using { body, .. }
        | Stmt::Guard {
            else_body: body, ..
        } => executable_end(body),
        Stmt::Let {
            initializer: Some(expr),
            ..
        }
        | Stmt::LetDestructure {
            initializer: expr, ..
        }
        | Stmt::Expression { expr, .. }
        | Stmt::Assignment { value: expr, .. } => {
            // Parentheses are real end tokens, unlike a synthetic dedent.
            let mut tail = expr;
            // Follow the syntactically last operand through wrappers, not
            // just the outer await. An explicit cause follows the call.
            while let Expr::Unary { operand, .. }
            | Expr::Binary { right: operand, .. }
            | Expr::Propagate {
                call: operand,
                cause: None,
                ..
            }
            | Expr::Propagate {
                cause: Some(operand),
                ..
            } = tail
            {
                tail = operand;
            }
            expression_end(tail, stmt)
        }
        _ => Span::single(stmt.span().end),
    }
}

/// Compound operands end at their last child; ordinary values use the statement boundary.
fn expression_end(tail: &Expr, stmt: &Stmt) -> Span {
    match tail {
        Expr::If {
            then_branch,
            else_branch,
            ..
        } => executable_end(else_branch.as_deref().unwrap_or(then_branch)),
        Expr::Loop { body, .. } => executable_end(body),
        Expr::Guard { else_branch, .. } => executable_end(else_branch),
        _ => Span::single(stmt.span().end),
    }
}
