//! An eventually assertion in an async test is a repeated observation. The
//! expected value and deadline stay live across the delay and retry, while
//! the previous actual is retired before the next attempt, or on unwind.
use super::{CodegenContext, CodegenEnv, CodegenError, cold, declare, unwind};
use crate::codegen::expressions::current_function;
use inkwell::{AddressSpace, IntPredicate, values::IntValue};

/// Scheduler monotonic time, not the host's wall clock.
pub(in crate::codegen) fn now<'ctx>(
    cg: &CodegenContext<'ctx>,
) -> Result<IntValue<'ctx>, CodegenError> {
    let clock = declare(
        &cg.module,
        "opal_async_poll_now",
        cg.context.i64_type().fn_type(&[], false),
    );
    Ok(cg
        .builder
        .build_call(clock, &[], "expect.now")?
        .try_as_basic_value()
        .basic()
        .ok_or_else(|| CodegenError::new("missing scheduler clock"))?
        .into_int_value())
}

/// Wait for at most one retry interval. The private timer cannot fail: the
/// duration is clamped to [0,5] and the packet contains no managed fields.
pub(in crate::codegen) fn retry<'ctx>(
    cg: &CodegenContext<'ctx>,
    env: &mut CodegenEnv<'ctx>,
    deadline: IntValue<'ctx>,
    assertion: crate::token::Span,
) -> Result<IntValue<'ctx>, CodegenError> {
    let ctx = cg.context;
    let b = &cg.builder;
    let ptr = ctx.i8_type().ptr_type(AddressSpace::default());
    let delay = declare(
        &cg.module,
        "opal_async_poll_delay",
        ptr.fn_type(&[ctx.i64_type().into()], false),
    );
    let task = b
        .build_call(delay, &[deadline.into()], "expect.timer")?
        .try_as_basic_value()
        .basic()
        .ok_or_else(|| CodegenError::new("missing retry timer"))?;
    let action = ctx.void_type().fn_type(&[ptr.into()], false);
    let wait = declare(&cg.module, cold::WAIT, action);
    let resume = ctx.append_basic_block(current_function(cg)?, "expect.resume");
    let label = super::supervision::location(cg, env, assertion, "expect eventually")?;
    let mark = declare(&cg.module, "opal_async_wait_site", action);
    b.build_call(mark, &[label.into()], "")?;
    b.build_call(wait, &[task.into()], "")?;
    b.build_unconditional_branch(resume)?;
    b.position_at_end(resume);
    unwind::checkpoint(cg, env, Some(task))?;
    let take = declare(
        &cg.module,
        "opal_async_take",
        ptr.fn_type(&[ptr.into()], false),
    );
    let release = declare(&cg.module, "opal_async_release", action);
    b.build_call(take, &[task.into()], "")?;
    b.build_call(release, &[task.into()], "")?;
    unwind::checkpoint(cg, env, None)?;
    Ok(b.build_int_compare(IntPredicate::ULT, now(cg)?, deadline, "expect.can.retry")?)
}
