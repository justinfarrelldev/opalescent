#![allow(
    clippy::missing_docs_in_private_items,
    clippy::too_many_lines,
    reason = "call-resolution helpers centralize multi-return and purity preflight logic during blocker cleanup"
)]
//! Function-call type resolution helpers.
//!
//! This module isolates call-site generic instantiation to keep the expression
//! checker module within line-count limits and preserve focused responsibilities.

extern crate alloc;

use crate::ast::{AstNode, BorrowKind, Expr, Type};
use crate::token::Span;
use crate::type_system::checker::TypeChecker;
use crate::type_system::checker::helpers::{
    coerce_literal_to_expected, extract_integer_constant, integer_bounds, is_integer_type,
    type_mismatch_error,
};
use crate::type_system::constraints::TypeConstraint;
use crate::type_system::errors::TypeError;
use crate::type_system::substitution::Substitution;
use crate::type_system::types::{CoreType, GenericTypeParameter};
use alloc::{boxed::Box, collections::BTreeMap, string::String, vec::Vec};

/// A literal can fit even if its default type is wider than the parameter.
fn integer_argument_fits(parameter: &CoreType, actual: &CoreType, expr: &Expr) -> bool {
    let (Some((min, max)), Some((low, high))) = (integer_bounds(parameter), integer_bounds(actual))
    else {
        return true;
    };
    (min <= low && high <= max)
        || (matches!(*expr, Expr::Literal { .. })
            && extract_integer_constant(expr).is_some_and(|value| (min..=max).contains(&value)))
}

/// Standard library functions that are impure (have side effects)
const IMPURE_STDLIB_FUNCTIONS: &[&str] = &[
    "print",
    "take_input",
    "print_int8",
    "print_int16",
    "print_int32",
    "print_int64",
    "print_uint8",
    "print_uint16",
    "print_uint32",
    "print_uint64",
    "print_float32",
    "print_float64",
    "print_string",
    "random_int8",
    "random_int16",
    "random_int32",
    "random_uint8",
    "random_uint16",
    "random_uint32",
    "random_uint64",
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ResolvedCallType {
    pub(super) return_types: Vec<CoreType>,
    pub(super) return_labels: Vec<String>,
}

impl TypeChecker {
    /// Instantiate polymorphic call-site types so each function call receives fresh type variables.
    pub(super) fn instantiate_call_type(
        &mut self,
        core_type: &CoreType,
        instantiations: &mut BTreeMap<usize, CoreType>,
        span: Span,
    ) -> Result<CoreType, TypeError> {
        match *core_type {
            CoreType::Variable(ref type_var) => {
                if let Some(instantiated) = instantiations.get(&type_var.id) {
                    Ok(instantiated.clone())
                } else {
                    let fresh = self.fresh_type_var_auto(span)?;
                    instantiations.insert(type_var.id, fresh.clone());
                    Ok(fresh)
                }
            }
            CoreType::Array(ref element_type) => Ok(CoreType::Array(Box::new(
                self.instantiate_call_type(element_type, instantiations, span)?,
            ))),
            CoreType::Function {
                ref parameters,
                ref return_types,
                ref error_types,
                ..
            } => {
                let instantiated_parameters = parameters
                    .iter()
                    .map(|param| self.instantiate_call_type(param, instantiations, span))
                    .collect::<Result<Vec<_>, _>>()?;
                let instantiated_returns = return_types
                    .iter()
                    .map(|ret| self.instantiate_call_type(ret, instantiations, span))
                    .collect::<Result<Vec<_>, _>>()?;
                let instantiated_errors = error_types
                    .iter()
                    .map(|err| self.instantiate_call_type(err, instantiations, span))
                    .collect::<Result<Vec<_>, _>>()?;

                Ok(CoreType::Function {
                    generic_params: Vec::new(),
                    parameters: instantiated_parameters,
                    return_types: instantiated_returns,
                    error_types: instantiated_errors,
                })
            }
            CoreType::Generic {
                ref name,
                ref type_args,
            } => {
                let instantiated_args = type_args
                    .iter()
                    .map(|arg| self.instantiate_call_type(arg, instantiations, span))
                    .collect::<Result<Vec<_>, _>>()?;
                Ok(CoreType::Generic {
                    name: name.clone(),
                    type_args: instantiated_args,
                })
            }
            _ => Ok(core_type.clone()),
        }
    }

    pub(super) fn validate_call_preconditions(&self, callee: &Expr) -> Result<(), TypeError> {
        let callee = callee.direct_callee();
        self.ensure_mutating_member_receiver_is_mutable(callee)?;

        if self.current_function_is_pure() {
            if let Expr::Identifier {
                ref name,
                span: callee_span,
                ..
            } = *callee
            {
                let export = self
                    .module_resolver
                    .standard_export(&self.current_module_path, name);
                if IMPURE_STDLIB_FUNCTIONS.contains(&export.unwrap_or(name)) {
                    return Err(TypeError::PurityViolation {
                        callee_name: name.clone(),
                        reason: String::from("this function performs I/O or has side effects"),
                        span: TypeError::span_from_span(callee_span),
                    });
                }
                // Standard library builtins that are not in the impure denylist are treated as pure.
                if export.is_some() || self.environment.lookup_builtin(name).is_none() {
                    // Transitive check: if callee is a user-defined function that is NOT pure, reject.
                    if let Some(symbol_info) = self.symbol_table.lookup(name) {
                        if !symbol_info.is_pure {
                            return Err(TypeError::PurityViolation {
                                callee_name: name.clone(),
                                reason: alloc::format!("function '{name}' is not marked 'pure'"),
                                span: TypeError::span_from_span(callee_span),
                            });
                        }
                    }
                }
                // If symbol is NOT in stdlib impure list and NOT in symbol table (e.g. pure stdlib math/conversion builtins), allow the call.
            }
        }

        Ok(())
    }

    /// Type check a function call, including optional explicit generic arguments.
    pub(super) fn type_check_call_expr_impl(
        &mut self,
        callee: &Expr,
        generic_args: Option<&[Type]>,
        args: &[Expr],
        span: Span,
    ) -> Result<CoreType, TypeError> {
        let resolved = self.resolve_call_type(callee, generic_args, args, span)?;
        if resolved.return_types.len() != 1 {
            return Err(Self::scalar_context_multi_return_error(
                span,
                resolved.return_types.len(),
            ));
        }

        resolved
            .return_types
            .into_iter()
            .next()
            .ok_or_else(|| TypeError::ConstraintSolvingFailed {
                reason: "function call has no declared return type".to_owned(),
                span: TypeError::span_from_span(span),
            })
    }

    /// The standard weak constructor only accepts values with an RC header
    /// (or static strings, tracked by the string runtime). Match the import
    /// provenance as well as the return shape so import aliases work too.
    fn validate_weak_construction(
        &self,
        callee: &Expr,
        returns: &[CoreType],
        span: Span,
    ) -> Result<(), TypeError> {
        use crate::type_system::heap_class::{HeapClass, classify_core_type, weak_target_type};
        let Expr::Identifier { ref name, .. } = *callee else {
            return Ok(());
        };
        if self
            .module_resolver
            .import_binding_source(&self.current_module_path, name)
            != Some("standard")
        {
            return Ok(());
        }
        let Some(target) = returns.first().and_then(weak_target_type) else {
            return Ok(());
        };
        let supported = match *target {
            CoreType::Variable(_) => true, // Rechecked with the concrete type at lowering.
            CoreType::Generic {
                name: ref nominal, ..
            } if classify_core_type(target) == HeapClass::InlineValue => {
                self.adt_fields.contains_key(nominal) || self.adt_variants.contains_key(nominal)
            }
            _ => classify_core_type(target) == HeapClass::ReferenceCounted,
        };
        if supported {
            Ok(())
        } else {
            Err(TypeError::InvalidOperation {
                operation: "weak_ref requires an RC-managed target".to_owned(),
                type_name: target.to_string(),
                span: TypeError::span_from_span(span),
            })
        }
    }

    pub(super) fn resolve_call_type(
        &mut self,
        callee: &Expr,
        generic_args: Option<&[Type]>,
        args: &[Expr],
        span: Span,
    ) -> Result<ResolvedCallType, TypeError> {
        self.validate_call_preconditions(callee)?;
        self.resolve_call_with_handling(callee, generic_args, args, span, false)
    }

    /// Inferring a promise for an unrestricted type variable could silently
    /// duplicate or discard the handle, including via a generic callback.
    fn validate_operation_parameter(
        parameter: &CoreType,
        argument: &CoreType,
        span: Span,
    ) -> Result<(), TypeError> {
        use crate::type_system::async_types::{contains_operation, outcome};
        if crate::type_system::async_types::channels::is_endpoint(argument)
            && !crate::type_system::async_types::channels::is_endpoint(parameter)
        {
            return Err(super::async_effects::invalid(
                span,
                "a channel endpoint requires an explicit endpoint parameter; implicit copies are not allowed",
            ));
        }
        if crate::type_system::async_types::settlement(argument).is_some() {
            return Err(super::async_effects::invalid(
                span,
                "checked outcomes require iteration and a guard, not an ordinary argument",
            ));
        }
        if outcome(argument).is_some() && outcome(parameter).is_none() {
            return Err(super::async_effects::invalid(
                span,
                "a single-use promise requires an explicit Promise parameter; await it before passing the result to a generic function",
            ));
        }
        if let (
            &CoreType::Function {
                return_types: ref expected,
                ..
            },
            &CoreType::Function {
                return_types: ref actual,
                ..
            },
        ) = (parameter, argument)
        {
            if expected.iter().zip(actual).any(|(slot, supplied)| {
                matches!(*slot, CoreType::Variable(_)) && contains_operation(supplied)
            }) {
                return Err(super::async_effects::invalid(
                    span,
                    "a generic callback cannot produce a single-use promise for a copyable result; await each operation explicitly",
                ));
            }
        }
        Ok(())
    }

    /// Ordinary generics can copy their arguments. The channel factory
    /// instead constructs a fresh pair and never copies a payload value.
    fn check_stored_argument(
        param: &GenericTypeParameter,
        ty: &CoreType,
        span: Span,
    ) -> Result<(), TypeError> {
        use crate::type_system::async_types::{channels, contains_operation};
        if param.name != channels::PAYLOAD && channels::contains_endpoint(ty) {
            return Err(super::async_effects::invalid(
                span,
                "an unrestricted generic cannot hide a channel endpoint; declare its full endpoint type",
            ));
        }
        if contains_operation(ty) {
            return Err(super::async_effects::invalid(
                span,
                "a generic type argument cannot hide a single-use promise; declare the full operation type",
            ));
        }
        Ok(())
    }

    /// A callback can introduce T through an endpoint parameter or an
    /// operation result. Recheck it after inference, including explicit T.
    fn validate_specialized_arguments(
        parameters: &[CoreType],
        instantiated: &[CoreType],
        supplied: &[(usize, CoreType)],
        inference: &Substitution,
        span: Span,
    ) -> Result<(), TypeError> {
        // Specialization can flow either way: a concrete helper may
        // instantiate a generic consumer passed to it. Keep the original
        // callable shape until later arguments have fixed all variables.
        let consumers = supplied
            .iter()
            .map(|&(index, ref original)| (original, &instantiated[index]));
        for (declared, concrete) in parameters.iter().zip(instantiated).chain(consumers) {
            if !Self::core_type_contains_variable(declared) {
                continue;
            }
            if let Some(reason) =
                super::using_cleanup::hidden_authority(declared, &inference.apply(concrete))
            {
                return Err(super::async_effects::invalid(span, reason));
            }
        }
        Ok(())
    }

    /// Only by-value arguments can be converted to the constrained target.
    fn constrained_argument(
        &self,
        target: &CoreType,
        argument: CoreType,
        expr: &Expr,
    ) -> Result<CoreType, TypeError> {
        if self.types_compatible(target, &argument) {
            return Ok(argument);
        }
        coerce_literal_to_expected(target, expr, &argument)
            .ok_or_else(|| type_mismatch_error(target, None, &argument, expr.span()))
    }

    /// Freeze the callable before evaluating arguments that can replace it.
    fn record_callee(
        &mut self,
        callee: &Expr,
        args: &[Expr],
        ty: &CoreType,
    ) -> Result<bool, TypeError> {
        self.validate_array_callback_modes(callee, args)?;
        self.record_output_call(callee, args)?;
        self.freeze_operand(callee);
        let cold = crate::type_system::async_types::is_async_callable(ty);
        if cold {
            self.snapshot_producer(callee, callee);
        }
        Ok(cold)
    }

    /// Handling belongs to this call only, never to nested argument expressions.
    pub(super) fn resolve_call_with_handling(
        &mut self,
        callee: &Expr,
        generic_args: Option<&[Type]>,
        args: &[Expr],
        span: Span,
        handled: bool,
    ) -> Result<ResolvedCallType, TypeError> {
        let callee = callee.direct_callee();
        self.validate_call_borrows(args)?;
        if let Some(result) = self.check_consumer(callee, generic_args, args, span)? {
            return Ok(ResolvedCallType {
                return_types: vec![result],
                return_labels: Vec::new(),
            });
        }
        let callee_type = self.type_check_expr(callee)?;
        let cold_factory = self.record_callee(callee, args, &callee_type)?;
        match callee_type {
            CoreType::Function {
                mut generic_params,
                parameters,
                return_types,
                error_types,
            } => {
                if !error_types.is_empty() && !handled {
                    let callee_name = if let Expr::Identifier { ref name, .. } = *callee {
                        name.clone()
                    } else {
                        "<expression>".to_owned()
                    };
                    let declared_error_types = error_types
                        .iter()
                        .map(CoreType::to_string)
                        .collect::<Vec<_>>()
                        .join(", ");
                    return Err(TypeError::UnhandledCallError {
                        name: callee_name,
                        error_types: declared_error_types,
                        span: TypeError::span_from_span(span),
                    });
                }

                let mut type_var_instantiations: BTreeMap<usize, CoreType> = BTreeMap::new();
                let mut local_inference = Substitution::empty();
                // `send` borrows its type variables from the enclosing sender,
                // not a new method specialization chosen by the message.
                let layout = self.context.batch_layouts.member(callee);
                let message =
                    layout.is_some_and(crate::type_system::async_types::channels::is_endpoint);
                let instantiated_parameters = parameters
                    .iter()
                    .map(|parameter_type| {
                        if message {
                            return Ok(parameter_type.clone());
                        }
                        self.instantiate_call_type(
                            parameter_type,
                            &mut type_var_instantiations,
                            span,
                        )
                    })
                    .collect::<Result<Vec<_>, _>>()?;
                let instantiated_return_types = return_types
                    .iter()
                    .map(|return_type| {
                        self.instantiate_call_type(return_type, &mut type_var_instantiations, span)
                    })
                    .collect::<Result<Vec<_>, _>>()?;

                let instantiated_generic_variables = self.instantiate_generic_variables(
                    &generic_params,
                    &type_var_instantiations,
                    generic_args.is_some(),
                    span,
                )?;

                if let Some(explicit_generic_args) = generic_args {
                    if explicit_generic_args.len() != generic_params.len() {
                        return Err(TypeError::ArityMismatch {
                            expected: generic_params.len(),
                            found: explicit_generic_args.len(),
                            span: TypeError::span_from_span(span),
                        });
                    }

                    self.add_explicit_generic_constraints(
                        generic_params.as_slice(),
                        instantiated_generic_variables.as_slice(),
                        explicit_generic_args,
                        &mut local_inference,
                    )?;
                }

                // All consumers of bounds (including parameter coercion and
                // return inference) must see the same call-local substitution.
                let bounds = Substitution {
                    mappings: instantiated_generic_variables.iter().cloned().collect(),
                };
                for parameter in &mut generic_params {
                    for bound in &mut parameter.constraints {
                        *bound = bounds.rename(bound);
                    }
                }
                self.add_declared_generic_constraints(
                    generic_params.as_slice(),
                    instantiated_generic_variables.as_slice(),
                    span,
                );

                if instantiated_parameters.len() != args.len() {
                    return Err(TypeError::InvalidOperation {
                        operation: alloc::format!(
                            "function call expected {} arguments but received {}",
                            instantiated_parameters.len(),
                            args.len()
                        ),
                        type_name: "function".to_owned(),
                        span: TypeError::span_from_span(span),
                    });
                }

                // Never let permissive legacy integer coercion silently truncate
                // a byte search or turn a large unsigned offset into a negative one.
                let checked_integers = matches!(*callee, Expr::Identifier { ref name, .. }
                    if self.module_resolver.standard_export(&self.current_module_path, name)
                        .and_then(crate::standard_helpers::lookup).is_some());
                let mut inputs = super::output_effects::CallInputs::default();
                let mut generic_arguments = Vec::new();
                for (index, arg_expr) in args.iter().enumerate() {
                    self.snapshot_input(&mut inputs, index, arg_expr);
                    let (param_type, response) = Self::reply_argument(
                        &generic_params,
                        index,
                        &instantiated_parameters[index],
                        &local_inference,
                    );
                    let arg_type = self.type_check_call_argument_for_param(
                        callee,
                        index,
                        arg_expr,
                        &param_type,
                    )?;
                    // Structural T is copyable in the helper body. A borrowed
                    // T could therefore be forwarded as an owned value. Check
                    // the actual storage, not unrelated factory result types.
                    if Self::core_type_contains_variable(&parameters[index])
                        && self.core_type_contains_affine_resource(&arg_type)
                    {
                        return Err(super::async_effects::invalid(
                            arg_expr.span(),
                            "a generic parameter cannot hide an affine resource; declare a concrete borrowed parameter",
                        ));
                    }
                    Self::validate_operation_parameter(
                        &parameters[index],
                        &arg_type,
                        arg_expr.span(),
                    )?;
                    Self::check_channel_argument(
                        &generic_params,
                        message || response,
                        &param_type,
                        &arg_type,
                        arg_expr,
                    )?;
                    if checked_integers && !integer_argument_fits(&param_type, &arg_type, arg_expr)
                    {
                        return Err(type_mismatch_error(
                            &param_type,
                            None,
                            &arg_type,
                            arg_expr.span(),
                        ));
                    }
                    let constrained_target = Self::resolve_constrained_target(
                        &param_type,
                        generic_params.as_slice(),
                        instantiated_generic_variables.as_slice(),
                    );

                    // A borrow passes the original storage address. Unify its
                    // actual pointee directly; value coercions (including
                    // integer widening) cannot change the referenced slot.
                    let reconciled_type = if matches!(*arg_expr, Expr::BorrowArgument { .. }) {
                        arg_type
                    } else if crate::type_system::async_types::specialize_print(
                        &arg_type,
                        &param_type,
                    ) {
                        param_type.clone()
                    } else if let Some(target_type) = constrained_target {
                        self.constrained_argument(&target_type, arg_type, arg_expr)?
                    } else if matches!(param_type, CoreType::Variable(_))
                        || self.types_compatible(&param_type, &arg_type)
                        || Self::core_type_contains_variable(&param_type)
                        || Self::core_type_contains_variable(&arg_type)
                    {
                        arg_type
                    } else if let Some(adjusted) =
                        coerce_literal_to_expected(&param_type, arg_expr, &arg_type)
                    {
                        adjusted
                    } else if is_integer_type(&param_type)
                        && is_integer_type(&arg_type)
                        && !Self::core_type_contains_variable(&param_type)
                        || Self::is_join_path_components_path_array_bridge(
                            callee,
                            &param_type,
                            &arg_type,
                        )
                    {
                        param_type.clone()
                    } else {
                        return Err(type_mismatch_error(
                            &param_type,
                            None,
                            &arg_type,
                            arg_expr.span(),
                        ));
                    };

                    let parameter_applied = local_inference.apply(&param_type);
                    let argument_applied = local_inference.apply(&reconciled_type);
                    let argument_substitution = self.unify(
                        &parameter_applied,
                        &argument_applied,
                        None,
                        Some(arg_expr.span()),
                    )?;
                    local_inference = local_inference.compose(&argument_substitution);

                    generic_arguments.extend(
                        Self::core_type_contains_variable(&reconciled_type)
                            .then(|| (index, reconciled_type.clone())),
                    );
                    self.add_constraint(TypeConstraint::equality(
                        param_type,
                        reconciled_type,
                        None,
                        Some(arg_expr.span()),
                    ));
                }

                // Later argument expressions can rebind a previously seen
                // borrow target. Check again after modeling those effects.
                self.validate_call_borrows(args)?;
                self.finish_output_call(callee, args, inputs);
                for argument in args {
                    if let Expr::BorrowArgument {
                        ref target,
                        borrow_kind: BorrowKind::MutableRef,
                        ..
                    } = *argument
                    {
                        self.forget_rc_origin(target);
                    }
                }

                if cold_factory || !generic_params.is_empty() {
                    for (index, (param, arg)) in
                        instantiated_parameters.iter().zip(args).enumerate()
                    {
                        self.validate_capture_argument(
                            callee,
                            index,
                            arg.span(),
                            &local_inference.apply(param),
                            cold_factory,
                        )?;
                    }
                }
                let mut resolved_return_types = instantiated_return_types
                    .iter()
                    .map(|return_type| {
                        let inferred_return_type = local_inference.apply(return_type);
                        if let CoreType::Variable(ref return_var) = inferred_return_type {
                            Ok(Self::resolve_return_constraint_type(
                                return_var.id,
                                generic_params.as_slice(),
                                instantiated_generic_variables.as_slice(),
                            )
                            .unwrap_or(inferred_return_type))
                        } else {
                            Ok(inferred_return_type)
                        }
                    })
                    .collect::<Result<Vec<_>, TypeError>>()?;
                if resolved_return_types.is_empty() {
                    return Err(TypeError::ConstraintSolvingFailed {
                        reason: "function call has no declared return type".to_owned(),
                        span: TypeError::span_from_span(span),
                    });
                }

                if resolved_return_types.iter().any(|ty| matches!(*ty, CoreType::Array(ref item) if crate::type_system::async_types::contains_operation(item))) {
                    return Err(super::async_effects::invalid(span, "a copyable array cannot contain a single-use promise"));
                }
                Self::validate_specialized_arguments(
                    &parameters,
                    &instantiated_parameters,
                    &generic_arguments,
                    &local_inference,
                    span,
                )?;
                self.validate_weak_construction(callee, &resolved_return_types, span)?;
                crate::type_system::async_types::construct(&mut resolved_return_types);
                self.check_acquisition_site(callee, &resolved_return_types, span)?;

                let mut inferred_generic_type_args = Vec::new();
                let mut has_unresolved_generic = false;
                for declared_generic in &generic_params {
                    let variable_type = Self::instantiated_type_for_generic(
                        declared_generic.type_var.id,
                        instantiated_generic_variables.as_slice(),
                        CoreType::Variable(declared_generic.type_var.clone()),
                    );
                    let inferred_generic_type = local_inference.apply(&variable_type);
                    Self::check_stored_argument(declared_generic, &inferred_generic_type, span)?;
                    if let CoreType::Variable(_) = inferred_generic_type {
                        has_unresolved_generic = true;
                    }
                    inferred_generic_type_args.push(inferred_generic_type);
                }
                if !generic_params.is_empty() && !has_unresolved_generic {
                    if let Expr::Identifier { ref name, .. } = *callee {
                        self.record_generic_instantiation(
                            name,
                            inferred_generic_type_args.as_slice(),
                        );
                    }
                }

                let return_labels = if let Expr::Identifier { ref name, .. } = *callee {
                    self.function_return_labels(name)
                        .map_or_else(Vec::new, alloc::borrow::ToOwned::to_owned)
                } else {
                    Vec::new()
                };

                Ok(ResolvedCallType {
                    return_types: resolved_return_types,
                    return_labels,
                })
            }
            other => Err(
                crate::type_system::checker::helpers::invalid_operation_error(
                    "function call",
                    &other,
                    span,
                ),
            ),
        }
    }

    pub(super) fn scalar_context_multi_return_error(span: Span, return_count: usize) -> TypeError {
        TypeError::ConstraintSolvingFailed {
            reason: alloc::format!(
                "multi-return call with {return_count} values cannot be used in a scalar context"
            ),
            span: TypeError::span_from_span(span),
        }
    }

    /// Reject mutating collection member calls on immutable identifier bindings.
    fn ensure_mutating_member_receiver_is_mutable(&self, callee: &Expr) -> Result<(), TypeError> {
        let Expr::Member {
            ref object,
            ref member,
            ..
        } = *callee
        else {
            return Ok(());
        };

        if !matches!(member.as_str(), "push" | "pop") {
            return Ok(());
        }
        self.validate_native_world_mutation(object)?;

        let Expr::Identifier {
            ref name,
            span: object_span,
            ..
        } = **object
        else {
            return Ok(());
        };

        let Some(symbol) = self.symbol_table.lookup(name) else {
            return Ok(());
        };

        if symbol.is_mutable {
            return Ok(());
        }

        Err(TypeError::InvalidOperation {
            operation: alloc::format!("array method '{member}' requires mutable receiver '{name}'"),
            type_name: symbol.core_type.to_string(),
            span: TypeError::span_from_span(object_span),
        })
    }

    /// Associate each declared generic with its call-local inference variable.
    fn instantiate_generic_variables(
        &mut self,
        generic_params: &[GenericTypeParameter],
        type_var_instantiations: &BTreeMap<usize, CoreType>,
        explicit: bool,
        span: Span,
    ) -> Result<Vec<(usize, CoreType)>, TypeError> {
        let mut instantiated = Vec::with_capacity(generic_params.len());
        for parameter in generic_params {
            if !explicit && parameter.name == crate::type_system::async_types::channels::PAYLOAD {
                return Err(super::async_effects::invalid(
                    span,
                    "specify the payload type with `channel<T>(capacity)` or `reply_channel<T>()`",
                ));
            }
            let id = parameter.type_var.id;
            let ty = match type_var_instantiations.get(&id) {
                Some(ty) => ty.clone(),
                // A parameter absent from the signature still belongs to this
                // call. Never constrain the shared declaration variable.
                None if explicit => self.fresh_type_var_auto(span)?,
                None => {
                    return Err(TypeError::CannotInferGenericType {
                        param_name: parameter.name.clone(),
                        span: TypeError::span_from_span(span),
                    });
                }
            };
            instantiated.push((id, ty));
        }
        Ok(instantiated)
    }

    /// Retrieve the instantiated type for a declared generic, falling back when unresolved.
    fn instantiated_type_for_generic(
        generic_id: usize,
        instantiated_generic_variables: &[(usize, CoreType)],
        fallback: CoreType,
    ) -> CoreType {
        for entry in instantiated_generic_variables {
            if entry.0 == generic_id {
                return entry.1.clone();
            }
        }
        fallback
    }

    /// Add constraints introduced by explicit generic call arguments.
    fn add_explicit_generic_constraints(
        &mut self,
        generic_params: &[GenericTypeParameter],
        instantiated_generic_variables: &[(usize, CoreType)],
        explicit_generic_args: &[Type],
        local_inference: &mut Substitution,
    ) -> Result<(), TypeError> {
        for (declared_generic, explicit_ast_type) in
            generic_params.iter().zip(explicit_generic_args.iter())
        {
            let explicit_core_type = self.native_annotation_type(explicit_ast_type)?;
            if declared_generic.name == crate::type_system::async_types::channels::PAYLOAD {
                self.check_channel_payload(&explicit_core_type, explicit_ast_type.span())?;
            }
            let target_generic_type = Self::instantiated_type_for_generic(
                declared_generic.type_var.id,
                instantiated_generic_variables,
                CoreType::Variable(declared_generic.type_var.clone()),
            );
            // Destructuring exposes the endpoint to method resolution before
            // the global solver runs. Freeze its actual packet layout now.
            if declared_generic.name == crate::type_system::async_types::channels::PAYLOAD {
                *local_inference = self.unify(
                    &target_generic_type,
                    &explicit_core_type,
                    None,
                    Some(explicit_ast_type.span()),
                )?;
            }
            self.add_constraint(TypeConstraint::equality(
                target_generic_type,
                explicit_core_type,
                None,
                Some(explicit_ast_type.span()),
            ));
        }
        Ok(())
    }

    /// Add constraints declared on generic parameters at definition sites.
    fn add_declared_generic_constraints(
        &mut self,
        generic_params: &[GenericTypeParameter],
        instantiated_generic_variables: &[(usize, CoreType)],
        span: Span,
    ) {
        for declared_generic in generic_params {
            for required_constraint in &declared_generic.constraints {
                let target_generic_type = Self::instantiated_type_for_generic(
                    declared_generic.type_var.id,
                    instantiated_generic_variables,
                    CoreType::Variable(declared_generic.type_var.clone()),
                );
                self.add_constraint(TypeConstraint::equality(
                    target_generic_type,
                    required_constraint.clone(),
                    None,
                    Some(span),
                ));
            }
        }
    }

    /// Resolve the first declared constraint target for a variable parameter.
    fn resolve_constrained_target(
        param_type: &CoreType,
        generic_params: &[GenericTypeParameter],
        instantiated_generic_variables: &[(usize, CoreType)],
    ) -> Option<CoreType> {
        let CoreType::Variable(ref param_var) = *param_type else {
            return None;
        };

        for declared_generic in generic_params {
            let maybe_instantiated = Self::instantiated_type_for_generic(
                declared_generic.type_var.id,
                instantiated_generic_variables,
                CoreType::Variable(declared_generic.type_var.clone()),
            );
            if let CoreType::Variable(ref instantiated_var) = maybe_instantiated {
                if instantiated_var.id == param_var.id {
                    return declared_generic.constraints.first().cloned();
                }
            }
        }

        None
    }

    /// Resolve a call-site return variable to the first declared generic constraint.
    fn resolve_return_constraint_type(
        return_var_id: usize,
        generic_params: &[GenericTypeParameter],
        instantiated_generic_variables: &[(usize, CoreType)],
    ) -> Option<CoreType> {
        for declared_generic in generic_params {
            let maybe_instantiated = Self::instantiated_type_for_generic(
                declared_generic.type_var.id,
                instantiated_generic_variables,
                CoreType::Variable(declared_generic.type_var.clone()),
            );
            if let CoreType::Variable(ref instantiated_var) = maybe_instantiated {
                if instantiated_var.id == return_var_id {
                    return declared_generic.constraints.first().cloned();
                }
            }
        }

        None
    }

    /// Allows `join_path_components` to accept `FilesystemPath[]` where `string[]` is expected.
    #[expect(
        clippy::needless_borrowed_reference,
        reason = "borrowed core-type matching avoids the repo's pattern-type-mismatch lint"
    )]
    fn is_join_path_components_path_array_bridge(
        callee: &Expr,
        param_type: &CoreType,
        arg_type: &CoreType,
    ) -> bool {
        if let Expr::Identifier { ref name, .. } = *callee {
            if name == "join_path_components" {
                return match (param_type, arg_type) {
                    (&CoreType::Array(ref param_inner), &CoreType::Array(ref arg_inner)) => {
                        matches!(
                            (param_inner.as_ref(), arg_inner.as_ref()),
                            (
                                &CoreType::String,
                                &CoreType::Generic { name: ref arg_name, .. }
                            ) if arg_name == "FilesystemPath"
                        )
                    }
                    _ => false,
                };
            }
        }
        false
    }

    /// Determine whether a core type includes one or more type variables.
    pub(super) fn core_type_contains_variable(core_type: &CoreType) -> bool {
        match *core_type {
            CoreType::Variable(_) => true,
            CoreType::Array(ref element_type) => Self::core_type_contains_variable(element_type),
            CoreType::Function {
                ref parameters,
                ref return_types,
                ref error_types,
                ..
            } => {
                parameters.iter().any(Self::core_type_contains_variable)
                    || return_types.iter().any(Self::core_type_contains_variable)
                    || error_types.iter().any(Self::core_type_contains_variable)
            }
            CoreType::Generic { ref type_args, .. } => {
                type_args.iter().any(Self::core_type_contains_variable)
            }
            _ => false,
        }
    }
}
