//! Task managers remain cold through delivery. Registration attaches one
//! manager to the lexical owner. Only close may consume that membership.
use super::{CodegenContext, CodegenEnv, CodegenError, cold, declare, shield};
use crate::ast::Expr;
use crate::codegen::expressions;
use crate::type_system::{async_types, types::CoreType};
use inkwell::{
    AddressSpace,
    values::{BasicValueEnum, PointerValue},
};

/// Evaluate the limit once. A literal validated by the checker uses the
/// same runtime packet, with an infallible pointer prefix.
pub(in crate::codegen) fn acquire<'ctx>(
    cg: &CodegenContext<'ctx>,
    env: &mut CodegenEnv<'ctx>,
    args: &[Expr],
) -> Result<BasicValueEnum<'ctx>, CodegenError> {
    let [ref limit] = *args else {
        return Err(CodegenError::new("missing group limit"));
    };
    let word = cg.context.i32_type();
    let value = if let Some(n) = async_types::limits::constant_limit(limit) {
        word.const_int(
            u64::try_from(n)
                .map_err(|err| CodegenError::new(format!("invalid group limit: {err}")))?,
            false,
        )
    } else {
        expressions::codegen_expression(cg, env, limit, Some(&CoreType::Int32))?.into_int_value()
    };
    let raw = cg.context.i8_type().ptr_type(AddressSpace::default());
    let open = declare(
        &cg.module,
        "opal_std_group_acquire",
        raw.fn_type(&[word.into()], false),
    );
    cg.builder
        .build_call(open, &[value.into()], "group.acquire")?
        .try_as_basic_value()
        .basic()
        .ok_or_else(|| CodegenError::new("missing group acquisition"))
}

/// No poll can intervene between adopting the delivered handle and recording
/// its cleanup action. A displaced success is still cold and needs no join.
pub(in crate::codegen) fn transfer<'ctx>(
    cg: &CodegenContext<'ctx>,
    handle: PointerValue<'ctx>,
    register: bool,
) -> Result<(), CodegenError> {
    let name = if register {
        "opal_std_group_register"
    } else {
        "opal_async_drop_cold"
    };
    let action = declare(
        &cg.module,
        name,
        cg.context
            .void_type()
            .fn_type(&[handle.get_type().into()], false),
    );
    cg.builder.build_call(action, &[handle.into()], "")?;
    Ok(())
}

/// The manager stays attached through this suspension, including on stop.
/// The runtime moves its one remaining checked error before freeing it.
pub(in crate::codegen) fn close<'ctx>(
    cg: &CodegenContext<'ctx>,
    handle: PointerValue<'ctx>,
    primary: Option<PointerValue<'ctx>>,
) -> Result<PointerValue<'ctx>, CodegenError> {
    let raw = cg.context.i8_type().ptr_type(AddressSpace::default());
    let b = &cg.builder;
    let error = if let Some(slot) = primary {
        b.build_load(slot, "group.body.error")?.into_pointer_value()
    } else {
        raw.const_null()
    };
    let begin = declare(
        &cg.module,
        "opal_std_group_begin_close",
        cg.context
            .void_type()
            .fn_type(&[raw.into(), raw.into()], false),
    );
    let wait = declare(
        &cg.module,
        cold::WAIT,
        cg.context.void_type().fn_type(&[raw.into()], false),
    );
    let finish = declare(
        &cg.module,
        "opal_std_group_end_close",
        raw.fn_type(&[raw.into()], false),
    );
    shield(cg, true)?;
    b.build_call(begin, &[handle.into(), error.into()], "")?;
    b.build_call(wait, &[handle.into()], "")?;
    let joined = cg
        .context
        .append_basic_block(expressions::current_function(cg)?, "group.joined");
    b.build_unconditional_branch(joined)?;
    b.position_at_end(joined);
    let result = b
        .build_call(finish, &[handle.into()], "group.close.error")?
        .try_as_basic_value()
        .basic()
        .ok_or_else(|| CodegenError::new("missing group close result"))?;
    shield(cg, false)?;
    Ok(result.into_pointer_value())
}
