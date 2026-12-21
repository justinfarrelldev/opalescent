#![allow(
    clippy::arithmetic_side_effects,
    clippy::missing_docs_in_private_items,
    clippy::option_if_let_else,
    clippy::pattern_type_mismatch,
    clippy::too_many_lines,
    clippy::unused_self,
    reason = "statement typing keeps multi-return destructure validation and return pass-through checks localized during blocker cleanup"
)]
//! Statement type checking for the Opalescent type system

extern crate alloc;

mod expression;
use super::control_flow::{GuardBindingInfo, GuardCheckRequest, GuardUsage};
use super::helpers::{
    coerce_literal_to_expected, ensure_boolean_type, ensure_integer_type, invalid_operation_error,
    is_integer_type, type_mismatch_error,
};
use crate::ast::{AstNode, Expr, LabeledValue, LetBinding, LiteralValue, Stmt, Type};
use crate::token::Span;
use crate::type_system::checker::{FallibleExpressionContext, TypeChecker};
use crate::type_system::constraints::TypeConstraint;
use crate::type_system::errors::{TypeError, Warning};
use crate::type_system::symbol_table::{SymbolInfo, SymbolType, Visibility};
use crate::type_system::types::CoreType;
use alloc::{format, string::String, vec::Vec};

impl TypeChecker {
    /// Type check a slice of statements while propagating the expected return
    /// type for the enclosing function or lambda.
    pub(super) fn type_check_statements(
        &mut self,
        statements: &[Stmt],
        expected_return: Option<&[CoreType]>,
    ) -> Result<(), TypeError> {
        let mut terminator_seen = false;
        let mut unreachable_warning_emitted = false;
        let mut remaining = statements.iter();
        while let Some(statement) = remaining.next() {
            self.check_affine_aggregate_statement_before(statement)?;
            if terminator_seen && !unreachable_warning_emitted {
                self.push_warning(Warning::UnreachableCode {
                    span: TypeError::span_from_span(statement.span()),
                    suppression_annotation: None,
                });
                unreachable_warning_emitted = true;
            }
            self.check_sequence_item(statement, &mut remaining, expected_return)?;
            self.update_affine_aggregate_statement_after(statement)?;

            if matches!(
                statement,
                &Stmt::Return { .. }
                    | &Stmt::Break { .. }
                    | &Stmt::Continue { .. }
                    | &Stmt::PropagateGuardError { .. }
            ) {
                terminator_seen = true;
            }
        }
        self.finish_affine_aggregate_statement_sequence()
    }

    /// Check a statement in its enclosing return context.
    #[expect(
        clippy::too_many_lines,
        reason = "exhaustive statement-typechecking dispatch across all Stmt variants"
    )]
    pub(crate) fn type_check_stmt_with_return(
        &mut self,
        stmt: &Stmt,
        expected_return: Option<&[CoreType]>,
    ) -> Result<(), TypeError> {
        if matches!(stmt, Stmt::Return { .. }) {
            self.note_progress();
        } else if matches!(stmt, Stmt::Break { .. }) {
            self.context.operations.break_seen = true;
        }
        match *stmt {
            Stmt::Testing {
                ref statement,
                span,
                ..
            } => self.type_check_native_statement(statement, span),
            Stmt::Let {
                ref binding,
                ref initializer,
                ..
            } => self.type_check_let_statement(binding, initializer.as_ref()),
            Stmt::LetDestructure {
                ref bindings,
                ref initializer,
                span,
                ..
            } => self.type_check_let_destructure(bindings.as_slice(), initializer, span),
            Stmt::Assignment {
                ref target,
                ref value,
                span,
                ..
            } => self.type_check_assignment(target, value, span),
            Stmt::Return {
                ref values, span, ..
            } => self
                .type_check_return(values.as_slice(), expected_return, span)
                .map(|()| self.record_writebacks()),
            Stmt::Defer { ref expr, .. } => self.type_check_defer(expr),
            Stmt::Expression { ref expr, .. } => {
                self.type_check_expression_statement(expr, expected_return)
            }
            Stmt::Block { ref statements, .. } => self.within_new_scope(|checker| {
                checker.type_check_statements(statements, expected_return)
            }),
            Stmt::If {
                ref condition,
                ref then_branch,
                ref else_branch,
                ..
            } => {
                let condition_type = self.type_check_expr(condition)?;
                ensure_boolean_type(&condition_type, condition.span(), "if condition")?;
                let incoming = self.binding_state();
                self.within_new_scope(|checker| {
                    checker.apply_true_branch_type_narrowing(condition);
                    checker.type_check_stmt_with_return(then_branch.as_ref(), expected_return)
                })?;
                let taken = self.swap_bindings(incoming);
                if let Some(else_branch_stmt) = else_branch.as_deref() {
                    self.within_new_scope(|checker| {
                        checker.type_check_stmt_with_return(else_branch_stmt, expected_return)
                    })?;
                }
                let exits = else_branch.as_deref().is_some_and(Self::branch_exits);
                self.merge_continuing_bindings(taken, Self::branch_exits(then_branch), exits);
                Ok(())
            }
            Stmt::For {
                ref variable,
                ref iterable,
                ref body,
                span,
                ..
            } => {
                let iterable_type = self.type_check_expr(iterable)?;
                self.forget_rc_origins_at_backedge();
                if let Some(element_core) = self.iterable_element_type_for(&iterable_type) {
                    self.within_new_scope(move |checker| {
                        checker.clear_binding_ownership(variable);
                        checker.record_projected_binding(span, iterable, None, &element_core);
                        checker.symbol_table.register(SymbolInfo {
                            name: variable.clone(),
                            symbol_type: SymbolType::Variable,
                            core_type: element_core,
                            visibility: Visibility::Private,
                            source_location: span,
                            is_let_binding: false,
                            is_mutable: false,
                            read_count: 0,
                            is_pure: false,
                        });
                        checker.check_loop_progress(body, expected_return, None, None)
                    })
                } else {
                    Err(invalid_operation_error(
                        "for loop iteration",
                        &iterable_type,
                        span,
                    ))
                }
            }
            Stmt::While {
                ref condition,
                ref body,
                ..
            } => {
                self.forget_rc_origins_at_backedge();
                let unbounded = matches!(
                    *condition,
                    Expr::Literal {
                        value: LiteralValue::Boolean(true),
                        ..
                    }
                );
                self.check_loop_progress(
                    body,
                    expected_return,
                    unbounded.then_some(stmt.span()),
                    Some(condition),
                )
            }
            Stmt::Guard {
                ref expression,
                ref success_binding,
                ref success_binding_type,
                success_binding_is_mutable,
                ref success_bindings,
                ref error_binding,
                ref else_body,
                span,
                ..
            } => {
                let uses_multi_bindings = success_bindings.len() > 1
                    || success_bindings
                        .first()
                        .is_some_and(|binding| binding.returned_label.is_some());
                if uses_multi_bindings {
                    self.type_check_guard_destructure_statement(
                        expression.as_ref(),
                        success_bindings.as_slice(),
                        error_binding.as_str(),
                        else_body.as_ref(),
                        expected_return,
                    )?;
                    return Ok(());
                }

                let fallback_binding = success_bindings.first();
                let binding_info = GuardBindingInfo {
                    name: success_binding
                        .as_deref()
                        .or_else(|| fallback_binding.map(|binding| binding.name.as_str()))
                        .unwrap_or("_"),
                    annotation: success_binding_type.as_ref().or_else(|| {
                        fallback_binding.and_then(|binding| binding.type_annotation.as_ref())
                    }),
                    is_mutable: success_binding_is_mutable
                        || fallback_binding.is_some_and(|binding| binding.is_mutable),
                    span: fallback_binding.map_or(span, |binding| binding.span),
                };
                self.type_check_guard_expr(GuardCheckRequest {
                    expr: expression.as_ref(),
                    binding: &binding_info,
                    error_binding: Some(error_binding.as_str()),
                    else_branch: else_body.as_ref(),
                    usage: GuardUsage::Statement,
                    expected_return,
                })?;
                Ok(())
            }
            Stmt::Loop { ref body, .. } => self.within_new_scope(|checker| {
                checker.forget_rc_origins_at_backedge();
                checker.context.loop_break_type_stack.push(None);
                let result =
                    checker.check_loop_progress(body, expected_return, Some(stmt.span()), None);
                checker.context.loop_break_type_stack.pop();
                result
            }),
            Stmt::Break {
                ref values, span, ..
            } => {
                let mut current_types = alloc::vec::Vec::new();
                for (index, value) in values.iter().enumerate() {
                    let value_type = self.type_check_expr(&value.value)?;
                    self.require_tagged_value(&value.value, "break with a tagged payload from")?;
                    self.check_value_escape_in(&value.value, &value_type, "escape through break")?;
                    self.record_break_result(index, &value.value);
                    current_types.push(value_type);
                }
                self.note_jump(true);
                let existing_break_types =
                    self.context.loop_break_type_stack.last().cloned().flatten();

                if let Some(expected_types) = existing_break_types {
                    if expected_types.len() != current_types.len() {
                        return Err(TypeError::ArityMismatch {
                            expected: expected_types.len(),
                            found: current_types.len(),
                            span: TypeError::span_from_span(span),
                        });
                    }

                    for (expected_type, found_type) in
                        expected_types.iter().zip(current_types.iter())
                    {
                        if !self.types_compatible(expected_type, found_type) {
                            return Err(type_mismatch_error(expected_type, None, found_type, span));
                        }
                    }
                } else if let Some(loop_break_types) = self.context.loop_break_type_stack.last_mut()
                {
                    *loop_break_types = Some(current_types);
                }

                Ok(())
            }
            Stmt::Continue { ref values, .. } => {
                self.note_jump(false);
                for value in values {
                    let value_type = self.type_check_expr(&value.value)?;
                    self.check_value_escape_in(
                        &value.value,
                        &value_type,
                        "escape through continue",
                    )?;
                }
                Ok(())
            }
            Stmt::PropagateGuardError { .. } => {
                self.type_check_guard_error_clause_statement(stmt, expected_return, false)
            }
            Stmt::Using { .. } => self.type_check_using_statement(stmt, expected_return),
            Stmt::Comment { .. } => Ok(()),
        }
    }

    /// Validate a `let` statement and register its binding in the current scope.
    pub(super) fn type_check_let_statement(
        &mut self,
        binding: &LetBinding,
        initializer: Option<&Expr>,
    ) -> Result<(), TypeError> {
        let annotated_type = binding
            .type_annotation
            .as_ref()
            .map(|annotation| match self.native_annotation_type(annotation) {
                Ok(core_type) => Ok(core_type),
                Err(TypeError::TypeNotFound { type_name, .. }) => Ok(CoreType::Generic {
                    name: type_name,
                    type_args: Vec::new(),
                }),
                Err(other) => Err(other),
            })
            .transpose()?;

        let initializer_info = match initializer {
            Some(expr) => Some((self.type_check_expr(expr)?, expr)),
            None => None,
        };

        let final_type = match (annotated_type, initializer_info) {
            (Some(expected), Some((actual, expr))) => {
                let reconciled = if let &Expr::If {
                    ref condition,
                    ref then_branch,
                    ref else_branch,
                    span,
                    ..
                } = expr
                {
                    self.type_check_if_expr(
                        condition.as_ref(),
                        then_branch.as_ref(),
                        else_branch.as_deref(),
                        span,
                        Some(&expected),
                    )?
                } else {
                    actual
                };

                let reconciled =
                    if crate::type_system::async_types::specialize_print(&reconciled, &expected) {
                        expected.clone()
                    } else if self.types_compatible(&expected, &reconciled)
                        || matches!(reconciled, CoreType::Variable(_))
                        || matches!(&expected, &CoreType::Variable(_))
                    {
                        reconciled
                    } else if let Some(adjusted) =
                        coerce_literal_to_expected(&expected, expr, &reconciled)
                    {
                        adjusted
                    } else {
                        return Err(type_mismatch_error(
                            &expected,
                            binding.type_annotation.as_ref().map(Type::span),
                            &reconciled,
                            expr.span(),
                        ));
                    };
                let annotation_span = binding.type_annotation.as_ref().map(Type::span);
                self.add_constraint(TypeConstraint::equality(
                    expected.clone(),
                    reconciled,
                    annotation_span,
                    Some(expr.span()),
                ));
                expected
            }
            (Some(expected), None) => expected,
            (None, Some((actual, _))) => actual,
            (None, None) => {
                return Err(TypeError::ConstraintSolvingFailed {
                    reason: format!(
                        "Cannot infer type for binding '{}' without annotation or initializer",
                        binding.name
                    ),
                    span: TypeError::span_from_span(binding.span),
                });
            }
        };

        if let Some(expr) = initializer {
            self.check_value_escape(expr, &final_type, "escape through a let binding", true)?;
            self.bind_error_identity(binding, expr);
            let operation = crate::type_system::async_types::outcome(&final_type).is_some();
            if Self::carries_callable(&final_type) {
                self.record_output_alias(binding, expr);
            }
            if crate::type_system::async_types::is_async_callable(&final_type) || operation {
                self.bind_labels(binding.span, expr, operation);
            }
        }

        let symbol_type = if binding.is_mutable {
            SymbolType::Variable
        } else {
            SymbolType::Constant
        };

        self.clear_binding_ownership(binding.name.as_str());
        if let Some(Expr::Lambda { params, .. }) = initializer {
            self.register_function_borrow_kinds_for_symbol(binding.name.clone(), params.as_slice());
        }
        self.register_owner_binding_if_affine(binding.name.clone(), &final_type, binding.span);
        self.record_rc_origin(binding, &final_type, initializer);
        self.symbol_table.register(SymbolInfo {
            name: binding.name.clone(),
            symbol_type,
            core_type: final_type,
            visibility: Visibility::Private,
            source_location: binding.span,
            is_let_binding: true,
            is_mutable: binding.is_mutable,
            read_count: 0,
            is_pure: false,
        });

        Ok(())
    }

    /// Type-check a destructuring let binding, verifying each binding against the loop break values.
    fn type_check_let_destructure(
        &mut self,
        bindings: &[LetBinding],
        initializer: &Expr,
        span: Span,
    ) -> Result<(), TypeError> {
        if bindings.is_empty() {
            return Err(TypeError::ConstraintSolvingFailed {
                reason: "destructuring let requires at least one binding".to_owned(),
                span: TypeError::span_from_span(span),
            });
        }

        if let Expr::Loop { ref body, .. } = *initializer {
            self.forget_rc_origins_at_backedge();
            self.context.loop_break_type_stack.push(None);
            let result = self.check_loop_progress(body, None, Some(initializer.span()), None);
            let return_types = result.and_then(|()| self.infer_loop_break_types(body, span));
            self.context.loop_break_type_stack.pop();
            let return_types = return_types?;
            self.validate_destructure_bindings(
                bindings,
                return_types.as_slice(),
                bindings
                    .iter()
                    .map(|binding| {
                        binding
                            .returned_label
                            .clone()
                            .unwrap_or_else(|| binding.name.clone())
                    })
                    .collect::<Vec<_>>()
                    .as_slice(),
                initializer.span(),
            )?;
            return self.register_destructure_bindings(bindings, &return_types, initializer);
        }

        if let Expr::Unary {
            operator: crate::ast::UnaryOp::Await,
            operand,
            ..
        } = initializer
        {
            let resolved = self.bare_await(operand, initializer.span())?;
            self.validate_destructure_bindings(
                bindings,
                &resolved.return_types,
                &resolved.return_labels,
                initializer.span(),
            )?;
            return self.register_destructure_bindings(
                bindings,
                &resolved.return_types,
                initializer,
            );
        }

        if let Expr::Propagate { ref call, .. } = *initializer {
            let resolved = self.classify_fallible_call_shape(
                call.as_ref(),
                FallibleExpressionContext::Propagate,
            )?;
            self.ensure_propagate_error_types_allowed(
                call.as_ref(),
                resolved.error_types.as_slice(),
                initializer.span(),
            )?;
            self.validate_destructure_bindings(
                bindings,
                resolved.success_types.as_slice(),
                resolved.return_labels.as_slice(),
                initializer.span(),
            )?;
            return self.register_destructure_bindings(
                bindings,
                &resolved.success_types,
                initializer,
            );
        }

        if let Expr::Call {
            ref callee,
            ref generic_args,
            ref args,
            ..
        } = *initializer
        {
            let resolved = self.resolve_call_type(
                callee.as_ref(),
                generic_args.as_deref(),
                args.as_slice(),
                span,
            )?;
            self.validate_destructure_bindings(
                bindings,
                resolved.return_types.as_slice(),
                resolved.return_labels.as_slice(),
                initializer.span(),
            )?;
            return self.register_destructure_bindings(
                bindings,
                &resolved.return_types,
                initializer,
            );
        }

        Err(TypeError::InvalidOperation {
            operation: "destructuring let initializer must be loop expression, propagate call, or multi-return call"
                .to_owned(),
            type_name: format!("{}", self.type_check_expr(initializer)?),
            span: TypeError::span_from_span(initializer.span()),
        })
    }

    pub(super) fn validate_destructure_bindings(
        &self,
        bindings: &[LetBinding],
        value_types: &[CoreType],
        returned_labels: &[String],
        span: Span,
    ) -> Result<(), TypeError> {
        if value_types.len() != bindings.len() {
            return Err(TypeError::ArityMismatch {
                expected: bindings.len(),
                found: value_types.len(),
                span: TypeError::span_from_span(span),
            });
        }

        for (index, binding) in bindings.iter().enumerate() {
            let expected_label = returned_labels
                .get(index)
                .map_or(binding.name.as_str(), String::as_str);
            let actual_label = binding
                .returned_label
                .as_deref()
                .unwrap_or(binding.name.as_str());
            if actual_label != expected_label {
                let reason = if binding.returned_label.is_some() {
                    format!(
                        "explicit destructure labels verify intent and do not reorder returned values: expected label '{expected_label}' at position {}, found '{actual_label}'",
                        index + 1,
                    )
                } else {
                    format!(
                        "destructure binding names must exactly match returned labels in order: expected label '{expected_label}' at position {}, found '{actual_label}'",
                        index + 1,
                    )
                };
                return Err(TypeError::ReturnLabelMismatch {
                    expected: reason,
                    found: actual_label.to_owned(),
                    span: TypeError::span_from_span(binding.span()),
                });
            }
        }

        Ok(())
    }

    pub(super) fn register_destructure_bindings(
        &mut self,
        bindings: &[LetBinding],
        value_types: &[CoreType],
        initializer: &Expr,
    ) -> Result<(), TypeError> {
        let initializer_span = initializer.span();
        for (index, (binding, value_type)) in bindings.iter().zip(value_types.iter()).enumerate() {
            self.record_projected_binding(binding.span, initializer, Some(index), value_type);
            if let Some(annotation) = binding.type_annotation.as_ref() {
                let annotated = self.native_annotation_type(annotation)?;
                if !self.types_compatible(&annotated, value_type) {
                    return Err(type_mismatch_error(
                        &annotated,
                        Some(annotation.span()),
                        value_type,
                        initializer_span,
                    ));
                }
            }

            let symbol_type = if binding.is_mutable {
                SymbolType::Variable
            } else {
                SymbolType::Constant
            };

            self.clear_binding_ownership(binding.name.as_str());
            self.register_owner_binding_if_affine(binding.name.clone(), value_type, binding.span);
            if let Some(observation) = super::operation_flow::Observation::of(value_type) {
                self.context
                    .operations
                    .destructured
                    .insert(binding.span.start.offset, observation);
            }
            self.symbol_table.register(SymbolInfo {
                name: binding.name.clone(),
                symbol_type,
                core_type: value_type.clone(),
                visibility: Visibility::Private,
                source_location: binding.span,
                is_let_binding: true,
                is_mutable: binding.is_mutable,
                read_count: 0,
                is_pure: false,
            });
        }

        Ok(())
    }

    /// Infer the break value types from a loop statement body.
    fn infer_loop_break_types(
        &mut self,
        stmt: &Stmt,
        span: Span,
    ) -> Result<alloc::vec::Vec<CoreType>, TypeError> {
        if let Some(active_loop_break_types) = self.context.loop_break_type_stack.last() {
            return active_loop_break_types
                .clone()
                .ok_or_else(|| TypeError::InvalidOperation {
                    operation: "loop expression used in destructuring must break with values"
                        .to_owned(),
                    type_name: "loop".to_owned(),
                    span: TypeError::span_from_span(span),
                });
        }

        let mut found_break_types: Option<alloc::vec::Vec<CoreType>> = None;
        let mut stack = alloc::vec::Vec::from([stmt]);
        while let Some(current) = stack.pop() {
            match current {
                Stmt::Break { values, .. } => {
                    let mut current_types = alloc::vec::Vec::new();
                    for value in values {
                        let value_type = self.type_check_expr(&value.value)?;
                        self.check_value_escape(
                            &value.value,
                            &value_type,
                            "escape through break",
                            false,
                        )?;
                        current_types.push(value_type);
                    }

                    if let Some(existing) = found_break_types.as_ref() {
                        if existing.len() != current_types.len() {
                            return Err(TypeError::ArityMismatch {
                                expected: existing.len(),
                                found: current_types.len(),
                                span: TypeError::span_from_span(span),
                            });
                        }

                        for (expected, found) in existing.iter().zip(current_types.iter()) {
                            if !self.types_compatible(expected, found) {
                                return Err(type_mismatch_error(expected, None, found, span));
                            }
                        }
                    } else {
                        found_break_types = Some(current_types);
                    }
                }
                Stmt::Block { statements, .. } => {
                    for statement in statements.iter().rev() {
                        stack.push(statement);
                    }
                }
                Stmt::If {
                    then_branch,
                    else_branch,
                    ..
                } => {
                    if let Some(else_stmt) = else_branch.as_deref() {
                        stack.push(else_stmt);
                    }
                    stack.push(then_branch.as_ref());
                }
                Stmt::For { body, .. } | Stmt::While { body, .. } | Stmt::Using { body, .. } => {
                    stack.push(body.as_ref());
                }
                Stmt::Guard { else_body, .. } => {
                    stack.push(else_body.as_ref());
                }
                Stmt::PropagateGuardError { .. }
                | Stmt::Testing { .. }
                | Stmt::Loop { .. }
                | Stmt::Let { .. }
                | Stmt::LetDestructure { .. }
                | Stmt::Assignment { .. }
                | Stmt::Return { .. }
                | Stmt::Defer { .. }
                | Stmt::Expression { .. }
                | Stmt::Continue { .. }
                | Stmt::Comment { .. } => {}
            }
        }

        found_break_types.ok_or_else(|| TypeError::InvalidOperation {
            operation: "loop expression used in destructuring must break with values".to_owned(),
            type_name: "loop".to_owned(),
            span: TypeError::span_from_span(span),
        })
    }

    /// Ensure an assignment statement has a valid target and a value that is
    /// type compatible with that target.
    fn type_check_assignment(
        &mut self,
        target: &Expr,
        value: &Expr,
        span: Span,
    ) -> Result<(), TypeError> {
        self.validate_native_world_mutation(target)?;
        if let Expr::Identifier {
            ref name,
            span: target_span,
            ..
        } = *target
        {
            if let Some(symbol) = self.symbol_table().lookup(name) {
                if !symbol.is_mutable {
                    return Err(TypeError::ImmutableAssignment {
                        name: name.clone(),
                        assignment_span: TypeError::span_from_span(target_span),
                        declaration_span: Some(TypeError::span_from_span(symbol.source_location)),
                    });
                }
            }
        }

        let target_type = self.type_check_assignment_target(target)?;
        if self.core_type_contains_affine_resource(&target_type) {
            return Err(TypeError::ConstraintSolvingFailed {
                reason: "affine resource owners cannot be reassigned".to_owned(),
                span: TypeError::span_from_span(target.span()),
            });
        }
        let value_type = self.type_check_expr(value)?;
        self.check_value_escape_in(value, &value_type, "escape through assignment")?;
        let reconciled_value_type =
            if crate::type_system::async_types::specialize_print(&value_type, &target_type) {
                target_type.clone()
            } else if self.types_compatible(&target_type, &value_type) {
                value_type
            } else if let Some(adjusted) =
                coerce_literal_to_expected(&target_type, value, &value_type)
            {
                adjusted
            } else {
                return Err(type_mismatch_error(
                    &target_type,
                    Some(target.span()),
                    &value_type,
                    value.span(),
                ));
            };
        let validity = match *target {
            Expr::Identifier { .. } | Expr::Member { .. } | Expr::Index { .. } => Ok(()),
            _ => Err(invalid_operation_error(
                "assignment target",
                &target_type,
                span,
            )),
        };

        if validity.is_ok() {
            if Self::carries_callable(&target_type) {
                self.record_output_assignment(target, value);
                self.assign_labels(target, value);
            }
            self.forget_rc_origin(target);
            self.add_constraint(TypeConstraint::equality(
                target_type,
                reconciled_value_type,
                Some(target.span()),
                Some(value.span()),
            ));
        }

        validity
    }

    fn type_check_assignment_target(&mut self, target: &Expr) -> Result<CoreType, TypeError> {
        match *target {
            Expr::Identifier {
                ref name,
                span: identifier_span,
                ..
            } => self
                .symbol_table()
                .lookup(name)
                .map(|symbol| symbol.core_type.clone())
                .ok_or_else(|| TypeError::SymbolNotFound {
                    name: name.clone(),
                    suggestion: None,
                    span: TypeError::span_from_span(identifier_span),
                }),
            Expr::Index {
                ref object,
                ref index,
                span,
                ..
            } => {
                let object_type = self.type_check_assignment_target(object)?;
                let index_type = self.type_check_expr(index)?;
                ensure_integer_type(&index_type, index.span(), "indexing")?;
                match object_type {
                    CoreType::Array(element_type) => Ok(*element_type),
                    CoreType::String => Ok(CoreType::String),
                    other => Err(invalid_operation_error("index assignment", &other, span)),
                }
            }
            _ => self.type_check_expr(target),
        }
    }

    /// Validate the arity and types of a return statement.
    fn type_check_return(
        &mut self,
        values: &[LabeledValue],
        expected_return: Option<&[CoreType]>,
        span: Span,
    ) -> Result<(), TypeError> {
        let expected = expected_return.ok_or_else(|| TypeError::InvalidOperation {
            operation: "return outside of function".to_owned(),
            type_name: "<unknown>".to_owned(),
            span: TypeError::span_from_span(span),
        })?;
        self.record_callable_return(expected, values);
        if let Some(resolved) = self.resolve_return_shape(values, span)? {
            if resolved.return_types.len() != expected.len() {
                return Err(TypeError::ArityMismatch {
                    expected: expected.len(),
                    found: resolved.return_types.len(),
                    span: TypeError::span_from_span(span),
                });
            }

            for (expected_type, value_type) in
                expected.iter().zip(resolved.return_types.into_iter())
            {
                Self::check_await_return(expected_type, &value_type, &values[0].value)?;
                self.check_value_escape_in(&values[0].value, &value_type, "escape through return")?;
                let reconciled_type = if self.types_compatible(expected_type, &value_type)
                    || matches!(value_type, CoreType::Variable(_))
                    || matches!(expected_type, &CoreType::Variable(_))
                {
                    value_type
                } else if is_integer_type(expected_type) && is_integer_type(&value_type) {
                    expected_type.clone()
                } else {
                    return Err(type_mismatch_error(
                        expected_type,
                        None,
                        &value_type,
                        values[0].value.span(),
                    ));
                };

                self.add_constraint(TypeConstraint::equality(
                    expected_type.clone(),
                    reconciled_type,
                    None,
                    Some(values[0].value.span()),
                ));
            }

            return Ok(());
        }

        let legacy_handler = self.context.guard_else_depth > 0 && !self.context.is_async;
        if values.is_empty() {
            if expected.len() == 1 && (matches!(expected[0], CoreType::Unit) || legacy_handler) {
                return Ok(());
            }

            return Err(TypeError::ArityMismatch {
                expected: expected.len(),
                found: 0,
                span: TypeError::span_from_span(span),
            });
        }

        if values.len() != expected.len() {
            return Err(TypeError::ArityMismatch {
                expected: expected.len(),
                found: values.len(),
                span: TypeError::span_from_span(span),
            });
        }

        for (index, value) in values.iter().enumerate() {
            let expected_type = &expected[index];

            if legacy_handler
                && matches!(
                    value.value,
                    Expr::Literal {
                        value: LiteralValue::Void,
                        ..
                    }
                )
            {
                continue;
            }

            let value_type = if let &Expr::If {
                ref condition,
                ref then_branch,
                ref else_branch,
                span: if_span,
                ..
            } = &value.value
            {
                self.type_check_if_expr(
                    condition.as_ref(),
                    then_branch.as_ref(),
                    else_branch.as_deref(),
                    if_span,
                    Some(expected_type),
                )?
            } else {
                self.type_check_expr(&value.value)?
            };
            Self::check_await_return(expected_type, &value_type, &value.value)?;
            self.check_value_escape_in(&value.value, &value_type, "escape through return")?;
            let reconciled_type = if self.types_compatible(expected_type, &value_type)
                || matches!(value_type, CoreType::Variable(_))
                || matches!(expected_type, &CoreType::Variable(_))
            {
                value_type
            } else if let Some(adjusted) =
                coerce_literal_to_expected(expected_type, &value.value, &value_type)
            {
                adjusted
            } else if is_integer_type(expected_type) && is_integer_type(&value_type) {
                expected_type.clone()
            } else {
                return Err(type_mismatch_error(
                    expected_type,
                    None,
                    &value_type,
                    value.value.span(),
                ));
            };

            self.add_constraint(TypeConstraint::equality(
                expected_type.clone(),
                reconciled_type,
                None,
                Some(value.value.span()),
            ));
        }

        Ok(())
    }

    /// Type check a statement and update the symbol table as needed.
    ///
    /// # Errors
    /// Returns `TypeError` variants when statement typing fails.
    pub fn type_check_stmt(&mut self, stmt: &Stmt) -> Result<(), TypeError> {
        self.type_check_stmt_with_return(stmt, None)
    }
}
