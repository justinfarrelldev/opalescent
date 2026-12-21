//! A scalar scan borrows a live receiver and cannot suspend. The C loop
//! stops on an inherited cancellation but never unwinds through native code.
//! Callers must retire unregistered temporaries before `after_helper`.
use super::{CodegenContext, CodegenError, can_unwind, declare};
use crate::codegen::expressions::current_function;
use inkwell::{AddressSpace, values::BasicValueEnum};

/// Select the poll-free ABI for ordinary functions and a bounded scan for
/// scheduler-reachable code. Both return the same Unicode scalar count.
pub(in crate::codegen) fn string_length<'ctx>(
    ctx: &CodegenContext<'ctx>,
    receiver: BasicValueEnum<'ctx>,
) -> Result<BasicValueEnum<'ctx>, CodegenError> {
    let result = if can_unwind(current_function(ctx)?) {
        let poll_type = ctx.context.i32_type().fn_type(&[], false);
        let poll = declare(&ctx.module, "opal_async_helper_poll", poll_type);
        let signature = ctx.context.i64_type().fn_type(
            &[
                receiver.get_type().into(),
                poll_type.ptr_type(AddressSpace::default()).into(),
            ],
            false,
        );
        let scan = declare(&ctx.module, "opal_string_length_chunked", signature);
        ctx.builder.build_call(
            scan,
            &[
                receiver.into(),
                poll.as_global_value().as_pointer_value().into(),
            ],
            "string.length",
        )?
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
