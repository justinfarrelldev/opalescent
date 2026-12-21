//! A scalar scan borrows a live receiver and cannot suspend. The C loop
//! stops on an inherited cancellation but never unwinds through native code.
//! Callers must retire unregistered temporaries before `after_helper`.
use super::{CodegenContext, CodegenError, can_unwind, declare};
use crate::codegen::expressions::current_function;
use inkwell::values::{BasicValueEnum, IntValue, PointerValue};

/// Passing the poll explicitly keeps the standalone string runtime independent
/// of the executor and lets virtual tests expire a particular scan chunk.
fn poll_callback<'ctx>(ctx: &CodegenContext<'ctx>) -> PointerValue<'ctx> {
    let signature = ctx.context.i32_type().fn_type(&[], false);
    declare(&ctx.module, "opal_async_helper_poll", signature)
        .as_global_value()
        .as_pointer_value()
}

/// The caller already checked the scalar index and rooted its receiver.
/// A stopped seek returns null, never a partially allocated scalar.
pub(in crate::codegen) fn string_index<'ctx>(
    ctx: &CodegenContext<'ctx>,
    env: &mut super::CodegenEnv<'ctx>,
    text: PointerValue<'ctx>,
    index: IntValue<'ctx>,
    name: &str,
) -> Result<BasicValueEnum<'ctx>, CodegenError> {
    let poll = poll_callback(ctx);
    let signature = text.get_type().fn_type(
        &[
            text.get_type().into(),
            index.get_type().into(),
            poll.get_type().into(),
        ],
        false,
    );
    let seek = declare(&ctx.module, "opal_std_string_index_chunked", signature);
    let result = ctx.builder.build_call(
        seek,
        &[text.into(), index.into(), poll.into()],
        &env.next_name(name),
    )?;
    super::after_helper(ctx, env)?;
    result
        .try_as_basic_value()
        .basic()
        .ok_or_else(|| CodegenError::new("string_index returned no value"))
}

/// Select the poll-free ABI for ordinary functions and a bounded scan for
/// scheduler-reachable code. Both return the same Unicode scalar count.
pub(in crate::codegen) fn string_length<'ctx>(
    ctx: &CodegenContext<'ctx>,
    receiver: BasicValueEnum<'ctx>,
) -> Result<BasicValueEnum<'ctx>, CodegenError> {
    let result = if can_unwind(current_function(ctx)?) {
        let poll = poll_callback(ctx);
        let signature = ctx
            .context
            .i64_type()
            .fn_type(&[receiver.get_type().into(), poll.get_type().into()], false);
        let scan = declare(&ctx.module, "opal_std_string_length_chunked", signature);
        ctx.builder
            .build_call(scan, &[receiver.into(), poll.into()], "string.length")?
    } else {
        let function =
            crate::codegen::functions_stdlib::declare_stdlib_function(ctx, "string_length")
                .ok_or_else(|| CodegenError::new("string_length declaration missing"))?;
        ctx.builder
            .build_call(function, &[receiver.into()], "string.length")?
    };
    result
        .try_as_basic_value()
        .basic()
        .ok_or_else(|| CodegenError::new("string_length returned no value"))
}
