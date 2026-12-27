//! Fork cancellation while the exact lexical and operand cleanup prefix is
//! still in scope. Do not reconstruct it from frame offsets: demotion spills
//! are non-owning, a shadow can hide a still-owned slot, and later statements
//! may initialize additional owners. This edge has no application result.
use super::{CodegenContext, CodegenEnv, CodegenError, declare};
use crate::codegen::{
    expressions::current_function, scope_tracker::cleanup_return_scopes_preserving_codegen_env,
};
use inkwell::{IntPredicate, values::BasicValueEnum};

/// Replaced by a resumer terminal status after the application CFG is moved.
pub(super) const CANCEL_EXIT: &str = "__opal.cancel.exit";

/// On a wait, the child may already have transferred an actual result. Its
/// cancellation tag, not a nullable payload, decides whether to extract it.
/// A yield has no child, so it checks the current operation directly.
pub(super) fn checkpoint<'ctx>(
    cg: &CodegenContext<'ctx>,
    env: &mut CodegenEnv<'ctx>,
    child: Option<BasicValueEnum<'ctx>>,
) -> Result<(), CodegenError> {
    emit_checkpoint(cg, env, child, "opal_async_cancel_requested", None)
}

/// A failed pull has transferred its sole error share and released the
/// child. A stop already decided before this turn wins; report the error
/// as an unread child outcome, not as a cleanup failure or a new primary.
pub(super) fn failed_pull<'ctx>(
    cg: &CodegenContext<'ctx>,
    env: &mut CodegenEnv<'ctx>,
    error: inkwell::values::PointerValue<'ctx>,
    prior: BasicValueEnum<'ctx>,
) -> Result<(), CodegenError> {
    let resume = branch_on_stop(cg, None, "opal_async_stop_after_wait", None)?;
    super::completed::suppress_failure(cg, error, "opal_async_unread")?;
    super::completed::reporting_leave(cg, prior)?;
    cancel(cg, env, None, None)?;
    cg.builder.position_at_end(resume);
    super::completed::reporting_leave(cg, prior)
}

/// The helper retains its ordinary ABI. Only synchronous stack frames need
/// to forward the task-local stop bit; async bodies own the terminal edge.
const HELPER: &str = "opal.async.helper";

/// Mark the concrete source declaration, not a similarly named import.
pub(in crate::codegen) fn mark_helper(
    cg: &CodegenContext<'_>,
    function: inkwell::values::FunctionValue<'_>,
) {
    function.add_attribute(
        inkwell::attributes::AttributeLoc::Function,
        cg.context.create_string_attribute(HELPER, ""),
    );
}

/// Do not infer this from a symbol prefix shared with lifted functions.
pub(in crate::codegen) fn is_helper(function: inkwell::values::FunctionValue<'_>) -> bool {
    function
        .get_string_attribute(inkwell::attributes::AttributeLoc::Function, HELPER)
        .is_some()
}

/// Compiler-generated loops need the same provisional ownership as user loops.
pub(in crate::codegen) fn can_unwind(function: inkwell::values::FunctionValue<'_>) -> bool {
    super::needs_frame(function) || is_helper(function)
}

/// Check only the callee's decision. Polling the clock here could abandon
/// a real returned value before it has been registered with its caller.
pub(in crate::codegen) fn after_helper<'ctx>(
    cg: &CodegenContext<'ctx>,
    env: &mut CodegenEnv<'ctx>,
) -> Result<(), CodegenError> {
    // A shield masks every helper stop, including an inherited pending
    // unwind. Forking here would recursively duplicate the remaining actions.
    if env.cleanup.shielded() {
        return Ok(());
    }
    let function = current_function(cg)?;
    if super::needs_frame(function) {
        emit_checkpoint(cg, env, None, "opal_async_take_helper_stop", None)?;
    } else if is_helper(function) {
        emit_checkpoint(cg, env, None, "opal_async_helper_stopped", None)?;
    }
    Ok(())
}

/// Poll before evaluating an operand or publishing the iteration binding.
/// This does not return to the dispatcher or introduce a resume point.
pub(in crate::codegen) fn loop_checkpoint<'ctx>(
    cg: &CodegenContext<'ctx>,
    env: &mut CodegenEnv<'ctx>,
) -> Result<(), CodegenError> {
    poll_scope_exit(cg, env, None)
}

/// A nonterminal cleanup can finish with both a pending stop and a real
/// failure. Only the continuing edge may propagate the application error.
pub(in crate::codegen) fn poll_scope_exit<'ctx>(
    cg: &CodegenContext<'ctx>,
    env: &mut CodegenEnv<'ctx>,
    failure: Option<inkwell::values::PointerValue<'ctx>>,
) -> Result<(), CodegenError> {
    let function = current_function(cg)?;
    if can_unwind(function) {
        let poll = exit_poll(function, failure.is_some());
        emit_checkpoint(cg, env, None, poll, failure)?;
    }
    Ok(())
}

/// Declared failures belong to an explicitly cancelling observer even
/// when they occur on an inner scope exit, before the outer drain.
fn exit_poll(function: inkwell::values::FunctionValue<'_>, failed: bool) -> &'static str {
    if is_helper(function) {
        "opal_async_helper_poll"
    } else if failed {
        "opal_async_cleanup_stop"
    } else {
        "opal_async_loop_stop"
    }
}

/// The terminal drain has already retired every lexical owner. A stop
/// recorded under the shield displaces only the initialized return packet;
/// never revisit the compile-time scope stack preserved for sibling edges.
pub(in crate::codegen) fn poll_drained<'ctx>(
    cg: &CodegenContext<'ctx>,
    env: &CodegenEnv<'ctx>,
    failure: Option<inkwell::values::PointerValue<'ctx>>,
    staged: Option<(BasicValueEnum<'ctx>, &[crate::type_system::types::CoreType])>,
) -> Result<(), CodegenError> {
    let function = current_function(cg)?;
    if !can_unwind(function) {
        return Ok(());
    }
    let poll = exit_poll(function, failure.is_some());
    let resume = branch_on_stop(cg, None, poll, failure)?;
    if let Some((packet, types)) = staged {
        super::completed::drop_success(cg, packet, types, false)?;
    }
    finish_stop(cg, env)?;
    cg.builder.position_at_end(resume);
    // A lexical manager may have delivered a native assertion without a
    // stop or checked error. Only here do we still know the exact live
    // success layout, before it is wrapped as an application packet.
    if failure.is_none() && super::needs_frame(function) {
        super::supervision::joined_abort(cg, None, staged)?;
    }
    Ok(())
}

/// Build the same lexical unwind for resumptions and non-suspending polls.
fn emit_checkpoint<'ctx>(
    cg: &CodegenContext<'ctx>,
    env: &mut CodegenEnv<'ctx>,
    child: Option<BasicValueEnum<'ctx>>,
    poll: &str,
    failure: Option<inkwell::values::PointerValue<'ctx>>,
) -> Result<(), CodegenError> {
    let resume = branch_on_stop(cg, child, poll, failure)?;
    cancel(cg, env, child, None)?;
    cg.builder.position_at_end(resume);
    Ok(())
}

/// Leave the builder on the stop edge; the caller knows which owners remain.
fn branch_on_stop<'ctx>(
    cg: &CodegenContext<'ctx>,
    child: Option<BasicValueEnum<'ctx>>,
    poll: &str,
    failure: Option<inkwell::values::PointerValue<'ctx>>,
) -> Result<inkwell::basic_block::BasicBlock<'ctx>, CodegenError> {
    let ctx = cg.context;
    let builder = &cg.builder;
    let function = current_function(cg)?;
    let check = if let Some(task) = child {
        let ty = ctx.i32_type().fn_type(&[task.get_type().into()], false);
        let test = declare(&cg.module, "opal_async_child_cancelled", ty);
        builder.build_call(test, &[task.into()], "cancelled")?
    } else {
        let ty = ctx.i32_type().fn_type(&[], false);
        let test = declare(&cg.module, poll, ty);
        builder.build_call(test, &[], "cancel.requested")?
    };
    let flag = check
        .try_as_basic_value()
        .basic()
        .ok_or_else(|| CodegenError::new("missing cancellation state"))?
        .into_int_value();
    let stop = builder.build_int_compare(
        IntPredicate::NE,
        flag,
        ctx.i32_type().const_zero(),
        "should.unwind",
    )?;
    let unwind = ctx.append_basic_block(function, "cancel.unwind");
    let resume = ctx.append_basic_block(function, "resume.live");
    builder.build_conditional_branch(stop, unwind, resume)?;
    builder.position_at_end(unwind);
    if let Some(error) = failure {
        let ty = ctx.void_type().fn_type(&[error.get_type().into()], false);
        let report = declare(&cg.module, "opal_async_cancel_cleanup", ty);
        builder.build_call(report, &[error.into()], "")?;
    }
    Ok(resume)
}

/// The child has no outstanding packet. Release its frame before draining
/// the enclosing operand prefix and lexical bindings, exactly once.
pub(super) fn cancel<'ctx>(
    cg: &CodegenContext<'ctx>,
    env: &mut CodegenEnv<'ctx>,
    child: Option<BasicValueEnum<'ctx>>,
    late: Option<inkwell::values::PointerValue<'ctx>>,
) -> Result<(), CodegenError> {
    let ctx = cg.context;
    let builder = &cg.builder;
    if let Some(task) = child {
        let ty = ctx.void_type().fn_type(&[task.get_type().into()], false);
        let release = declare(&cg.module, "opal_async_release", ty);
        builder.build_call(release, &[task.into()], "")?;
    }
    // A stopped body has no primary application error. Its own declared
    // cleanups still have a checked failure channel on explicit cancellation.
    // The same accumulator sends independent siblings to the cancellation
    // report instead when an inherited stop or supervision won.
    if super::needs_frame(current_function(cg)?) && (late.is_some() || env.has_checked_cleanup(0)) {
        env.checked_stop(cg, late)?;
    } else {
        cleanup_return_scopes_preserving_codegen_env(cg, env, &[])?;
    }
    finish_stop(cg, env)
}

/// Helpers forward the task-local stop bit; only an async frame can publish cancellation.
fn finish_stop<'ctx>(
    cg: &CodegenContext<'ctx>,
    env: &CodegenEnv<'ctx>,
) -> Result<(), CodegenError> {
    let ctx = cg.context;
    let builder = &cg.builder;
    let function = current_function(cg)?;
    if is_helper(function) {
        if let Some(ty) = function.get_type().get_return_type() {
            builder.build_return(Some(&ty.const_zero()))?;
        } else {
            builder.build_return(None)?;
        }
        return Ok(());
    }
    super::supervision::joined_abort(cg, None, None)?;
    super::supervision::deliver(cg, env)?;
    let marker = declare(&cg.module, CANCEL_EXIT, ctx.void_type().fn_type(&[], false));
    builder.build_call(marker, &[], "")?;
    builder.build_unreachable()?;
    Ok(())
}
