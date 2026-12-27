//! Expression-statement checking, including binding-producing guards.
use super::{
    CoreType, Expr, GuardBindingInfo, GuardCheckRequest, GuardUsage, TypeChecker, TypeError,
};

impl TypeChecker {
    /// A cleanup wait creates a new scoped child after earlier work has
    /// joined. It cannot consume a handle that was already drained.
    pub(super) fn type_check_defer(&mut self, expr: &Expr) -> Result<(), TypeError> {
        use crate::ast::AstNode;
        use crate::type_system::async_types::Consumer;
        let Some(
            deferred @ &Expr::Call {
                ref callee,
                ref args,
                ..
            },
        ) = crate::ast::deferred_call(expr)
        else {
            return Err(super::super::async_effects::invalid(
                expr.span(),
                "defer requires one call",
            ));
        };
        if self.admission_sender(callee).is_some() {
            return Err(super::super::async_effects::invalid(
                expr.span(),
                "a deferred seal keeps the producer open; call seal_admission directly before draining",
            ));
        }
        if matches!(self.consumer(callee), Some((_, Consumer::Cancel))) {
            return Err(super::super::async_effects::invalid(
                expr.span(),
                "defer cannot cancel a started handle after join; await cancel_operation directly before scope exit",
            ));
        }
        if let Some(arg) = args
            .iter()
            .find(|arg| matches!(**arg, Expr::BorrowArgument { .. }))
        {
            return Err(super::super::async_effects::invalid(
                arg.span(),
                "defer captures owned arguments; a borrow cannot outlive the registration call",
            ));
        }
        // A guard is not a legal deferred action. Only redirect diagnostics
        // for the delayed call itself, never an eager registration operand.
        let checked = match *expr {
            Expr::Call {
                ref generic_args,
                span,
                ..
            } => self
                .resolve_call_type(callee, generic_args.as_deref(), args, span)
                .map(|call| call.return_types),
            Expr::Unary {
                operator: crate::ast::UnaryOp::Await,
                ref operand,
                span,
                ..
            } => self.bare_await(operand, span).map(|call| call.return_types),
            _ => self.type_check_expr(expr).map(|ty| vec![ty]),
        };
        if self.deferred_loan(deferred) {
            return Err(super::super::async_effects::invalid(
                expr.span(),
                "defer cannot own a scoped file, peer, exchange or listener; await the operation directly",
            ));
        }
        if self.context.batch_layouts.response_method(callee).is_some() {
            return Err(super::super::async_effects::invalid(
                expr.span(),
                "defer a named helper that owns the HTTP response",
            ));
        }
        // Only the resolved intrinsic has a shutdown layout. Its receiver
        // is a lexical loan, not an owned argument for a deferred action.
        // Sealing after child join would also be too late to wake accepts.
        if self
            .context
            .batch_layouts
            .shutdown_method(callee.direct_callee())
            .is_some()
        {
            return Err(super::super::async_effects::invalid(
                expr.span(),
                "defer cannot own a shutdown receiver; call stop_accepting directly before joining clients",
            ));
        }
        match checked {
            Err(TypeError::UnhandledCallError {
                error_types, span, ..
            }) if span == TypeError::span_from_span(expr.span()) => {
                let policy = if matches!(
                    *expr,
                    Expr::Unary {
                        operator: crate::ast::UnaryOp::Await,
                        ..
                    }
                ) {
                    "defer propagate await"
                } else {
                    "defer propagate"
                };
                Err(super::super::async_effects::invalid(
                    expr.span(),
                    &format!(
                        "unhandled cleanup errors ({error_types}); use `{policy}` and declare the errors, or handle them in a named cleanup helper"
                    ),
                ))
            }
            Ok(types)
                if types
                    .iter()
                    .any(crate::type_system::async_types::contains_operation) =>
            {
                Err(super::super::async_effects::invalid(
                    expr.span(),
                    "defer cannot discard an operation; use `defer await` for a cold cleanup call",
                ))
            }
            result => result.map(|_| ()),
        }
    }

    /// Check an ordinary expression or a guard used in statement position.
    pub(super) fn type_check_expression_statement(
        &mut self,
        expr: &Expr,
        expected_return: Option<&[CoreType]>,
    ) -> Result<(), TypeError> {
        if let Expr::Guard {
            expr: ref guarded_expr,
            binding_name: ref guard_name,
            binding_type: ref guard_type,
            is_mutable,
            else_branch: ref guard_else,
            span: guard_span,
            ..
        } = *expr
        {
            let binding_info = GuardBindingInfo {
                name: guard_name.as_str(),
                annotation: guard_type.as_ref(),
                is_mutable,
                span: guard_span,
            };
            self.type_check_guard_expr(GuardCheckRequest {
                expr: guarded_expr.as_ref(),
                binding: &binding_info,
                error_binding: None,
                else_branch: guard_else.as_ref(),
                usage: GuardUsage::Statement,
                expected_return,
            })?;
        } else {
            self.type_check_expr(expr)?;
        }
        Ok(())
    }
}
