//! Return-shape tracking helpers for function and lambda bodies.

extern crate alloc;

use super::{ReturnLabelMode, TypeChecker};
use crate::token::Span;
use crate::type_system::errors::TypeError;
use alloc::{collections::BTreeSet, format, string::String};

/// Only signs and grouping preserve a contextual literal. General constant
/// folding also traverses casts, which already specify a concrete width.
pub(super) fn signed_literal(mut expr: &crate::ast::Expr) -> Option<i128> {
    use crate::ast::{Expr, LiteralValue, UnaryOp};
    let mut negative = false;
    loop {
        match *expr {
            Expr::Literal {
                value: LiteralValue::Integer(value),
                ..
            } => {
                let value = i128::from(value);
                return if negative {
                    value.checked_neg()
                } else {
                    Some(value)
                };
            }
            Expr::Parenthesized {
                expr: ref inner, ..
            } => expr = inner,
            Expr::Unary {
                operator: ref sign @ (UnaryOp::Plus | UnaryOp::Negate),
                ref operand,
                ..
            } => {
                negative ^= *sign == UnaryOp::Negate;
                expr = operand;
            }
            _ => return None,
        }
    }
}

impl TypeChecker {
    /// Reconcile a checked result with its physical return slot. An integer
    /// packet keeps its type across aliases and arbitrary wrapping expressions;
    /// only a contextual literal can take its representation from the slot.
    pub(super) fn return_operand_type(
        &self,
        expected: &crate::type_system::types::CoreType,
        actual: crate::type_system::types::CoreType,
        expr: &crate::ast::Expr,
    ) -> Result<crate::type_system::types::CoreType, TypeError> {
        use super::helpers::{coerce_literal_to_expected, is_integer_type, type_mismatch_error};
        use crate::ast::AstNode;
        use crate::type_system::types::CoreType;
        if self.types_compatible(expected, &actual)
            || matches!(actual, CoreType::Variable(_))
            || matches!(*expected, CoreType::Variable(_))
        {
            return Ok(actual);
        }
        if let Some(literal) = coerce_literal_to_expected(expected, expr, &actual) {
            return Ok(literal);
        }
        if is_integer_type(expected) && is_integer_type(&actual) {
            // Keep ordinary synchronous integer reconciliation. Async calls
            // publish a typed packet whose representation cannot be changed
            // by the observer's expected type.
            if !self.context.is_async
                || signed_literal(expr).is_some_and(|value| {
                    super::helpers::integer_bounds(expected)
                        .is_some_and(|(lo, hi)| (lo..=hi).contains(&value))
                })
            {
                return Ok(expected.clone());
            }
            return Err(super::async_effects::invalid(
                expr.span(),
                &format!(
                    "integer result has type `{actual}`, not `{expected}`; convert it explicitly before returning"
                ),
            ));
        }
        Err(type_mismatch_error(expected, None, &actual, expr.span()))
    }

    /// Lifted block lambdas are statement bodies. Only an expression lambda
    /// has an implicit value; a discarded statement is not a return packet.
    pub(super) fn check_block_lambda_return(
        statements: &[crate::ast::Stmt],
        returns: &[crate::type_system::types::CoreType],
    ) -> Result<(), TypeError> {
        use crate::ast::Stmt;
        use crate::type_system::types::CoreType;
        if !matches!(*returns, [] | [CoreType::Unit]) {
            let mut body = statements
                .iter()
                .filter(|s| !matches!(**s, Stmt::Comment { .. }));
            if let (Some(&Stmt::Expression { span, .. }), None) = (body.next(), body.next()) {
                return Err(super::async_effects::invalid(
                    span,
                    "a value-producing block lambda needs an explicit `return`",
                ));
            }
        }
        Ok(())
    }

    /// Resolve an unlabeled forwarding expression once. Its eventual labels,
    /// not the intermediate cold handle, determine this return's shape.
    pub(super) fn resolve_return_shape(
        &mut self,
        values: &[crate::ast::LabeledValue],
        span: Span,
    ) -> Result<Option<super::call_resolution::ResolvedCallType>, TypeError> {
        use crate::ast::{AstNode, Expr, UnaryOp};
        if let [ref value] = *values {
            if value.label.is_empty() {
                let direct = match value.value {
                    Expr::Call {
                        ref callee,
                        ref generic_args,
                        ref args,
                        ..
                    } => Some(self.resolve_call_type(
                        callee,
                        generic_args.as_deref(),
                        args,
                        value.value.span(),
                    )?),
                    Expr::Unary {
                        operator: UnaryOp::Await,
                        ref operand,
                        ..
                    } => Some(self.bare_await(operand, value.value.span())?),
                    Expr::Propagate {
                        ref call,
                        cause: None,
                        ..
                    } if matches!(
                        **call,
                        Expr::Unary {
                            operator: UnaryOp::Await,
                            ..
                        }
                    ) =>
                    {
                        let shape = self.classify_fallible_call_shape(
                            call,
                            super::FallibleExpressionContext::Propagate,
                        )?;
                        self.ensure_propagate_error_types_allowed(
                            call,
                            &shape.error_types,
                            value.value.span(),
                        )?;
                        Some(super::call_resolution::ResolvedCallType {
                            return_types: shape.success_types,
                            return_labels: shape.return_labels,
                        })
                    }
                    _ => None,
                };
                if let Some(ref resolved) = direct {
                    self.ensure_return_label_mode(&resolved.return_labels, span)?;
                    // Direct forwarding bypasses ordinary expression checking.
                    // Preserve the affine observation for the return edge too.
                    if let Some(owner) = resolved
                        .return_types
                        .iter()
                        .find_map(super::operation_flow::Observation::of)
                    {
                        self.context
                            .operations
                            .producers
                            .insert(value.value.node_id().0, owner);
                    }
                    return Ok(direct);
                }
            }
        }
        let labels = values
            .iter()
            .filter(|value| !value.label.is_empty())
            .map(|value| value.label.clone())
            .collect::<Vec<_>>();
        if !labels.is_empty() && labels.len() != values.len() {
            return Err(TypeError::ReturnLabelMismatch {
                expected: "all values labeled or all values unlabeled".to_owned(),
                found: "mixed labeled and unlabeled values in one return".to_owned(),
                span: TypeError::span_from_span(span),
            });
        }
        self.ensure_return_label_mode(&labels, span)?;
        Ok(None)
    }

    /// Validate labels on the eventual result before wrapping any async signature.
    pub(super) fn validate_multi_return_signature_labels(
        return_count: usize,
        return_labels: &[String],
        span: Span,
    ) -> Result<(), TypeError> {
        if return_count > 1 && return_labels.len() != return_count {
            return Err(TypeError::MissingMultiReturnLabels {
                span: TypeError::span_from_span(span),
            });
        }
        Ok(())
    }

    /// Labels are source metadata, not a component of function type identity.
    pub(super) fn metadata_return_labels(
        metadata: &crate::ast::HotReloadMetadata,
    ) -> Option<&[String]> {
        (!metadata.return_labels.is_empty()).then_some(metadata.return_labels.as_slice())
    }

    /// Retain lexical callback substitutions for a returned function value.
    pub(super) fn record_callable_return(
        &mut self,
        expected: &[crate::type_system::types::CoreType],
        values: &[crate::ast::LabeledValue],
    ) {
        let forwarded = values.len() == 1 && expected.len() > 1;
        for (position, ty) in expected.iter().enumerate() {
            if Self::carries_callable(ty) {
                if let Some(value) = values.get(if forwarded { 0 } else { position }) {
                    self.record_output_return(&value.value, position, forwarded);
                }
            }
        }
    }

    /// Start return-shape tracking for a function or lambda body.
    pub(super) fn begin_return_context(
        &mut self,
        declared_labels: Option<&[String]>,
        results: &[crate::type_system::types::CoreType],
    ) {
        let mode = declared_labels.map_or(ReturnLabelMode::Unknown, |labels| {
            if labels.is_empty() {
                ReturnLabelMode::Unknown
            } else {
                ReturnLabelMode::Labeled(labels.to_vec())
            }
        });
        self.context.return_contexts.push((mode, results.to_vec()));
    }

    /// Finish return-shape tracking for a function or lambda body.
    pub(super) fn end_return_context(&mut self) {
        self.record_writebacks();
        let popped = self.context.return_contexts.pop();
        debug_assert!(
            popped.is_some(),
            "return label mode stack underflow when exiting return context"
        );
    }

    /// Validate the current return statement label shape against active function context.
    pub(super) fn ensure_return_label_mode(
        &mut self,
        labels: &[String],
        span: Span,
    ) -> Result<(), TypeError> {
        let Some(&mut (ref mut mode, _)) = self.context.return_contexts.last_mut() else {
            return Ok(());
        };

        if labels.is_empty() {
            match *mode {
                ReturnLabelMode::Unknown => {
                    *mode = ReturnLabelMode::Unlabeled;
                    Ok(())
                }
                ReturnLabelMode::Unlabeled => Ok(()),
                ReturnLabelMode::Labeled(ref expected_labels) => {
                    Err(TypeError::ReturnLabelMismatch {
                        expected: Self::render_return_labels(expected_labels.as_slice()),
                        found: "unlabeled return".to_owned(),
                        span: TypeError::span_from_span(span),
                    })
                }
            }
        } else {
            let mut seen = BTreeSet::new();
            for label in labels {
                if !seen.insert(label.clone()) {
                    return Err(TypeError::ReturnLabelMismatch {
                        expected: "unique labels".to_owned(),
                        found: format!("duplicate label '{label}'"),
                        span: TypeError::span_from_span(span),
                    });
                }
            }

            match *mode {
                ReturnLabelMode::Unknown => {
                    *mode = ReturnLabelMode::Labeled(labels.to_vec());
                    Ok(())
                }
                ReturnLabelMode::Unlabeled => Err(TypeError::ReturnLabelMismatch {
                    expected: "unlabeled return".to_owned(),
                    found: Self::render_return_labels(labels),
                    span: TypeError::span_from_span(span),
                }),
                ReturnLabelMode::Labeled(ref expected_labels) => {
                    if expected_labels.as_slice() == labels {
                        Ok(())
                    } else {
                        Err(TypeError::ReturnLabelMismatch {
                            expected: Self::render_return_labels(expected_labels.as_slice()),
                            found: Self::render_return_labels(labels),
                            span: TypeError::span_from_span(span),
                        })
                    }
                }
            }
        }
    }

    /// Render ordered return labels for diagnostics.
    fn render_return_labels(labels: &[String]) -> String {
        if labels.is_empty() {
            return "unlabeled return".to_owned();
        }

        let mut rendered = String::new();
        for (index, label) in labels.iter().enumerate() {
            if index > 0 {
                rendered.push_str(", ");
            }
            rendered.push_str(label);
        }
        rendered
    }
}
