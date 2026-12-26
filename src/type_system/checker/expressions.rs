#![allow(
    clippy::pattern_type_mismatch,
    reason = "expression matcher patterns intentionally work on borrowed AST nodes"
)]
//! Expression type checking for the Opalescent type system
extern crate alloc;

use super::control_flow::{GuardBindingInfo, GuardCheckRequest, GuardUsage};
use super::helpers::{
    binary_operation_name, coerce_literal_to_expected, constant_integer_overflow_warning,
    ensure_boolean_type, ensure_integer_type, ensure_numeric_type, ensure_same_type,
    invalid_operation_error, is_integer_type, is_string_type, literal_to_core_type,
    type_mismatch_error, unary_operation_name, validate_constant_shift_bounds,
    zero_divisor_operation_name,
};
use crate::ast::{
    AstNode, BinaryOp, ConstructorField, Expr, LambdaBody, Parameter, Type, TypeParameter, UnaryOp,
};
use crate::errors::suggestions::{SUGGESTION_DISTANCE_THRESHOLD, closest_identifier_suggestion};
use crate::token::Span;
use crate::type_system::arithmetic::{
    ArithmeticMode, fold_integer_binary_expr, mode_for_binary_operator, mode_for_intrinsic_member,
};
use crate::type_system::checker::TypeChecker;
use crate::type_system::constraints::TypeConstraint;
use crate::type_system::errors::TypeError;
use crate::type_system::substitution::Substitution;
use crate::type_system::symbol_table::{SymbolInfo, SymbolType, Visibility};
use crate::type_system::types::CoreType;
use alloc::{format, string::String, vec::Vec};

impl TypeChecker {
    /// Resolve a generic ADT field type against concrete owner type arguments.
    pub(super) fn resolve_generic_adt_field_type(
        &self,
        owner_name: &str,
        owner_type_args: &[CoreType],
        field_type: &CoreType,
    ) -> CoreType {
        let Some(generic_params) = self.adt_generic_params_for(owner_name) else {
            return field_type.clone();
        };
        if generic_params.len() != owner_type_args.len() {
            return field_type.clone();
        }

        let mut substitution = Substitution::empty();
        for (generic_param, type_arg) in generic_params.iter().zip(owner_type_args.iter()) {
            substitution = Substitution::single(generic_param.type_var.id, type_arg.clone())
                .compose(&substitution);
        }
        substitution.apply(field_type)
    }

    /// Resolve lambda signatures through the same nominal/generic mapping used
    /// for ordinary function declarations, avoiding divergent alias semantics.
    fn ast_type_to_core_type_with_lambda_generics(
        &self,
        ast_type: &Type,
        generic_bindings: &[(alloc::string::String, CoreType)],
    ) -> Result<CoreType, TypeError> {
        self.ast_type_to_core_type_with_generics(ast_type, generic_bindings)
    }

    /// Type check an expression and return its [`CoreType`]
    ///
    /// # Errors
    /// Returns `TypeError` variants when expression typing fails.
    pub fn type_check_expr(&mut self, expr: &Expr) -> Result<CoreType, TypeError> {
        let ty = self.check_expression_kind(expr)?;
        self.record_expression_result(expr, ty)
    }

    /// Channel factories and replies need target-specific packet adapters.
    /// They have no ordinary function address, even under an import alias.
    pub(super) fn check_direct_callee(&mut self, expr: &Expr) -> Result<CoreType, TypeError> {
        let expr = expr.direct_callee();
        if let Some(stop) = self.direct_stop(expr)? {
            return Ok(stop);
        }
        if let Some(clone) = self.direct_sender_clone(expr)? {
            return self.record_expression_result(expr, clone);
        }
        let ty = self.check_expression_kind(expr)?;
        if crate::type_system::async_types::channels::intrinsic(&ty) {
            return Ok(ty);
        }
        self.record_expression_result(expr, ty)
    }

    /// Contextually checked returns and ordinary expressions must publish
    /// the same affine obligation and the same layout for lowering.
    pub(super) fn record_expression_result(
        &mut self,
        expr: &Expr,
        ty: CoreType,
    ) -> Result<CoreType, TypeError> {
        if crate::type_system::async_types::channels::intrinsic(&ty) {
            return Err(super::async_effects::invalid(
                expr.span(),
                "channel intrinsics must be called directly",
            ));
        }
        if crate::type_system::async_types::Consumer::from_type(&ty).is_some() {
            return Err(super::async_effects::invalid(
                expr.span(),
                "operation consumers must be called directly",
            ));
        }
        if matches!(expr, Expr::Constructor { .. })
            && matches!(&ty, CoreType::Generic { name, .. } if name == "Pair")
        {
            self.context.batch_layouts.record(expr, ty.clone());
        }
        if let Some(observation) = self.observation(&ty) {
            if matches!(expr, Expr::If { .. }) {
                self.context.batch_layouts.record(expr, ty.clone());
            }
            self.context
                .operations
                .producers
                .insert(expr.node_id().0, observation);
        }
        Ok(ty)
    }

    /// Infer a single node; execution-order obligations are checked after typing.
    #[expect(
        clippy::too_many_lines,
        reason = "Central expression dispatcher intentionally enumerates all expression variants"
    )]
    fn check_expression_kind(&mut self, expr: &Expr) -> Result<CoreType, TypeError> {
        match *expr {
            Expr::Literal { ref value, .. } => Ok(literal_to_core_type(value)),
            Expr::Identifier { ref name, span, .. } => self.resolve_identifier(name, span),
            Expr::Parenthesized { ref expr, .. } => self.type_check_expr(expr),
            Expr::If {
                ref condition,
                ref then_branch,
                ref else_branch,
                span,
                ..
            } => {
                self.type_check_if_expr(condition, then_branch, else_branch.as_deref(), span, None)
            }
            Expr::Binary {
                ref left,
                ref operator,
                ref right,
                span,
                id,
            } => self.type_check_binary_expr(left.as_ref(), operator, right.as_ref(), span, id.0),
            Expr::Unary {
                ref operator,
                ref operand,
                span,
                ..
            } => self.type_check_unary_expr(operator, operand.as_ref(), span),
            Expr::Call {
                ref callee,
                ref generic_args,
                ref args,
                span,
                id,
            } => self.type_check_call_expr(
                callee.as_ref(),
                generic_args.as_deref(),
                args.as_slice(),
                span,
                id.0,
            ),
            Expr::Constructor {
                ref callee,
                ref fields,
                span,
                ..
            } => self.type_check_constructor_expr(callee.as_ref(), fields.as_slice(), span),
            Expr::RecordUpdate {
                ref receiver,
                ref fields,
                span,
                ..
            } => self.type_check_record_update_expr(receiver.as_ref(), fields.as_slice(), span),
            Expr::Index {
                ref object,
                ref index,
                span,
                ..
            } => self.type_check_index_expr(object.as_ref(), index.as_ref(), span),
            Expr::Member {
                ref object,
                ref member,
                span,
                ..
            } => {
                self.require_tagged_value(object, "read a payload field from")?;
                let object_type = self.type_check_expr(object.as_ref())?;
                if let Some(payload) =
                    crate::type_system::async_types::channels::message(&object_type, member)
                {
                    self.context.batch_layouts.record(expr, object_type.clone());
                    return Ok(CoreType::Function {
                        generic_params: Vec::new(),
                        parameters: vec![payload.clone()],
                        return_types: vec![crate::type_system::async_types::channels::send_result()],
                        error_types: Vec::new(),
                    });
                }
                if crate::type_system::async_types::channels::close(&object_type, member) {
                    return Ok(CoreType::Function {
                        generic_params: Vec::new(),
                        parameters: Vec::new(),
                        return_types: vec![CoreType::Unit],
                        error_types: Vec::new(),
                    });
                }
                if let Some(collection_member_type) =
                    self.resolve_collection_member_call(&object_type, member)
                {
                    return Ok(collection_member_type);
                }
                if let CoreType::Generic {
                    ref name,
                    ref type_args,
                } = object_type
                {
                    if let Some(field_type) = self.adt_field_type(name, member) {
                        let resolved_field_type =
                            self.resolve_generic_adt_field_type(name, type_args, field_type);
                        self.add_constraint(TypeConstraint::HasField {
                            owner: CoreType::Generic {
                                name: name.clone(),
                                type_args: type_args.clone(),
                            },
                            field_name: member.clone(),
                            field_type: resolved_field_type.clone(),
                            owner_span: Some(object.span()),
                            field_span: Some(span),
                        });
                        return Ok(resolved_field_type);
                    }
                }
                if let Expr::Identifier {
                    ref name,
                    span: object_span,
                    ..
                } = **object
                {
                    let qualified_member = format!("{name}.{member}");
                    if let Some(symbol) = self.symbol_table().lookup(&qualified_member) {
                        return Ok(symbol.core_type.clone());
                    }

                    let nominal_member = format!("{object_type}.{member}");
                    if let Some(symbol) = self.symbol_table().lookup(&nominal_member) {
                        return Ok(symbol.core_type.clone());
                    }

                    return Err(TypeError::SymbolNotFound {
                        name: qualified_member,
                        suggestion: self.suggest_visible_identifier(name.as_str()),
                        span: TypeError::span_from_span(object_span),
                    });
                }

                let nominal_member = format!("{object_type}.{member}");
                if let Some(symbol) = self.symbol_table().lookup(&nominal_member) {
                    return Ok(symbol.core_type.clone());
                }

                Err(TypeError::SymbolNotFound {
                    name: nominal_member,
                    suggestion: self.suggest_visible_identifier(member.as_str()),
                    span: TypeError::span_from_span(span),
                })
            }
            Expr::BorrowArgument { span, .. } => Err(TypeError::ConstraintSolvingFailed {
                reason: "second-class borrow arguments are valid only as direct call arguments"
                    .to_owned(),
                span: TypeError::span_from_span(span),
            }),
            Expr::Cast {
                ref expr,
                ref target_type,
                span,
                ..
            } => self.type_check_cast_expr(expr.as_ref(), target_type, span),
            Expr::Constrain {
                ref target_type,
                ref value,
                span,
                ..
            } => self.type_check_unhandled_constrain_expr(target_type, value.as_ref(), span),
            Expr::Refinement {
                ref value,
                ref variant,
                ref payload_binding,
                span,
                ..
            } => self.type_check_refinement_expr(
                value.as_ref(),
                variant.as_ref(),
                payload_binding,
                span,
            ),
            Expr::TypeOf { ref expr, .. } => {
                self.type_check_expr(expr.as_ref())?;
                Ok(CoreType::String)
            }
            Expr::StringInterpolation {
                ref parts, span, ..
            } => {
                self.type_check_string_interpolation(parts.as_slice(), span)?;
                Ok(CoreType::String)
            }
            Expr::Array {
                ref elements, span, ..
            } => self.type_check_array_expr(elements.as_slice(), span),
            Expr::Match {
                ref scrutinee,
                ref arms,
                span,
                ..
            } => self.type_check_match_expr(scrutinee, arms.as_slice(), span),
            Expr::Loop { ref body, span, .. } => {
                self.forget_rc_origins_at_backedge();
                self.context.loop_break_type_stack.push(None);
                let result = self.check_loop_progress(body, None, Some(span), None);
                let break_types = self.context.loop_break_type_stack.pop();
                result?;
                match break_types {
                    Some(Some(mut types)) if types.len() == 1 => Ok(types.remove(0)),
                    Some(Some(types)) if types.len() > 1 => Err(TypeError::ArityMismatch {
                        expected: 1,
                        found: types.len(),
                        span: TypeError::span_from_span(span),
                    }),
                    _ => Ok(CoreType::Unit),
                }
            }
            Expr::Lambda {
                ref generic_params,
                ref generic_constraints,
                ref params,
                ref return_types,
                ref error_types,
                ref body,
                ref metadata,
                span,
                ..
            } => self
                .in_callable(
                    metadata.is_async,
                    span,
                    params,
                    super::operation_flow::Body::Lambda(body, span),
                    |checker| {
                        checker
                            .context
                            .output
                            .parameters(span, params, metadata.is_async);
                        checker.check_lambda_captures_no_ref_params(
                            params.as_slice(),
                            body,
                            span,
                        )?;
                        checker.type_check_lambda_expr(
                            params.as_slice(),
                            return_types.as_slice(),
                            Self::metadata_return_labels(metadata),
                            error_types.as_slice(),
                            body,
                            span,
                            generic_params.as_deref(),
                            generic_constraints.as_deref(),
                        )
                    },
                )
                .map(|signature| {
                    crate::type_system::async_types::callable(signature, metadata.is_async)
                }),
            Expr::Guard {
                ref expr,
                ref binding_name,
                ref binding_type,
                is_mutable,
                ref else_branch,
                span,
                ..
            } => {
                let binding_info = GuardBindingInfo {
                    name: binding_name,
                    annotation: binding_type.as_ref(),
                    is_mutable,
                    span,
                };
                self.type_check_guard_expr(GuardCheckRequest {
                    expr,
                    binding: &binding_info,
                    error_binding: None,
                    else_branch,
                    usage: GuardUsage::Expression,
                    expected_return: None,
                })
            }
            Expr::Propagate {
                ref call,
                ref cause,
                span,
                ..
            } => {
                if let Some(ref cause_expr) = *cause {
                    self.type_check_propagate_cause_expr(call.as_ref(), cause_expr.as_ref(), span)?;
                }
                self.type_check_propagate_expr(call.as_ref(), span)
            }
        }
    }

    /// Type check a block `with:` record update against a nominal product receiver.
    fn type_check_record_update_expr(
        &mut self,
        receiver: &Expr,
        fields: &[ConstructorField],
        span: Span,
    ) -> Result<CoreType, TypeError> {
        let receiver_type = self.type_check_expr(receiver)?;
        self.validate_native_handle_record_update(&receiver_type, span)?;
        let CoreType::Generic {
            name: receiver_name,
            type_args,
        } = receiver_type.clone()
        else {
            return Err(TypeError::InvalidOperation {
                operation: "record update".to_owned(),
                type_name: receiver_type.to_string(),
                span: TypeError::span_from_span(span),
            });
        };

        let Some(expected_fields) = self.adt_fields_for_owner(receiver_name.as_str()).cloned()
        else {
            return Err(TypeError::InvalidOperation {
                operation: "record update".to_owned(),
                type_name: receiver_name,
                span: TypeError::span_from_span(span),
            });
        };

        let mut seen_fields = alloc::collections::BTreeSet::new();
        for field in fields {
            if !seen_fields.insert(field.name.clone()) {
                return Err(TypeError::DuplicateField {
                    field_name: field.name.clone(),
                    span: TypeError::span_from_span(field.span),
                });
            }

            let Some(expected_type) = expected_fields.get(&field.name) else {
                return Err(TypeError::UnknownField {
                    type_name: receiver_name,
                    field_name: field.name.clone(),
                    span: TypeError::span_from_span(field.span),
                });
            };

            let expected_field_type = self.resolve_generic_adt_field_type(
                receiver_name.as_str(),
                type_args.as_slice(),
                expected_type,
            );
            let field_value_type = self.type_check_expr(&field.value)?;
            self.check_value_escape(
                &field.value,
                &field_value_type,
                "escape through a record update field",
                false,
            )?;

            let reconciled_value = if self.types_compatible(&expected_field_type, &field_value_type)
                || matches!(expected_field_type, CoreType::Variable(_))
            {
                field_value_type
            } else if let Some(adjusted) =
                coerce_literal_to_expected(&expected_field_type, &field.value, &field_value_type)
            {
                adjusted
            } else {
                return Err(TypeError::FieldTypeMismatch {
                    type_name: receiver_name,
                    field_name: field.name.clone(),
                    expected: expected_field_type.to_string(),
                    found: field_value_type.to_string(),
                    span: TypeError::span_from_span(field.value.span()),
                });
            };

            self.add_constraint(TypeConstraint::equality(
                expected_field_type,
                reconciled_value,
                Some(field.span),
                Some(field.value.span()),
            ));
        }

        Ok(receiver_type)
    }

    /// Resolve an identifier to its registered core type or emit a symbol error.
    fn resolve_identifier(&mut self, name: &str, span: Span) -> Result<CoreType, TypeError> {
        self.ensure_owner_not_moved(name, span)?;
        if let Some(info) = self.symbol_table_mut().lookup_mut(name) {
            info.read_count = info.read_count.saturating_add(1);
            let (core_type, binding_span) = (info.core_type.clone(), info.source_location);
            if matches!(core_type, CoreType::Generic {name: ref identity, ..} if identity == crate::type_system::async_types::TCP_CONTROL)
            {
                return Err(super::async_effects::invalid(
                    span,
                    "a shutdown control cannot escape; call stop_accepting directly",
                ));
            }
            if matches!(core_type, CoreType::Generic {name: ref identity, ..} if identity == crate::type_system::async_types::TCP_CONNECTION)
            {
                return Err(super::async_effects::invalid(
                    span,
                    "a scoped TCP peer cannot escape its iteration",
                ));
            }
            if self.observation(&core_type).is_some() {
                self.context
                    .operations
                    .uses
                    .insert(span.start.offset, binding_span.start.offset);
            }
            self.record_accessor_read(name, binding_span, span);
            self.record_native_parameter_read(binding_span);
            return Ok(core_type);
        }

        if self.context.guard_else_depth > 0 {
            if self
                .context
                .pending_guard_success_bindings
                .iter()
                .any(|hidden_name| hidden_name == name)
            {
                return Err(TypeError::ConstraintSolvingFailed {
                    reason: "success binding is not available inside guard error clause".to_owned(),
                    span: TypeError::span_from_span(span),
                });
            }

            if self
                .context
                .active_guard_error_bindings
                .last()
                .is_some_and(|active_error_binding| active_error_binding.name == name)
            {
                if let Some(active_errors) = self.context.guard_error_stack.last() {
                    if let [single_error_type] = active_errors.as_slice() {
                        return Ok(single_error_type.clone());
                    }
                    return Ok(CoreType::Generic {
                        name: "GuardErrorContext".to_owned(),
                        type_args: active_errors.clone(),
                    });
                }
            }
        }

        Err(TypeError::SymbolNotFound {
            name: name.to_owned(),
            suggestion: self.suggest_visible_identifier(name),
            span: TypeError::span_from_span(span),
        })
    }

    /// Suggest the closest visible symbol name for unresolved identifiers.
    pub(super) fn suggest_visible_identifier(&self, unresolved_name: &str) -> Option<String> {
        let visible = self.symbol_table().visible_symbol_names();
        closest_identifier_suggestion(unresolved_name, visible.as_slice()).and_then(|ranked| {
            (ranked.distance <= SUGGESTION_DISTANCE_THRESHOLD).then_some(ranked.suggestion)
        })
    }

    /// Type check a binary expression, enforcing operand compatibility, recording inference
    /// constraints, and returning the resulting core type for subsequent analysis.
    #[expect(
        clippy::too_many_lines,
        reason = "Binary expression typing keeps all operator cases in one place"
    )]
    pub(super) fn type_check_binary_expr(
        &mut self,
        left: &Expr,
        operator: &BinaryOp,
        right: &Expr,
        span: Span,
        expr_id: usize,
    ) -> Result<CoreType, TypeError> {
        if let Some(arithmetic_mode) = mode_for_binary_operator(operator) {
            self.record_arithmetic_mode(expr_id, arithmetic_mode);
        }

        if let Some(constant_value) = fold_integer_binary_expr(operator, left, right) {
            self.record_constant_integer_value(expr_id, constant_value);
        }

        // A bare name can denote a type in a refinement. Value identifiers
        // still need the ordinary read, move and capture checks; otherwise
        // comparing two cold handles bypasses operation-flow analysis.
        if matches!(*operator, BinaryOp::Is | BinaryOp::IsNot)
            && matches!(left, Expr::Identifier { .. })
            && matches!(right, Expr::Identifier { name, .. } if !self.symbol_table.contains(name))
        {
            self.type_check_expr(left)?;
            return Ok(CoreType::Boolean);
        }

        let left_type = self.type_check_expr(left)?;
        let right_type = if matches!(operator, BinaryOp::And | BinaryOp::Or) {
            self.check_optional_operand(right)?
        } else {
            self.type_check_expr(right)?
        };
        let op_name = binary_operation_name(operator);

        let normalized_left_type = coerce_literal_to_expected(&right_type, left, &left_type)
            .unwrap_or_else(|| left_type.clone());
        let normalized_right_type = coerce_literal_to_expected(&left_type, right, &right_type)
            .unwrap_or_else(|| right_type.clone());

        match *operator {
            BinaryOp::Add
            | BinaryOp::Subtract
            | BinaryOp::Multiply
            | BinaryOp::Divide
            | BinaryOp::Power => {
                if is_string_type(&left_type) && is_string_type(&right_type) {
                    return Ok(CoreType::String);
                }
                ensure_numeric_type(&left_type, left.span(), op_name)?;
                ensure_numeric_type(&right_type, right.span(), op_name)?;
                Self::ensure_non_zero_divisor(operator, right)?;
                ensure_same_type(
                    &normalized_left_type,
                    left.span(),
                    &normalized_right_type,
                    right.span(),
                )?;
                let result_type = normalized_left_type.clone();
                if matches!(
                    *operator,
                    BinaryOp::Add | BinaryOp::Subtract | BinaryOp::Multiply
                ) && is_integer_type(&result_type)
                {
                    if let Some(warning) =
                        constant_integer_overflow_warning(operator, left, right, &result_type, span)
                    {
                        self.push_warning(warning);
                    }
                }
                self.add_constraint(TypeConstraint::equality(
                    normalized_left_type,
                    normalized_right_type,
                    Some(left.span()),
                    Some(right.span()),
                ));
                Ok(result_type)
            }
            BinaryOp::Modulo | BinaryOp::DivEuclid | BinaryOp::ModEuclid => {
                ensure_integer_type(&left_type, left.span(), op_name)?;
                ensure_integer_type(&right_type, right.span(), op_name)?;
                Self::ensure_non_zero_divisor(operator, right)?;
                ensure_same_type(
                    &normalized_left_type,
                    left.span(),
                    &normalized_right_type,
                    right.span(),
                )?;
                let result_type = normalized_left_type.clone();
                self.add_constraint(TypeConstraint::equality(
                    normalized_left_type,
                    normalized_right_type,
                    Some(left.span()),
                    Some(right.span()),
                ));
                Ok(result_type)
            }
            BinaryOp::Equal | BinaryOp::NotEqual | BinaryOp::Is | BinaryOp::IsNot => {
                if matches!(*operator, BinaryOp::Is | BinaryOp::IsNot)
                    && matches!(*right, Expr::Identifier { .. })
                {
                    return Ok(CoreType::Boolean);
                }
                if !self.types_compatible(&normalized_left_type, &normalized_right_type) {
                    return Err(type_mismatch_error(
                        &normalized_left_type,
                        Some(left.span()),
                        &normalized_right_type,
                        right.span(),
                    ));
                }
                self.add_constraint(TypeConstraint::equality(
                    normalized_left_type,
                    normalized_right_type,
                    Some(left.span()),
                    Some(right.span()),
                ));
                Ok(CoreType::Boolean)
            }
            BinaryOp::Less | BinaryOp::LessEqual | BinaryOp::Greater | BinaryOp::GreaterEqual => {
                ensure_numeric_type(&left_type, left.span(), op_name)?;
                ensure_numeric_type(&right_type, right.span(), op_name)?;
                if !((is_integer_type(&left_type) && is_integer_type(&right_type))
                    || self.types_compatible(&normalized_left_type, &normalized_right_type))
                {
                    ensure_same_type(
                        &normalized_left_type,
                        left.span(),
                        &normalized_right_type,
                        right.span(),
                    )?;
                }
                Ok(CoreType::Boolean)
            }
            BinaryOp::And | BinaryOp::Or | BinaryOp::Xor => {
                ensure_boolean_type(&left_type, left.span(), op_name)?;
                ensure_boolean_type(&right_type, right.span(), op_name)?;
                Ok(CoreType::Boolean)
            }
            BinaryOp::BitAnd | BinaryOp::BitOr | BinaryOp::BitXor => {
                ensure_integer_type(&left_type, left.span(), op_name)?;
                ensure_integer_type(&right_type, right.span(), op_name)?;
                ensure_same_type(&left_type, left.span(), &right_type, right.span())?;
                let result_type = left_type.clone();
                self.add_constraint(TypeConstraint::equality(
                    left_type,
                    right_type,
                    Some(left.span()),
                    Some(right.span()),
                ));
                Ok(result_type)
            }
            BinaryOp::BitShiftLeft | BinaryOp::BitShiftRight | BinaryOp::BitUnsignedShiftRight => {
                ensure_integer_type(&left_type, left.span(), op_name)?;
                ensure_integer_type(&right_type, right.span(), op_name)?;
                validate_constant_shift_bounds(operator, &left_type, right, right.span())?;
                Ok(left_type)
            }
            BinaryOp::Assign => Err(invalid_operation_error(op_name, &left_type, span)),
        }
    }

    /// Reject compile-time constant zero divisors for division-like operators.
    fn ensure_non_zero_divisor(operator: &BinaryOp, right: &Expr) -> Result<(), TypeError> {
        let Some(operation) = zero_divisor_operation_name(operator, right) else {
            return Ok(());
        };

        Err(TypeError::DivisionByZero {
            operation: operation.to_owned(),
            span: TypeError::span_from_span(right.span()),
        })
    }

    /// Type check a unary expression, returning the deduced result type while enforcing the
    /// operator's domain constraints.
    fn type_check_unary_expr(
        &mut self,
        operator: &UnaryOp,
        operand: &Expr,
        span: Span,
    ) -> Result<CoreType, TypeError> {
        let validate = match *operator {
            UnaryOp::Await => return self.scalar_await(operand, span),
            UnaryOp::Start(policy) => return self.check_start(operand, policy, span),
            UnaryOp::Negate | UnaryOp::Plus => ensure_numeric_type,
            UnaryOp::Not => ensure_boolean_type,
            UnaryOp::BitNot => ensure_integer_type,
        };
        let operand_type = self.type_check_expr(operand)?;
        validate(
            &operand_type,
            operand.span(),
            unary_operation_name(operator),
        )?;
        Ok(operand_type)
    }

    /// Validate a function call, ensuring arity matches, arguments conform to parameter types,
    /// and recording equality constraints for the inference engine.
    pub(super) fn type_check_call_expr(
        &mut self,
        callee: &Expr,
        generic_args: Option<&[Type]>,
        args: &[Expr],
        span: Span,
        expr_id: usize,
    ) -> Result<CoreType, TypeError> {
        if let Expr::Member { ref member, .. } = *callee {
            if let Some(arithmetic_mode) = mode_for_intrinsic_member(member) {
                self.record_arithmetic_mode(expr_id, arithmetic_mode);
                if arithmetic_mode != ArithmeticMode::Default {
                    self.clear_constant_integer_value(expr_id);
                }
            }
        }

        let result = self.type_check_call_expr_impl(callee, generic_args, args, span);
        if let Err(error) = result {
            if let Expr::Member { ref member, .. } = *callee {
                if member == "filter" && args.len() == 1 {
                    let predicate_type = self.type_check_expr(&args[0]);
                    if let Ok(CoreType::Function { return_types, .. }) = predicate_type {
                        if let Some(first_return_type) = return_types.first() {
                            if first_return_type != &CoreType::Boolean {
                                return Err(invalid_operation_error(
                                    "filter predicate must return boolean",
                                    first_return_type,
                                    args[0].span(),
                                ));
                            }
                        }
                    }
                }
            }
            return Err(error);
        }

        result
    }

    /// Type check an array indexing operation, confirming integer indices and yielding the
    /// element type for subsequent evaluation.
    fn type_check_index_expr(
        &mut self,
        object: &Expr,
        index: &Expr,
        span: Span,
    ) -> Result<CoreType, TypeError> {
        let object_type = self.type_check_expr(object)?;
        let index_type = self.type_check_expr(index)?;
        ensure_integer_type(&index_type, index.span(), "indexing")?;
        match object_type {
            CoreType::Array(_) => Err(TypeError::LegacyArrayBracketRead {
                span: TypeError::span_from_span(span),
            }),
            CoreType::String => Err(TypeError::LegacyStringBracketRead {
                span: TypeError::span_from_span(span),
            }),
            other => Err(invalid_operation_error("indexing", &other, span)),
        }
    }

    /// Type check an explicit cast expression, validating safety and compatibility.
    ///
    /// This method validates the cast using the type system's cast validation rules,
    /// which distinguish between:
    /// - Safe casts (widening conversions) - always allowed
    /// - Unsafe casts (narrowing conversions) - allowed with warning, runtime trap in debug
    /// - Invalid casts (non-numeric types) - compilation error
    ///
    /// See [`TypeChecker::validate_cast`] for detailed cast safety rules.
    fn type_check_cast_expr(
        &mut self,
        expr: &Expr,
        target_type: &Type,
        span: Span,
    ) -> Result<CoreType, TypeError> {
        let source_type = self.type_check_expr(expr)?;
        let target_core_type = self.native_annotation_type(target_type)?;
        // Validate the cast according to language spec (math.md)
        // Invalid casts remain errors; unsafe casts are collected as warnings.
        self.validate_cast_with_warnings(&source_type, &target_core_type, span)?;
        Ok(target_core_type)
    }

    /// Type check a lambda expression by establishing a scoped environment for its parameters and body.
    #[expect(
        clippy::too_many_arguments,
        reason = "Lambda typing requires signature, body, span, and optional generic metadata"
    )]
    pub(super) fn type_check_lambda_expr(
        &mut self,
        parameters: &[Parameter],
        return_types: &[Type],
        return_labels: Option<&[String]>,
        error_types: &[alloc::string::String],
        body: &LambdaBody,
        span: Span,
        generic_params: Option<&[alloc::string::String]>,
        generic_constraints: Option<&[TypeParameter]>,
    ) -> Result<CoreType, TypeError> {
        // NOTE: Lambdas do NOT push their own modifier context. They inherit
        // the enclosing function's modifiers from function_modifier_stack.
        // This means lambdas inside `pure` functions are implicitly pure.
        // This is intentional — a lambda created in a pure context should
        // not be able to perform impure operations.
        let super::lambda_signatures::LambdaGenericBindings {
            parameters: lambda_generic_params,
            bindings: generic_bindings,
        } = self.lambda_generic_bindings(generic_params, generic_constraints, span)?;

        let resolve =
            |ty: &Type| self.ast_type_to_core_type_with_lambda_generics(ty, &generic_bindings);
        let parameter_types = parameters
            .iter()
            .map(|param| resolve(&param.param_type))
            .collect::<Result<Vec<_>, _>>()?;
        let return_core_types = return_types
            .iter()
            .map(resolve)
            .collect::<Result<Vec<_>, _>>()?;
        Self::validate_multi_return_signature_labels(
            return_core_types.len(),
            return_labels.unwrap_or(&[]),
            span,
        )?;
        let core_errors = self.resolve_error_types(error_types, span)?;
        self.symbol_table
            .enter_function(None, error_types.to_vec(), core_errors.clone(), span);
        self.begin_return_context(return_labels, &return_core_types);
        self.begin_escaping_error_collection();
        let body_result = self.within_new_scope(|checker| -> Result<(), TypeError> {
            for (param, core_type) in parameters.iter().zip(parameter_types.iter()) {
                checker.symbol_table.register(SymbolInfo {
                    name: param.name.clone(),
                    symbol_type: SymbolType::Variable,
                    core_type: core_type.clone(),
                    visibility: Visibility::Private,
                    source_location: param.span(),
                    is_let_binding: false,
                    is_mutable: param.borrow_kind == crate::ast::BorrowKind::MutableRef,
                    read_count: 0,
                    is_pure: false,
                });
                checker.register_parameter_ownership(param, core_type)?;
            }
            match *body {
                LambdaBody::Expression(ref expr) => {
                    if return_core_types.len() != 1 {
                        return Err(TypeError::ArityMismatch {
                            expected: return_core_types.len(),
                            found: 1,
                            span: TypeError::span_from_span(expr.span()),
                        });
                    }
                    let expr_type = checker.type_check_expr(expr)?;
                    checker.check_value_escape_in(expr, &expr_type, "escape through return")?;
                    if Self::carries_callable(&expr_type) {
                        checker.record_output_return(expr, 0, false);
                    }
                    if !checker.types_compatible(&return_core_types[0], &expr_type) {
                        return Err(type_mismatch_error(
                            &return_core_types[0],
                            return_types.first().map(Type::span),
                            &expr_type,
                            expr.span(),
                        ));
                    }
                    checker.add_constraint(TypeConstraint::equality(
                        return_core_types[0].clone(),
                        expr_type,
                        return_types.first().map(Type::span),
                        Some(expr.span()),
                    ));
                    Ok(())
                }
                LambdaBody::Block(ref statements) => {
                    checker
                        .type_check_statements(statements, Some(return_core_types.as_slice()))?;
                    Self::check_block_lambda_return(statements, &return_core_types)
                }
            }
        });
        let escaping_errors = self.end_escaping_error_collection();
        self.end_return_context();
        self.symbol_table.exit_function();
        if body_result.is_ok() && !self.native_callback_infers_at(span) {
            self.warn_for_error_clause(
                error_types,
                core_errors.as_slice(),
                Some(&escaping_errors),
                span,
            );
        }
        body_result?;
        let core_errors =
            self.native_callback_result_errors(span, core_errors, &escaping_errors)?;
        // Map lambda-declared or inferred application errors into nominal core types.
        Ok(CoreType::Function {
            generic_params: lambda_generic_params,
            parameters: parameter_types,
            return_types: return_core_types,
            error_types: core_errors,
        })
    }
}
