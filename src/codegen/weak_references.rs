//! Lower weak-handle creation and the owned success edge of a weak guard.

use crate::ast::Expr;
use crate::codegen::binding_store::{
    binding_requires_rc_cleanup, release_binding_value_if_needed,
    retain_new_binding_value_if_needed,
};
use crate::codegen::context::CodegenContext;
use crate::codegen::error::CodegenError;
use crate::codegen::error_abi::build_error_return_type;
use crate::codegen::expressions::{
    CodegenEnv, codegen_expression, current_function, emit_trap_call,
};
use crate::codegen::rc_emitter::RcEmitter;
use crate::codegen::statements::inference::infer_core_type_from_expr;
use crate::codegen::string_ownership::string_expr_needs_retain_at_ownership_boundary;
use crate::type_system::heap_class::weak_target_type;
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
        .unwrap_or_else(|| infer_core_type_from_expr(codegen, env, subject));
    if !binding_requires_rc_cleanup(codegen, &subject_type) {
        return Err(CodegenError::new("weak_ref requires an RC-managed target"));
    }
    let value = codegen_expression(codegen, env, subject, Some(&subject_type))?;
    let emitter = RcEmitter::new(&codegen.builder, &codegen.module);
    let weak = if subject_type == CoreType::String {
        emitter.emit_weak_alloc_string(value.into_pointer_value())?
    } else {
        emitter.emit_weak_alloc(value.into_pointer_value())?
    };
    if !string_expr_needs_retain_at_ownership_boundary(subject) {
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

/// An expression-form guard transfers ownership even when its fallback reads a local.
pub(super) fn retain_fallback_if_borrowed<'context>(
    codegen: &CodegenContext<'context>,
    core_type: &CoreType,
    fallback: &Expr,
    value: BasicValueEnum<'context>,
) -> Result<(), CodegenError> {
    if string_expr_needs_retain_at_ownership_boundary(fallback) {
        retain_new_binding_value_if_needed(codegen, core_type, value)?;
    }
    Ok(())
}

/// Lower a guard subject once; weak values get the same success/error ABI as calls.
pub(super) fn guard_subject<'context>(
    codegen: &CodegenContext<'context>,
    env: &mut CodegenEnv<'context>,
    expression: &Expr,
    expected: Option<&CoreType>,
) -> Result<(BasicValueEnum<'context>, Option<CoreType>), CodegenError> {
    let subject_type = infer_core_type_from_expr(codegen, env, expression);
    let target_type = weak_target_type(&subject_type);
    let lower_expected = target_type.map(|_| &subject_type).or(expected);
    let subject = codegen_expression(codegen, env, expression, lower_expected)?;
    let Some(target_type) = target_type else {
        return Ok((subject, None));
    };
    if subject.is_struct_value() {
        // A fallible call returning Weak<T> has a separate application error.
        // Bind the handle itself (with ownership), not the referent.
        return Ok((subject, Some(subject_type)));
    }
    let emitter = RcEmitter::new(&codegen.builder, &codegen.module);
    let upgraded = emitter.emit_weak_upgrade(subject.into_pointer_value())?;
    // The C upgrade API only observes the pointer. The result owns a reference.
    // The single-threaded runtime prevents an intervening drop before the retain.
    retain_new_binding_value_if_needed(codegen, target_type, upgraded.as_basic_value_enum())?;
    if !string_expr_needs_retain_at_ownership_boundary(expression) {
        release_binding_value_if_needed(codegen, &subject_type, subject, "temporary weak guard")?;
    }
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
    Ok((with_error.as_basic_value_enum(), Some(target_type.clone())))
}
