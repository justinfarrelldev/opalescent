//! Supervised failures bypass the interrupted expression, including guards.
//! Delivery happens on the verified unwind edge, never inside a primitive or
//! while a provisional operand is still outside the ownership schedule.
use super::{CodegenContext, CodegenEnv, CodegenError, cold, declare, needs_frame};
use crate::ast::{AstNode, Expr};
use crate::codegen::{
    control_flow_return, error_abi, expressions::current_function, functions_call,
};
use crate::type_system::types::CoreType;
use inkwell::{
    AddressSpace,
    values::{BasicValueEnum, PointerValue},
};

/// Only checked async signatures have an application error field. Never
/// infer one from an unrelated aggregate that happens to end in a pointer.
const FALLIBLE: &str = "opal.async.fallible";

/// Mark the resumer, not its infallible cold factory or a test abort.
pub(in crate::codegen) fn mark_fallible(
    cg: &CodegenContext<'_>,
    function: inkwell::values::FunctionValue<'_>,
) {
    function.add_attribute(
        inkwell::attributes::AttributeLoc::Function,
        cg.context.create_string_attribute(FALLIBLE, ""),
    );
}

/// Attach failures from the just-completed join before wrapping a native
/// outcome. The other fields may be undef on failure; never extract them.
pub(in crate::codegen) fn finish_return<'ctx>(
    cg: &CodegenContext<'ctx>,
    function: inkwell::values::FunctionValue<'ctx>,
    value: Option<BasicValueEnum<'ctx>>,
) -> Result<Option<BasicValueEnum<'ctx>>, CodegenError> {
    if function
        .get_string_attribute(inkwell::attributes::AttributeLoc::Function, FALLIBLE)
        .is_none()
    {
        return Ok(value);
    }
    let packet = value
        .ok_or_else(|| CodegenError::new("missing fallible async packet"))?
        .into_struct_value();
    let index = error_abi::error_field_index(packet.get_type().count_fields());
    let error = cg
        .builder
        .build_extract_value(packet, index, "outgoing.error")?
        .into_pointer_value();
    joined_abort(cg, Some(error), None)?;
    let owned = attach_joined(cg, error)?;
    let result = cg
        .builder
        .build_insert_value(packet, owned, index, "joined.packet")?;
    Ok(Some(result.into_struct_value().into()))
}

/// Transfer the staged child notes into a private primary identity. The
/// runtime consumes the notes, so final publication cannot attach them twice.
pub(in crate::codegen) fn attach_joined<'ctx>(
    cg: &CodegenContext<'ctx>,
    error: PointerValue<'ctx>,
) -> Result<BasicValueEnum<'ctx>, CodegenError> {
    let ptr = error.get_type();
    let finish = declare(
        &cg.module,
        "opal_async_finish_error",
        ptr.fn_type(&[ptr.into()], false),
    );
    cg.builder
        .build_call(finish, &[error.into()], "joined.error")?
        .try_as_basic_value()
        .basic()
        .ok_or_else(|| CodegenError::new("missing joined error"))
}

/// Consume the joined failure only after all native lexical cleanup. A
/// directly observed assertion already owns the outgoing failure channel.
pub(in crate::codegen) fn take_joined_failure<'ctx>(
    cg: &CodegenContext<'ctx>,
    already_aborted: bool,
) -> Result<inkwell::values::IntValue<'ctx>, CodegenError> {
    let ctx = cg.context;
    let take = declare(
        &cg.module,
        "opal_async_take_joined_failure",
        ctx.i64_type().fn_type(&[ctx.i32_type().into()], false),
    );
    let flag = ctx.i32_type().const_int(u64::from(already_aborted), false);
    Ok(cg
        .builder
        .build_call(take, &[flag.into()], "joined.assertion")?
        .try_as_basic_value()
        .basic()
        .ok_or_else(|| CodegenError::new("missing joined assertion status"))?
        .into_int_value())
}

/// A disposed started child can have failed a native assertion while its
/// owner was unwinding. Publish only the native abort, never a simultaneous
/// cancellation or an application result. Normal success has no unread jobs.
pub(super) fn joined_abort<'ctx>(
    cg: &CodegenContext<'ctx>,
    outgoing: Option<PointerValue<'ctx>>,
    staged: Option<(BasicValueEnum<'ctx>, &[CoreType])>,
) -> Result<(), CodegenError> {
    let function = current_function(cg)?;
    let Some(outcome) = cg.native_function_outcome(function) else {
        return Ok(());
    };
    let ctx = cg.context;
    let b = &cg.builder;
    let failure = take_joined_failure(cg, false)?;
    let abort = ctx.append_basic_block(function, "joined.abort");
    let resume = ctx.append_basic_block(function, "joined.normal");
    let ok = b.build_int_compare(
        inkwell::IntPredicate::EQ,
        failure,
        ctx.i64_type().const_zero(),
        "joined.ok",
    )?;
    b.build_conditional_branch(ok, resume, abort)?;
    b.position_at_end(abort);
    if let Some(error) = outgoing {
        crate::codegen::string_ownership::emit_string_release_pointer(cg, error, "joined.discard")?;
    }
    if let Some((packet, types)) = staged {
        super::completed::drop_success(cg, packet, types, false)?;
    }
    let aborted = outcome.build_aborted(cg, failure)?;
    b.build_return(Some(&aborted))?;
    b.position_at_end(resume);
    Ok(())
}

/// A fallible cold operation can be moved before admission. Record its
/// constructor while the source expression and provider image are available.
pub(in crate::codegen) fn constructed<'ctx>(
    cg: &CodegenContext<'ctx>,
    env: &CodegenEnv<'ctx>,
    expr: &Expr,
    result: BasicValueEnum<'ctx>,
) -> Result<(), CodegenError> {
    use crate::type_system::async_types;
    if !result.is_pointer_value() {
        return Ok(());
    }
    let ty = crate::codegen::statements::inference::infer_core_type_from_expr(cg, env, expr);
    if async_types::outcome(&ty).is_none_or(|(_, errors)| errors.is_empty())
        || async_types::is_started(&ty)
    {
        return Ok(());
    }
    let label = site(cg, env, expr, "construct")?;
    let ptr = label.get_type();
    let marker = declare(
        &cg.module,
        "opal_std_async_constructed",
        cg.context
            .void_type()
            .fn_type(&[ptr.into(), ptr.into()], false),
    );
    cg.builder
        .build_call(marker, &[result.into(), label.into()], "")?;
    Ok(())
}

/// Record a source location without copying argument literals into reports.
pub(super) fn site<'ctx>(
    cg: &CodegenContext<'ctx>,
    env: &CodegenEnv<'ctx>,
    expr: &Expr,
    action: &str,
) -> Result<PointerValue<'ctx>, CodegenError> {
    let description = if action.is_empty() {
        let function = current_function(cg)?;
        let name = function.get_name().to_string_lossy();
        env.native_source_label
            .clone()
            .unwrap_or_else(|| name.strip_prefix(cold::BODY).unwrap_or(&name).to_owned())
    } else {
        let target = match *expr {
            Expr::Call { ref callee, .. } => callee.as_ref(),
            _ => expr,
        };
        let operation = match *target {
            Expr::Identifier { ref name, .. } => {
                env.deferred_labels.get(name).unwrap_or(name).clone()
            }
            Expr::Member {
                ref object,
                ref member,
                ..
            } => match **object {
                Expr::Identifier { ref name, .. } => format!("{name}.{member}"),
                _ => member.clone(),
            },
            _ => "operation".to_owned(),
        };
        format!("{action} {operation}")
    };
    location(cg, env, expr.span(), &description)
}

/// Use the same location format for source operations and implicit waits.
pub(super) fn location<'ctx>(
    cg: &CodegenContext<'ctx>,
    env: &CodegenEnv<'ctx>,
    span: crate::token::Span,
    description: &str,
) -> Result<PointerValue<'ctx>, CodegenError> {
    let path = std::path::Path::new(&env.current_source_path);
    let file = if path.is_relative() && !env.current_source_path.is_empty() {
        &env.current_source_path
    } else {
        path.file_name()
            .and_then(std::ffi::OsStr::to_str)
            .unwrap_or("<source>")
    };
    let line = span.start.line;
    let text = site_label(file, line, description);
    Ok(cg
        .builder
        .build_global_string_ptr(&text, "async.site")?
        .as_pointer_value())
}

/// The runtime snapshots at most 448 bytes per site. Keep the filename
/// suffix and line number, even when the module or identifier is long.
fn site_label(file: &str, line: usize, description: &str) -> String {
    let label = format!("{file}:{line} — {description}");
    if label.len() <= 448 {
        return label;
    }
    let path = (file.len().saturating_sub(288)..=file.len())
        .find_map(|start| file.get(start..))
        .unwrap_or_default();
    let action = (0..=description.len().min(128))
        .rev()
        .find_map(|end| description.get(..end))
        .unwrap_or_default();
    let prefix = if path == file { "" } else { "…" };
    let suffix = if action == description { "" } else { "…" };
    format!("{prefix}{path}:{line} — {action}{suffix}")
}

/// The task's module is pinned through publication. On failure the runtime
/// copies all relevant site text into owned metadata before releasing it.
pub(in crate::codegen) fn record<'ctx>(
    cg: &CodegenContext<'ctx>,
    env: &CodegenEnv<'ctx>,
    expr: &Expr,
    wait: bool,
) -> Result<(), CodegenError> {
    if !needs_frame(current_function(cg)?) {
        return Ok(());
    }
    let (symbol, action) = if wait {
        ("opal_async_wait_site", "await")
    } else {
        ("opal_async_origin", "")
    };
    let label = site(cg, env, expr, action)?;
    let ty = cg
        .context
        .void_type()
        .fn_type(&[label.get_type().into()], false);
    cg.builder
        .build_call(declare(&cg.module, symbol, ty), &[label.into()], "")?;
    Ok(())
}

/// Derive the trailing error location from the target ABI, not host sizes.
pub(super) fn error_offset(
    cg: &CodegenContext<'_>,
    success: &[CoreType],
    errors: &[CoreType],
) -> Result<u64, CodegenError> {
    let packet = functions_call::build_function_type(cg, &[], success, errors)?
        .get_return_type()
        .ok_or_else(|| CodegenError::new("missing supervised packet"))?
        .into_struct_type();
    let field = error_abi::error_field_index(packet.count_fields());
    cg.target_machine
        .as_ref()
        .and_then(|machine| machine.get_target_data().offset_of_element(&packet, field))
        .ok_or_else(|| CodegenError::new("missing supervised packet layout"))
}

/// The consumer sees only the success prefix after a successful decision.
pub(super) fn attach<'ctx>(
    cg: &CodegenContext<'ctx>,
    env: &CodegenEnv<'ctx>,
    expr: &Expr,
    task: BasicValueEnum<'ctx>,
    success: &[CoreType],
    errors: &[CoreType],
) -> Result<(), CodegenError> {
    let offset = error_offset(cg, success, errors)?;
    let no_value = functions_call::build_function_type(cg, &[], success, &[])?
        .get_return_type()
        .is_none();
    let ctx = cg.context;
    let label = site(cg, env, expr, "start propagate")?;
    let ty = ctx.void_type().fn_type(
        &[
            task.get_type().into(),
            ctx.i64_type().into(),
            ctx.i32_type().into(),
            label.get_type().into(),
        ],
        false,
    );
    let register = declare(&cg.module, "opal_async_supervise", ty);
    cg.builder.build_call(
        register,
        &[
            task.into(),
            ctx.i64_type().const_int(offset, false).into(),
            ctx.i32_type().const_int(u64::from(no_value), false).into(),
            label.into(),
        ],
        "",
    )?;
    Ok(())
}

/// The lexical cleanup path has already retired every owner. Either move
/// the recorded error into the enclosing application ABI or continue with
/// inherited cancellation (which has no application packet at all).
pub(super) fn deliver<'ctx>(
    cg: &CodegenContext<'ctx>,
    env: &CodegenEnv<'ctx>,
) -> Result<(), CodegenError> {
    let Some(output) = control_flow_return::current_error_return_type(cg, env)? else {
        return Ok(());
    };
    let function = current_function(cg)?;
    let ctx = cg.context;
    let b = &cg.builder;
    let ptr = ctx.i8_type().ptr_type(AddressSpace::default());
    let take = declare(
        &cg.module,
        "opal_async_take_supervised",
        ptr.fn_type(&[], false),
    );
    let error = b
        .build_call(take, &[], "supervised.error")?
        .try_as_basic_value()
        .basic()
        .ok_or_else(|| CodegenError::new("missing supervision decision"))?
        .into_pointer_value();
    let propagate = ctx.append_basic_block(function, "supervised.failure");
    let cancel = ctx.append_basic_block(function, "inherited.stop");
    b.build_conditional_branch(b.build_is_null(error, "inherited")?, cancel, propagate)?;
    b.position_at_end(propagate);
    let packet = error_abi::build_error_aggregate_for_return_type(cg, output, error)?;
    cg.emit_application_return(Some(packet.into()))?;
    b.position_at_end(cancel);
    Ok(())
}
