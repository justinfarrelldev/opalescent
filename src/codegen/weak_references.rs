//! Lower weak-handle creation and the owned success edge of a weak guard.

use crate::ast::Expr;
use crate::codegen::binding_store::{
    release_binding_value_if_needed, retain_new_binding_value_if_needed,
};
use crate::codegen::context::CodegenContext;
use crate::codegen::error::CodegenError;
use crate::codegen::error_abi::build_error_return_type;
use crate::codegen::expressions::{
    CodegenEnv, codegen_expression, current_function, emit_trap_call,
};
use crate::codegen::expressions_array::infer_expression_core_type;
use crate::codegen::rc_emitter::RcEmitter;
use crate::type_system::heap_class::{HeapClass, classify_core_type, weak_target_type};
use crate::type_system::types::CoreType;
use inkwell::values::{BasicValue, BasicValueEnum};

/// Create an owned weak handle without retaining its referent.
pub(super) fn create<'context>(
    codegen: &CodegenContext<'context>,
    env: &mut CodegenEnv<'context>,
    arguments: &[Expr],
    expected: Option<&CoreType>,
) -> Result<BasicValueEnum<'context>, CodegenError> {
    if arguments.len() != 1 {
        return Err(CodegenError::new("weak_ref requires exactly one argument"));
    }
    let subject = &arguments[0];
    let subject_type = expected
        .and_then(weak_target_type)
        .cloned()
        .or_else(|| infer_expression_core_type(env, subject))
        .ok_or_else(|| CodegenError::new("cannot infer the weak reference target type"))?;
    if classify_core_type(&subject_type) != HeapClass::ReferenceCounted {
        return Err(CodegenError::new("weak_ref requires an RC-managed target"));
    }
    let value = codegen_expression(codegen, env, subject, Some(&subject_type))?;
    let emitter = RcEmitter::new(&codegen.builder, &codegen.module);
    let weak = if subject_type == CoreType::String {
        emitter.emit_weak_alloc_string(value.into_pointer_value())?
    } else {
        emitter.emit_weak_alloc(value.into_pointer_value())?
    };
    if owned_temporary(subject) {
        release_binding_value_if_needed(codegen, &subject_type, value, "weak reference temporary")?;
    }
    let parent = current_function(codegen)?;
    let fail = codegen
        .context
        .append_basic_block(parent, "weak.alloc.failed");
    let ready = codegen
        .context
        .append_basic_block(parent, "weak.alloc.ready");
    let is_null = codegen.builder.build_is_null(weak, "weak.alloc.is_null")?;
    codegen
        .builder
        .build_conditional_branch(is_null, fail, ready)?;
    codegen.builder.position_at_end(fail);
    emit_trap_call(codegen)?;
    codegen.builder.build_unreachable()?;
    codegen.builder.position_at_end(ready);
    Ok(weak.as_basic_value_enum())
}

/// Unlike an identifier or field, these expression roots produce an owned result.
fn owned_temporary(expr: &Expr) -> bool {
    match *expr {
        Expr::Array { .. }
        | Expr::Call { .. }
        | Expr::Index { .. }
        | Expr::StringInterpolation { .. } => true,
        Expr::Parenthesized { ref expr, .. } | Expr::Propagate { call: ref expr, .. } => {
            owned_temporary(expr)
        }
        _ => false,
    }
}

/// An expression-form guard transfers ownership even when its fallback reads a local.
pub(super) fn retain_fallback_if_borrowed<'context>(
    codegen: &CodegenContext<'context>,
    core_type: &CoreType,
    mut fallback: &Expr,
    value: BasicValueEnum<'context>,
) -> Result<(), CodegenError> {
    while let Expr::Parenthesized { ref expr, .. } = *fallback {
        fallback = expr;
    }
    if matches!(*fallback, Expr::Identifier { .. } | Expr::Member { .. }) {
        retain_new_binding_value_if_needed(codegen, core_type, value)?;
    }
    Ok(())
}

/// Produce the standard fallible value shape for a weak-valued guard subject.
pub(super) fn guard_subject<'context>(
    codegen: &CodegenContext<'context>,
    env: &mut CodegenEnv<'context>,
    mut expression: &Expr,
) -> Result<Option<(BasicValueEnum<'context>, CoreType)>, CodegenError> {
    while let Expr::Parenthesized { ref expr, .. } = *expression {
        expression = expr;
    }
    let Some(weak_type) = infer_expression_core_type(env, expression) else {
        return Ok(None);
    };
    let Some(target_type) = weak_target_type(&weak_type) else {
        return Ok(None);
    };
    let weak = codegen_expression(codegen, env, expression, Some(&weak_type))?.into_pointer_value();
    let emitter = RcEmitter::new(&codegen.builder, &codegen.module);
    let upgraded = emitter.emit_weak_upgrade(weak)?;
    // The C upgrade API only observes the pointer. The result owns a reference.
    // The single-threaded runtime prevents an intervening drop before the retain.
    retain_new_binding_value_if_needed(codegen, target_type, upgraded.as_basic_value_enum())?;
    let expired = codegen.builder.build_is_null(upgraded, "weak.expired")?;
    let expired_error = codegen
        .builder
        .build_global_string_ptr("WeakReferenceExpiredError", "weak.expired.error")?
        .as_pointer_value();
    let error = codegen.builder.build_select(
        expired,
        expired_error,
        expired_error.get_type().const_null(),
        "weak.error",
    )?;
    let result_type = build_error_return_type(codegen.context, Some(upgraded.get_type().into()));
    let with_value = codegen
        .builder
        .build_insert_value(result_type.get_undef(), upgraded, 0, "weak.result.value")?
        .into_struct_value();
    let with_error = codegen
        .builder
        .build_insert_value(with_value, error, 1, "weak.result.error")?
        .into_struct_value();
    Ok(Some((
        with_error.as_basic_value_enum(),
        target_type.clone(),
    )))
}
