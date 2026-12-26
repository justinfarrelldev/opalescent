//! Error propagation helpers for call lowering.

use super::functions_call_helpers::current_function;
use super::using_cleanup::emit_cleanup_aware_error_return;
use crate::ast::Expr;
use crate::codegen::context::CodegenContext;
use crate::codegen::error::CodegenError;
use crate::codegen::error_abi::attach_error_cause;
use crate::codegen::expressions::{CodegenEnv, codegen_expression};
use inkwell::values::{BasicValue, BasicValueEnum, PointerValue};

/// A borrowed error identity or a pair of static names. Materialize the
/// latter only on the failure edge: a requested cause may span suspension,
/// cancellation or a successful call that never consumes it.
pub(in crate::codegen) struct ErrorOperand<'ctx> {
    name: PointerValue<'ctx>,
    family: Option<PointerValue<'ctx>>,
}

impl<'ctx> ErrorOperand<'ctx> {
    fn capture(&self, cg: &CodegenContext<'ctx>) -> Result<PointerValue<'ctx>, CodegenError> {
        let ptr = self.name.get_type();
        let call = if let Some(family) = self.family {
            let abi = ptr.fn_type(&[ptr.into(), ptr.into()], false);
            let source = crate::codegen::suspension::declare(&cg.module, "opal_error_source", abi);
            cg.builder
                .build_call(source, &[self.name.into(), family.into()], "error.source")?
        } else {
            let abi = ptr.fn_type(&[ptr.into()], false);
            let capture =
                crate::codegen::suspension::declare(&cg.module, "opal_string_capture", abi);
            cg.builder
                .build_call(capture, &[self.name.into()], "error.forward")?
        };
        Ok(call
            .try_as_basic_value()
            .basic()
            .ok_or_else(|| CodegenError::new("missing error identity"))?
            .into_pointer_value())
    }
}

/// Lower an expression that must produce an error pointer.
pub(in crate::codegen) fn lower_error_pointer_expression<'context>(
    codegen_context: &CodegenContext<'context>,
    env: &mut CodegenEnv<'context>,
    expr: &Expr,
    role: &str,
) -> Result<ErrorOperand<'context>, CodegenError> {
    let value = codegen_expression(codegen_context, env, expr, None)?;
    if value.is_pointer_value() {
        if let Some(name) = constructed_variant(codegen_context, env, expr, value)? {
            return Ok(name);
        }
        return Ok(ErrorOperand {
            name: value.into_pointer_value(),
            family: None,
        });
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
) -> Result<Option<ErrorOperand<'ctx>>, CodegenError> {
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
    let family = cg
        .builder
        .build_global_string_ptr(env.adt_layout_key(name), "error.family")?
        .as_pointer_value();
    Ok(Some(ErrorOperand {
        name: selected,
        family: Some(family),
    }))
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
    requested_cause: Option<ErrorOperand<'context>>,
) -> Result<BasicValueEnum<'context>, CodegenError> {
    let primary_error =
        lower_error_pointer_expression(codegen_context, env, error_expr, "propagate primary")?;
    let primary_error = primary_error.capture(codegen_context)?;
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
    cause: Option<ErrorOperand<'context>>,
) -> Result<PointerValue<'context>, CodegenError> {
    cause.map_or(Ok(primary), |cause_value| {
        let captured = cause_value.capture(codegen_context)?;
        let attached = attach_error_cause(codegen_context, env, primary, captured)?;
        crate::codegen::string_ownership::emit_string_release_pointer(
            codegen_context,
            captured,
            "error.cause",
        )?;
        crate::codegen::string_ownership::emit_string_release_pointer(
            codegen_context,
            primary,
            "error.original",
        )?;
        Ok(attached)
    })
}
