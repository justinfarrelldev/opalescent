//! Error propagation helpers for call lowering.

use super::functions_call_helpers::current_function;
use super::using_cleanup::emit_cleanup_aware_error_return;
use crate::ast::Expr;
use crate::codegen::context::CodegenContext;
use crate::codegen::error::CodegenError;
use crate::codegen::error_abi::attach_error_cause;
use crate::codegen::expressions::{CodegenEnv, codegen_expression};
use inkwell::values::{BasicValue, BasicValueEnum, PointerValue};

/// Lower an expression that must produce an error pointer.
pub(in crate::codegen) fn lower_error_pointer_expression<'context>(
    codegen_context: &CodegenContext<'context>,
    env: &mut CodegenEnv<'context>,
    expr: &Expr,
    role: &str,
) -> Result<PointerValue<'context>, CodegenError> {
    let value = codegen_expression(codegen_context, env, expr, None)?;
    if value.is_pointer_value() {
        if let Some(name) = constructed_variant(codegen_context, env, expr, value)? {
            return Ok(name);
        }
        return Ok(value.into_pointer_value());
    }
    Err(CodegenError::new(format!(
        "{role} must lower to an error pointer"
    )))
}

/// A source enum is an RC-owned tagged payload, not an error string.
/// Borrow its discriminant while the slot is live and select a static name;
/// the caller owns the error identity independently of that payload.
fn constructed_variant<'ctx>(
    cg: &CodegenContext<'ctx>,
    env: &CodegenEnv<'ctx>,
    expr: &Expr,
    value: BasicValueEnum<'ctx>,
) -> Result<Option<PointerValue<'ctx>>, CodegenError> {
    let ty = crate::codegen::statements::inference::infer_core_type_from_expr(cg, env, expr);
    let crate::type_system::types::CoreType::Generic { ref name, .. } = ty else {
        return Ok(None);
    };
    let prefix = format!("{}.", env.adt_layout_key(name));
    let mut variants = env
        .adt_variant_discriminants
        .iter()
        .filter_map(|(key, tag)| key.strip_prefix(&prefix).map(|variant| (variant, *tag)));
    let Some((first, _)) = variants.next() else {
        return Ok(None);
    };
    let tag = crate::codegen::adt_metadata::variant_tag(cg, value)?;
    let mut selected = cg
        .builder
        .build_global_string_ptr(first, "error.variant")?
        .as_pointer_value();
    for (variant, index) in variants {
        let bits = crate::codegen::types::integer_literal_bits(index)
            .map_err(|error| CodegenError::new(error.to_string()))?;
        let constant = tag.get_type().const_int(bits, true);
        let matches = cg.builder.build_int_compare(
            inkwell::IntPredicate::EQ,
            tag,
            constant,
            "error.matches",
        )?;
        let text = cg
            .builder
            .build_global_string_ptr(variant, "error.variant")?
            .as_pointer_value();
        selected = cg
            .builder
            .build_select(matches, text, selected, "error.name")?
            .into_pointer_value();
    }
    if !crate::codegen::binding_store::value_expr_is_borrowed(env, expr) {
        crate::codegen::binding_store::release_binding_value_if_needed(
            cg,
            &ty,
            value,
            "constructed error operand",
        )?;
    }
    Ok(Some(selected))
}

/// Return whether an expression is a direct error value accepted by the checker.
pub(super) fn is_direct_error_value_expression(expr: &Expr) -> bool {
    match expr {
        Expr::Identifier { .. } => true,
        Expr::Parenthesized { expr, .. } | Expr::BorrowArgument { target: expr, .. } => {
            is_direct_error_value_expression(expr.as_ref())
        }
        _ => false,
    }
}

/// Lower `propagate error_value [cause cause_value]` to an immediate cleanup-aware return.
pub(super) fn propagate_error_value_return<'context>(
    codegen_context: &CodegenContext<'context>,
    env: &mut CodegenEnv<'context>,
    error_expr: &Expr,
    requested_cause: Option<PointerValue<'context>>,
) -> Result<BasicValueEnum<'context>, CodegenError> {
    let primary_error =
        lower_error_pointer_expression(codegen_context, env, error_expr, "propagate primary")?;
    // Retain a published identity, but materialize a selected enum literal
    // before its defining image or the original payload can be retired.
    let ptr = primary_error.get_type();
    let capture = crate::codegen::suspension::declare(
        &codegen_context.module,
        "opal_string_capture",
        ptr.fn_type(&[ptr.into()], false),
    );
    let primary_error = codegen_context
        .builder
        .build_call(capture, &[primary_error.into()], "error.forward")?
        .try_as_basic_value()
        .basic()
        .ok_or_else(|| CodegenError::new("missing forwarded error identity"))?
        .into_pointer_value();
    let forwarded_error =
        attach_requested_error_cause(codegen_context, env, primary_error, requested_cause)?;
    emit_cleanup_aware_error_return(
        codegen_context,
        env,
        current_function(codegen_context)?,
        Some(forwarded_error),
        &[],
    )?;
    Ok(codegen_context
        .context
        .struct_type(&[], false)
        .const_zero()
        .as_basic_value_enum())
}

/// Attach an optional cause to a primary error pointer.
pub(in crate::codegen) fn attach_requested_error_cause<'context>(
    codegen_context: &CodegenContext<'context>,
    env: &mut CodegenEnv<'context>,
    primary: PointerValue<'context>,
    cause: Option<PointerValue<'context>>,
) -> Result<PointerValue<'context>, CodegenError> {
    cause.map_or(Ok(primary), |cause_value| {
        let attached = attach_error_cause(codegen_context, env, primary, cause_value)?;
        crate::codegen::string_ownership::emit_string_release_pointer(
            codegen_context,
            primary,
            "error.original",
        )?;
        Ok(attached)
    })
}
