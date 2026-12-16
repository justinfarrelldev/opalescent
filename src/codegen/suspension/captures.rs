//! Ownership before the first poll. Unwinding the creator must not execute
//! the child body. The generated destructor knows only the argument prefix;
//! the resumer's locals and terminal packet have never been initialized.
use super::{CodegenContext, CodegenError, declare, index};
use crate::codegen::binding_store::{binding_requires_rc_cleanup, release_binding_value_if_needed};
use crate::type_system::{async_types, types::CoreType};
use inkwell::{
    AddressSpace,
    module::Linkage,
    values::{BasicValueEnum, FunctionValue, PointerValue},
};

/// Reading a checked promise binding is a move, never a borrowed copy.
/// Clear before any later operand can propagate or suspend.
pub(in crate::codegen) fn take<'ctx>(
    cg: &CodegenContext<'ctx>,
    slot: PointerValue<'ctx>,
    name: &str,
) -> Result<BasicValueEnum<'ctx>, CodegenError> {
    let value = cg.builder.build_load(slot, name)?;
    cg.builder
        .build_store(slot, value.get_type().const_zero())?;
    Ok(value)
}

/// A null slot is the runtime witness that some predecessor moved this owner.
pub(in crate::codegen) fn drop_cold<'ctx>(
    cg: &CodegenContext<'ctx>,
    task: BasicValueEnum<'ctx>,
) -> Result<(), CodegenError> {
    let action = cg
        .context
        .void_type()
        .fn_type(&[task.get_type().into()], false);
    let drop = declare(&cg.module, "opal_async_drop_cold", action);
    cg.builder.build_call(drop, &[task.into()], "")?;
    Ok(())
}

/// LLVM computes the same offsets for the common `{ pc, args... }` prefix
/// and the full frame. Use actual lowered parameters (including native ABI
/// pointer layouts), never estimate field sizes from the source types.
pub(super) fn install<'ctx>(
    cg: &CodegenContext<'ctx>,
    factory: FunctionValue<'ctx>,
    task: BasicValueEnum<'ctx>,
    types: &[CoreType],
) -> Result<(), CodegenError> {
    for (ty, argument) in types.iter().zip(factory.get_param_iter()) {
        if matches!(*ty, CoreType::Function { .. } | CoreType::String) {
            let raw = task.get_type();
            let symbol = if *ty == CoreType::String {
                "opal_async_pin_string"
            } else {
                "opal_async_pin_callable"
            };
            let pin = declare(
                &cg.module,
                symbol,
                cg.context
                    .void_type()
                    .fn_type(&[raw.into(), raw.into()], false),
            );
            let provider = if async_types::is_async_callable(ty) {
                super::closure::code(cg, argument.into_pointer_value())?
            } else {
                argument.into_pointer_value()
            };
            cg.builder
                .build_call(pin, &[task.into(), provider.into()], "")?;
        }
    }
    if !types
        .iter()
        .any(|ty| binding_requires_rc_cleanup(cg, ty) || async_types::outcome(ty).is_some())
    {
        return Ok(());
    }
    let ctx = cg.context;
    let raw = ctx.i8_type().ptr_type(AddressSpace::default());
    let action = ctx.void_type().fn_type(&[raw.into()], false);
    let destructor =
        cg.module
            .add_function("__opal.drop.captures", action, Some(Linkage::Internal));
    let callback = destructor.as_global_value().as_pointer_value();
    let register = declare(
        &cg.module,
        "opal_async_set_cold_drop",
        ctx.void_type()
            .fn_type(&[raw.into(), callback.get_type().into()], false),
    );
    cg.builder
        .build_call(register, &[task.into(), callback.into()], "")?;
    let saved = cg
        .builder
        .get_insert_block()
        .ok_or_else(|| CodegenError::new("missing capture block"))?;
    cg.builder
        .position_at_end(ctx.append_basic_block(destructor, "drop"));
    let mut fields = vec![ctx.i32_type().into()];
    fields.extend(factory.get_param_iter().map(|arg| arg.get_type()));
    let prefix = ctx.struct_type(&fields, false);
    let data = destructor
        .get_first_param()
        .ok_or_else(|| CodegenError::new("missing capture prefix"))?
        .into_pointer_value();
    let frame = cg.builder.build_pointer_cast(
        data,
        prefix.ptr_type(AddressSpace::default()),
        "captures",
    )?;
    for (n, ty) in types.iter().enumerate().rev() {
        let slot = cg
            .builder
            .build_struct_gep(frame, index(n.saturating_add(1))?, "capture")?;
        let value = take(cg, slot, "owned")?;
        if async_types::outcome(ty).is_some() {
            drop_cold(cg, value)?;
        } else {
            release_binding_value_if_needed(cg, ty, value, "discard cold argument")?;
        }
    }
    cg.builder.build_return(None)?;
    cg.builder.position_at_end(saved);
    Ok(())
}
