//! Return statement helpers shared by control-flow lowering.
//!
//! These routines keep the main control-flow module focused on block emission
//! while concentrating return-value transfer and error-wrapper inspection here.

extern crate alloc;

use crate::ast::{Expr, LabeledValue};
use crate::codegen::binding_store::{
    Ownership, hold_managed_initializer, result_ownership, retain_new_binding_value_if_needed,
};
use crate::codegen::context::CodegenContext;
use crate::codegen::error::CodegenError;
use crate::codegen::error_abi::is_error_abi_struct_type;
use crate::codegen::expressions::{CodegenEnv, codegen_expression};
use crate::type_system::rc_analysis::ReuseSources;
use crate::type_system::types::CoreType;
use alloc::string::String;
use alloc::vec::Vec;
use inkwell::basic_block::BasicBlock;
use inkwell::types::StructType;
use inkwell::values::{BasicValueEnum, FunctionValue};

/// Collect identifier names whose bindings are transferred directly by a return.
pub(crate) fn collect_transferred_return_identifier_names(values: &[LabeledValue]) -> Vec<String> {
    values
        .iter()
        .filter(|value| value.label != "err")
        .filter_map(|value| match value.value.clone() {
            Expr::Identifier { name, .. } => Some(name),
            _ => None,
        })
        .collect::<Vec<_>>()
}

/// Lower all return operands without prematurely transferring any owner.
/// Earlier operands survive later effects, and propagation releases an already
/// evaluated prefix through its provisional scope.
pub(super) fn lower_return_operands<'context>(
    codegen: &CodegenContext<'context>,
    env: &mut CodegenEnv<'context>,
    values: &[LabeledValue],
    types: &[CoreType],
    reuse: ReuseSources<'_, '_>,
) -> Result<(Vec<BasicValueEnum<'context>>, Vec<String>), CodegenError> {
    if let &[ref value] = values {
        // A forwarded packet is one expression, not one success. Giving it
        // the first field's expected type can trigger scalar coercions.
        let ty = match types {
            &[ref only] => Some(only),
            _ => None,
        };
        let expr = &value.value;
        let result = lower_return_operand(codegen, env, expr, ty, reuse)?;
        retain_borrowed_return(codegen, env, ty, expr, result)?;
        return Ok((
            alloc::vec![result],
            collect_transferred_return_identifier_names(values),
        ));
    }
    env.enter_operand_scope();
    let mut results = Vec::with_capacity(values.len());
    for (index, value) in values.iter().enumerate() {
        let expr = &value.value;
        let ty = types.get(index).cloned().unwrap_or_else(|| {
            crate::codegen::statements::inference::infer_core_type_from_expr(codegen, env, expr)
        });
        // An owner may be last read by a later operand, so only use donors
        // known dead before this statement's entire operand sequence starts.
        let result = lower_return_operand(
            codegen,
            env,
            expr,
            Some(&ty),
            ReuseSources {
                before: reuse.before,
                after: &[],
            },
        )?;
        let retain = result_ownership(codegen, env, expr, &ty) == Ownership::Borrowed;
        hold_managed_initializer(codegen, env, &ty, result, retain)?;
        results.push(result);
    }
    env.finish_construction(codegen)?;
    Ok((results, Vec::new()))
}

/// Apply the same layout and donor checks as a local initializer.
fn lower_return_operand<'context>(
    codegen: &CodegenContext<'context>,
    env: &mut CodegenEnv<'context>,
    expr: &Expr,
    ty: Option<&CoreType>,
    reuse: ReuseSources<'_, '_>,
) -> Result<BasicValueEnum<'context>, CodegenError> {
    if let Some(core_type) = ty {
        crate::codegen::statements::codegen_initializer(codegen, env, expr, core_type, reuse, None)
    } else {
        codegen_expression(codegen, env, expr, None)
    }
}

/// A single returned projection needs its own reference; a local can transfer its slot.
fn retain_borrowed_return<'context>(
    codegen: &CodegenContext<'context>,
    env: &CodegenEnv<'context>,
    core_type: Option<&CoreType>,
    expression: &Expr,
    value: BasicValueEnum<'context>,
) -> Result<(), CodegenError> {
    let Some(core_type) = core_type else {
        return Ok(());
    };
    if result_ownership(codegen, env, expression, core_type) != Ownership::Borrowed {
        return Ok(());
    }
    if let Expr::Identifier { ref name, .. } = *expression {
        let local_owner = env.scope_stack.iter().any(|scope| scope.contains(name));
        if local_owner {
            return Ok(());
        }
    }
    retain_new_binding_value_if_needed(codegen, core_type, value)
}

/// Return the active function's error ABI return type when it has one.
pub(crate) fn current_error_return_type<'context>(
    codegen_context: &CodegenContext<'context>,
    env: &CodegenEnv<'context>,
) -> Result<Option<StructType<'context>>, CodegenError> {
    // An ordinary Pair ending in a pointer has the same shape as an error ABI.
    if env.declared_fallibility() == Some(false) {
        return Ok(None);
    }
    let function = current_function(codegen_context)?;
    let Some(return_type) = codegen_context.application_return_type(function) else {
        return Ok(None);
    };
    if !return_type.is_struct_type() {
        return Ok(None);
    }

    let struct_type = return_type.into_struct_type();
    if is_error_abi_struct_type(struct_type) {
        Ok(Some(struct_type))
    } else {
        Ok(None)
    }
}

/// Extract the wrapped error variant for a guard-wrapper constructor if present.
pub(crate) fn extract_guard_wrapper_error_variant<'context>(
    codegen_context: &CodegenContext<'context>,
    env: &mut CodegenEnv<'context>,
    expr: &Expr,
) -> Result<Option<String>, CodegenError> {
    let Expr::Constructor { callee, fields, .. } = expr.clone() else {
        return Ok(None);
    };

    let Some(source_field) = fields.iter().find(|field| field.name == "source") else {
        return Ok(None);
    };

    let Expr::Identifier { name, .. } = source_field.value.clone() else {
        return Ok(None);
    };

    let Some(active_guard_error_slot) = env.current_guard_error_slot() else {
        return Ok(None);
    };
    let Some(source_binding) = env.variables.get(name.as_str()) else {
        return Ok(None);
    };
    if source_binding.alloca != active_guard_error_slot {
        return Ok(None);
    }

    for field in fields {
        if field.name == "source" {
            continue;
        }
        super::statements::codegen_discarded_expression(codegen_context, env, &field.value)?;
    }

    Ok(Some(extract_error_variant_name(callee.as_ref())?))
}

/// Extract a variant name from an error return expression.
pub(crate) fn extract_error_variant_name(expr: &Expr) -> Result<String, CodegenError> {
    match expr.clone() {
        Expr::Identifier { name, .. } => Ok(name),
        Expr::Member { member, .. } => Ok(member),
        Expr::Constructor { fields, .. } if !fields.is_empty() => {
            Err(CodegenError::new(String::from(
                "payload-bearing error variants not yet supported in user-defined functions",
            )))
        }
        Expr::Constructor { callee, .. } => extract_error_variant_name(callee.as_ref()),
        _ => Err(CodegenError::new(String::from(
            "error returns must use `return err: VariantName`",
        ))),
    }
}

/// Return the function that owns the current insertion block.
fn current_function<'context>(
    codegen_context: &CodegenContext<'context>,
) -> Result<FunctionValue<'context>, CodegenError> {
    codegen_context
        .builder
        .get_insert_block()
        .and_then(BasicBlock::get_parent)
        .ok_or_else(|| CodegenError::new(String::from("codegen currently has no active function")))
}
