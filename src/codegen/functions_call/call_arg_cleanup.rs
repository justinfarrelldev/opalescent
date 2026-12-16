extern crate alloc;

use crate::ast::Expr;
use crate::codegen::binding_store::{
    Ownership, binding_requires_rc_cleanup, initialize_binding_value, result_ownership,
};
use crate::codegen::context::CodegenContext;
use crate::codegen::error::CodegenError;
use crate::codegen::expressions::{CodegenEnv, VariableBinding, codegen_expression};
use crate::codegen::scope_tracker::{
    cleanup_scopes_to_depth_with_malloc_string_release, expr_requires_malloc_string_cleanup,
};
use crate::type_system::types::CoreType;
use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::vec::Vec;
use inkwell::values::BasicValueEnum;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum CallArgCleanupDisposition {
    Borrowed,
    CleanupByCaller,
    Transferred,
}

#[derive(Debug)]
pub(super) struct CallArgCleanupRecord {
    pub(super) binding_name: String,
    pub(super) disposition: CallArgCleanupDisposition,
}

fn direct_call_arg_requires_malloc_string_cleanup<'context>(
    codegen_context: &CodegenContext<'context>,
    env: &CodegenEnv<'context>,
    argument: &Expr,
) -> bool {
    match *argument {
        Expr::Identifier { .. } => false,
        Expr::StringInterpolation { .. } => true,
        Expr::BorrowArgument { ref target, .. } => {
            direct_call_arg_requires_malloc_string_cleanup(codegen_context, env, target.as_ref())
        }
        Expr::Parenthesized { ref expr, .. } => {
            direct_call_arg_requires_malloc_string_cleanup(codegen_context, env, expr.as_ref())
        }
        Expr::Propagate {
            ref call,
            ref cause,
            ..
        } => {
            direct_call_arg_requires_malloc_string_cleanup(codegen_context, env, call.as_ref())
                || cause.as_ref().is_some_and(|cause_expr| {
                    direct_call_arg_requires_malloc_string_cleanup(
                        codegen_context,
                        env,
                        cause_expr.as_ref(),
                    )
                })
        }
        _ => expr_requires_malloc_string_cleanup(codegen_context, env, argument, &BTreeMap::new()),
    }
}

fn call_argument_takes_owned_value(env: &CodegenEnv<'_>, callee: &Expr, arg_index: usize) -> bool {
    let &Expr::Identifier { ref name, .. } = callee else {
        return false;
    };
    let runtime_name = env
        .imported_functions
        .get(name.as_str())
        .map_or(name.as_str(), String::as_str);

    match (runtime_name, arg_index) {
        _ => false,
    }
}

fn call_arg_cleanup_disposition<'context>(
    codegen_context: &CodegenContext<'context>,
    env: &CodegenEnv<'context>,
    callee: &Expr,
    argument: &Expr,
    arg_index: usize,
) -> CallArgCleanupDisposition {
    if !direct_call_arg_requires_malloc_string_cleanup(codegen_context, env, argument) {
        return CallArgCleanupDisposition::Borrowed;
    }
    if call_argument_takes_owned_value(env, callee, arg_index) {
        return CallArgCleanupDisposition::Transferred;
    }
    CallArgCleanupDisposition::CleanupByCaller
}

fn register_call_arg_cleanup_binding<'context>(
    codegen_context: &CodegenContext<'context>,
    env: &mut CodegenEnv<'context>,
    value: BasicValueEnum<'context>,
    core_type: &CoreType,
    retain: bool,
) -> Result<String, CodegenError> {
    let binding_name = env.next_name("call.arg.cleanup");
    let alloca = codegen_context
        .builder
        .build_alloca(value.get_type(), binding_name.as_str())?;
    env.variables.insert(
        binding_name.clone(),
        VariableBinding {
            alloca,
            core_type: core_type.clone(),
            length: None,
            capacity: None,
            is_mutable: false,
        },
    );
    env.register_scope_binding(binding_name.as_str());
    initialize_binding_value(
        codegen_context,
        env,
        &binding_name,
        value,
        "call.arg.cleanup",
        retain,
    )?;
    Ok(binding_name)
}

pub(super) fn lower_call_argument<'context>(
    codegen_context: &CodegenContext<'context>,
    env: &mut CodegenEnv<'context>,
    callee: &Expr,
    arg_index: usize,
    argument: &Expr,
    expected_type: Option<&CoreType>,
    cleanup_records: &mut Vec<CallArgCleanupRecord>,
) -> Result<BasicValueEnum<'context>, CodegenError> {
    let lowered = codegen_expression(codegen_context, env, argument, expected_type)?;
    let inferred = crate::codegen::statements::inference::infer_core_type_from_expr(
        codegen_context,
        env,
        argument,
    );
    let lowered = crate::codegen::expressions::coerce_loaded_value_to_expected_type(
        codegen_context,
        lowered,
        &inferred,
        expected_type,
    )?;
    // A move into an argument is not yet a move into the callee. The
    // provisional slot belongs to this operand scope until every argument
    // has succeeded. A later propagation unwinds it; successful invocation
    // transfers it, including when the callee reports a native test abort.
    if crate::type_system::async_types::outcome(&inferred).is_some() {
        let binding_name =
            register_call_arg_cleanup_binding(codegen_context, env, lowered, &inferred, false)?;
        cleanup_records.push(CallArgCleanupRecord {
            binding_name,
            disposition: CallArgCleanupDisposition::Transferred,
        });
        return Ok(lowered);
    }
    let managed_type = expected_type
        .filter(|core| binding_requires_rc_cleanup(codegen_context, core))
        .or_else(|| binding_requires_rc_cleanup(codegen_context, &inferred).then_some(&inferred))
        .filter(|ty| {
            lowered.is_pointer_value()
                || (lowered.is_struct_value()
                    && crate::codegen::binding_store::inline_fields(ty).is_some())
        });
    // The callee takes its own reference at entry. Keep the evaluated
    // operand alive across later argument effects and the callee's entry.
    let (disposition, cleanup_type, retain) = managed_type.map_or_else(
        || {
            (
                call_arg_cleanup_disposition(codegen_context, env, callee, argument, arg_index),
                &CoreType::String,
                false,
            )
        },
        |core_type| {
            (
                CallArgCleanupDisposition::CleanupByCaller,
                core_type,
                result_ownership(codegen_context, env, argument, core_type) == Ownership::Borrowed,
            )
        },
    );
    if disposition != CallArgCleanupDisposition::Borrowed {
        let binding_name =
            register_call_arg_cleanup_binding(codegen_context, env, lowered, cleanup_type, retain)?;
        cleanup_records.push(CallArgCleanupRecord {
            binding_name,
            disposition,
        });
    }
    Ok(lowered)
}

pub(super) fn cleanup_call_argument_temporaries<'context>(
    codegen_context: &CodegenContext<'context>,
    env: &mut CodegenEnv<'context>,
    target_depth: usize,
    cleanup_records: &[CallArgCleanupRecord],
) -> Result<(), CodegenError> {
    let transferred_names = cleanup_records
        .iter()
        .filter(|record| record.disposition == CallArgCleanupDisposition::Transferred)
        .map(|record| record.binding_name.clone())
        .collect::<Vec<_>>();
    cleanup_scopes_to_depth_with_malloc_string_release(
        codegen_context,
        env,
        target_depth,
        transferred_names.as_slice(),
    )?;
    for binding_name in transferred_names {
        let _removed_binding = env.variables.remove(binding_name.as_str());
        let _removed_indices = env.variable_field_indices.remove(binding_name.as_str());
        let _removed_aliases = env.variable_field_aliases.remove(binding_name.as_str());
    }
    Ok(())
}
