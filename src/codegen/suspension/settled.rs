//! Checked batch iteration owns the unread suffix and the current detached
//! member separately. Neither owner is an RC share or a scheduler wait.
use super::{CodegenContext, CodegenEnv, CodegenError, declare};
use crate::ast::{Expr, Stmt};
use crate::codegen::{binding_store, control_flow, expressions, functions_call, statements};
use crate::type_system::{
    async_types::{self, Settlement},
    types::CoreType,
};
use inkwell::{AddressSpace, values::BasicValueEnum};

/// Retire a linear slot using its semantic state, not its erased pointer type.
pub(in crate::codegen) fn drop_linear<'ctx>(
    cg: &CodegenContext<'ctx>,
    ty: &CoreType,
    value: BasicValueEnum<'ctx>,
) -> Result<(), CodegenError> {
    let symbol = match async_types::settlement(ty) {
        Some(Settlement::Collection) => "opal_async_settled_drop",
        Some(Settlement::Item) => "opal_async_settled_dispose",
        None => return super::captures::drop_cold(cg, value),
    };
    let action = cg
        .context
        .void_type()
        .fn_type(&[value.get_type().into()], false);
    let drop = declare(&cg.module, symbol, action);
    cg.builder.build_call(drop, &[value.into()], "")?;
    Ok(())
}

/// Always present a fallible packet to guard, even for an infallible member.
/// Use the target data layout for both the success prefix and sentinel.
pub(in crate::codegen) fn observe<'ctx>(
    cg: &CodegenContext<'ctx>,
    job: BasicValueEnum<'ctx>,
    fields: &[CoreType],
) -> Result<BasicValueEnum<'ctx>, CodegenError> {
    let ctx = cg.context;
    let b = &cg.builder;
    let success = functions_call::build_function_type(cg, &[], fields, &[])?.get_return_type();
    let packet = crate::codegen::error_abi::build_error_return_type(ctx, success);
    let layout = cg
        .target_machine
        .as_ref()
        .ok_or_else(|| CodegenError::new("missing settlement target"))?
        .get_target_data();
    let bytes = success.map_or(0, |ty| layout.get_store_size(&ty));
    let offset = layout
        .offset_of_element(
            &packet,
            crate::codegen::error_abi::error_field_index(packet.count_fields()),
        )
        .ok_or_else(|| CodegenError::new("missing settlement sentinel"))?;
    let slot = b.build_alloca(packet, "settled.packet")?;
    b.build_store(slot, packet.const_zero())?;
    let raw = ctx.i8_type().ptr_type(AddressSpace::default());
    let out = b.build_pointer_cast(slot, raw, "settled.out")?;
    let size = ctx.i64_type();
    let signature = ctx.void_type().fn_type(
        &[
            raw.into(),
            raw.into(),
            size.into(),
            size.into(),
            ctx.i32_type().into(),
        ],
        false,
    );
    let nested = matches!(*fields, [ref field] if async_types::settlement(field) == Some(Settlement::Collection));
    let take = declare(&cg.module, "opal_async_settled_take", signature);
    b.build_call(
        take,
        &[
            job.into(),
            out.into(),
            size.const_int(bytes, false).into(),
            size.const_int(offset, false).into(),
            ctx.i32_type().const_int(u64::from(nested), false).into(),
        ],
        "",
    )?;
    Ok(b.build_load(slot, "settled.result")?)
}

/// Transfer one obligation after the loop checkpoint. No intervening safe
/// point exists between removing the member and publishing the iteration slot.
pub(in crate::codegen) fn iterate<'ctx>(
    cg: &CodegenContext<'ctx>,
    env: &mut CodegenEnv<'ctx>,
    name: &str,
    source: &Expr,
    body: &Stmt,
    collection: &CoreType,
    item: CoreType,
) -> Result<(), CodegenError> {
    env.enter_operand_scope();
    let items = expressions::codegen_expression(cg, env, source, Some(collection))?;
    binding_store::hold_managed_initializer(cg, env, collection, items, false)?;
    let ctx = cg.context;
    let b = &cg.builder;
    let function = expressions::current_function(cg)?;
    let header = ctx.append_basic_block(function, "settled.header");
    let iteration = ctx.append_basic_block(function, "settled.item");
    let exit = ctx.append_basic_block(function, "settled.exit");
    b.build_unconditional_branch(header)?;
    b.position_at_end(header);
    super::loop_checkpoint(cg, env)?;
    let raw = ctx.i8_type().ptr_type(AddressSpace::default());
    let next = declare(
        &cg.module,
        "opal_async_settled_next",
        raw.fn_type(&[raw.into()], false),
    );
    let job = b
        .build_call(next, &[items.into()], "settled.job")?
        .try_as_basic_value()
        .basic()
        .ok_or_else(|| CodegenError::new("missing batch item"))?
        .into_pointer_value();
    let done = b.build_is_null(job, "settled.done")?;
    b.build_conditional_branch(done, exit, iteration)?;
    b.position_at_end(iteration);
    let depth = env.current_scope_depth();
    let _scope = env.enter_scope();
    env.prepare_binding_shadow(name);
    env.variables.insert(
        name.to_owned(),
        expressions::VariableBinding {
            alloca: b.build_alloca(raw, name)?,
            core_type: item,
            length: None,
            capacity: None,
            is_mutable: false,
        },
    );
    env.register_scope_binding(name);
    binding_store::initialize_binding_value(cg, env, name, job.into(), "settled.init", false)?;
    control_flow::emit_loop_body_with_targets(cg, env, body, header, exit, depth, &[], &[])?;
    if b.get_insert_block()
        .is_some_and(|block| block.get_terminator().is_none())
    {
        env.exit_scope_cleanup(cg, &[])?;
        b.build_unconditional_branch(header)?;
    } else {
        statements::unwind_scope_without_cleanup(env);
    }
    b.position_at_end(exit);
    env.exit_scope_cleanup(cg, &[])
}
