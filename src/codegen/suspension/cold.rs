//! A cold call snapshots arguments now and has no execution side effects.
//! Its compiler-private body is transformed later, when all lexical slots exist.
extern crate alloc;
use super::{CodegenContext, CodegenEnv, CodegenError, declare};
use crate::codegen::{binding_store, expressions, functions_call, statements::inference};
use crate::{
    ast::Expr,
    type_system::{async_types, types::CoreType},
};
use alloc::vec::Vec;
use inkwell::{
    AddressSpace,
    builder::Builder,
    module::{Linkage, Module},
    types::{BasicMetadataTypeEnum, BasicType},
    values::{BasicValueEnum, FunctionValue, PointerValue, StructValue},
};

/// LLVM-only names cannot collide with source identifiers.
pub(in crate::codegen) const BODY: &str = "__opal.cold.body.";
/// Constructor implementation filled in after relocating the frame.
pub(super) const PREPARE: &str = "__opal.cold.prepare.";
/// Marker for a parent parked on its child's terminal publication.
pub(super) const WAIT: &str = "__opal.suspend.wait";

/// Retain before the caller's temporary operand scope is drained. These exact
/// shares transfer into the parameter bindings on first entry, without a
/// second retain. The allocator is filled in by the frame layout pass.
pub(in crate::codegen) fn constructor<'ctx>(
    cg: &CodegenContext<'ctx>,
    name: &str,
    params: &[BasicMetadataTypeEnum<'ctx>],
    types: &[CoreType],
    linkage: Option<Linkage>,
) -> Result<FunctionValue<'ctx>, CodegenError> {
    let ptr = cg.context.i8_type().ptr_type(AddressSpace::default());
    let ty = ptr.fn_type(params, false);
    let factory = declare(&cg.module, name, ty);
    if let Some(linkage) = linkage {
        factory.set_linkage(linkage);
    }
    let prepare = declare(&cg.module, &format!("{PREPARE}{name}"), ty);
    let previous = cg.builder.get_insert_block();
    cg.builder
        .position_at_end(cg.context.append_basic_block(factory, "capture"));
    let mut args = Vec::new();
    for (argument, parameter) in factory.get_param_iter().zip(types) {
        binding_store::retain_new_binding_value_if_needed(cg, parameter, argument)?;
        args.push(argument.into());
    }
    let task = cg
        .builder
        .build_call(prepare, &args, "cold")?
        .try_as_basic_value()
        .basic()
        .ok_or_else(|| CodegenError::new("missing cold handle"))?;
    super::captures::install(cg, factory, task, types)?;
    cg.emit_application_return(Some(task))?;
    if let Some(block) = previous {
        cg.builder.position_at_end(block);
    }
    Ok(factory)
}

/// The packet is an address inside the child frame, valid until its sole
/// waiting consumer moves the value out and releases the raw storage.
pub(super) fn publish<'ctx>(
    module: &Module<'ctx>,
    builder: &Builder<'ctx>,
    data: PointerValue<'ctx>,
    slot: PointerValue<'ctx>,
) -> Result<(), CodegenError> {
    let raw = data.get_type();
    let publish = declare(
        module,
        "opal_async_publish",
        module
            .get_context()
            .void_type()
            .fn_type(&[raw.into(), raw.into()], false),
    );
    let packet = builder.build_pointer_cast(slot, raw, "packet")?;
    builder.build_call(publish, &[data.into(), packet.into()], "")?;
    Ok(())
}

/// A native assertion abort does not initialize an application result. Branch
/// on its tag before reading the success side, including for fallible void.
pub(super) fn publish_native<'ctx>(
    cg: &CodegenContext<'ctx>,
    root: FunctionValue<'ctx>,
    data: PointerValue<'ctx>,
    destination: PointerValue<'ctx>,
    packet: StructValue<'ctx>,
) -> Result<(), CodegenError> {
    let outcome = cg
        .native_function_outcome(root)
        .ok_or_else(|| CodegenError::new("missing native async body ABI"))?;
    let branches = outcome.branch_after_call(cg, packet)?;
    let ctx = cg.context;
    let builder = &cg.builder;
    builder.position_at_end(branches.aborted);
    let abort = declare(
        &cg.module,
        "opal_async_publish_abort",
        ctx.void_type()
            .fn_type(&[data.get_type().into(), ctx.i64_type().into()], false),
    );
    builder.build_call(abort, &[data.into(), branches.failure_identity.into()], "")?;
    builder.build_return(Some(&ctx.i32_type().const_zero()))?;
    builder.position_at_end(branches.completed);
    if let Some(application) = outcome.completed_application_value(cg, packet)? {
        let slot = builder.build_struct_gep(destination, 2, "application.slot")?;
        builder.build_store(slot, application)?;
        publish(&cg.module, builder, data, slot)?;
    }
    builder.build_return(Some(&ctx.i32_type().const_zero()))?;
    Ok(())
}

/// Split at a wait. The child handle itself is live across the edge; it can
/// only be released after transferring the published outcome into the caller.
pub(super) fn observe<'ctx>(
    cg: &CodegenContext<'ctx>,
    env: &mut CodegenEnv<'ctx>,
    operand: &Expr,
) -> Result<BasicValueEnum<'ctx>, CodegenError> {
    let cancellation = match *operand {
        Expr::Call {
            ref callee,
            ref args,
            ..
        } if super::consumer(env, callee) == Some(async_types::Consumer::Cancel) => args.first(),
        _ => None,
    };
    let target = cancellation.unwrap_or(operand);
    let ty = inference::infer_core_type_from_expr(cg, env, target);
    let (success, errors) = async_types::outcome(&ty)
        .ok_or_else(|| CodegenError::new(format!("await needs a cold operation, got {ty}")))?;
    let output = functions_call::build_function_type(cg, &[], success, errors)?.get_return_type();
    let task = expressions::codegen_expression(cg, env, target, Some(&ty))?;
    let raw = cg.context.i8_type().ptr_type(AddressSpace::default());
    if task.get_type() != raw.into() {
        return Err(CodegenError::new("invalid task representation"));
    }
    let action = cg.context.void_type().fn_type(&[raw.into()], false);
    let marker = declare(&cg.module, WAIT, action);
    let function = expressions::current_function(cg)?;
    let continuation = cg.context.append_basic_block(function, "after.wait");
    let b = &cg.builder;
    if cancellation.is_some() {
        let request = declare(&cg.module, "opal_async_request_cancel", action);
        b.build_call(request, &[task.into()], "")?;
    }
    super::channel::record_wait_owners(cg, env)?;
    super::supervision::record(cg, env, operand, true)?;
    b.build_call(marker, &[task.into()], "")?;
    b.build_unconditional_branch(continuation)?;
    b.position_at_end(continuation);
    // A shield only admits a new cleanup child. Its observation cannot be
    // cancelled by the parent, but still checks independent native aborts.
    if cancellation.is_none() && !env.cleanup.shielded() {
        super::unwind::checkpoint(cg, env, Some(task))?;
    }
    if cg.native_function_outcome(function).is_some() {
        let inspect = declare(
            &cg.module,
            "opal_async_test_failure",
            cg.context.i64_type().fn_type(&[raw.into()], false),
        );
        let id = b
            .build_call(inspect, &[task.into()], "test.failure")?
            .try_as_basic_value()
            .basic()
            .ok_or_else(|| CodegenError::new("missing async test outcome"))?
            .into_int_value();
        crate::codegen::native_abort::propagate_runtime_failure(cg, env, id)?;
    }
    let fallible = if cancellation.is_some() {
        !async_types::cancellation_errors(success, errors).is_empty()
    } else {
        !errors.is_empty()
    };
    // A losing supervised failure still owns a fallible packet, even
    // though the handle exposes only its success type. Arbitrate *before*
    // extraction so the start-site visitor can inspect the real sentinel.
    let started = async_types::is_started(&ty);
    if cancellation.is_some() || (started && !env.cleanup.shielded()) {
        super::completed::observe_stop(cg, env, task, None)?;
    }
    let result = if cancellation.is_some() {
        cancel_result(cg, task, success, errors, fallible)?
    } else if let Some(output) = output {
        let taken = take_observed(cg, task, success, errors)?;
        let slot = taken
            .try_as_basic_value()
            .basic()
            .ok_or_else(|| CodegenError::new("missing completed outcome"))?
            .into_pointer_value();
        let address = b.build_pointer_cast(
            slot,
            output.ptr_type(AddressSpace::default()),
            "typed.outcome",
        )?;
        super::captures::take(cg, address, "transferred")?
    } else {
        cg.context.struct_type(&[], false).const_zero().into()
    };
    if !started && cancellation.is_none() && !env.cleanup.shielded() {
        super::completed::observe_stop(cg, env, task, Some((result, success, fallible)))?;
    }
    let release = declare(&cg.module, "opal_async_release", action);
    b.build_call(release, &[task.into()], "")?;
    Ok(result)
}

/// Transfer the provider pins and preserve provenance on the error share
/// before the producing frame is retired. Infallible packets have no tag.
fn take_observed<'ctx>(
    cg: &CodegenContext<'ctx>,
    task: BasicValueEnum<'ctx>,
    success: &[CoreType],
    errors: &[CoreType],
) -> Result<inkwell::values::CallSiteValue<'ctx>, CodegenError> {
    let raw = cg.context.i8_type().ptr_type(AddressSpace::default());
    if errors.is_empty() {
        let take = declare(
            &cg.module,
            "opal_async_take",
            raw.fn_type(&[raw.into()], false),
        );
        return Ok(cg.builder.build_call(take, &[task.into()], "outcome")?);
    }
    let offset = super::supervision::error_offset(cg, success, errors)?;
    let word = cg.context.i64_type();
    let take = declare(
        &cg.module,
        "opal_std_async_take_checked",
        raw.fn_type(&[raw.into(), word.into()], false),
    );
    Ok(cg.builder.build_call(
        take,
        &[task.into(), word.const_int(offset, false).into()],
        "outcome",
    )?)
}

/// The sentinel offset belongs to the original packet. The observer can
/// additionally receive errors from unread elements of a successful packet.
fn cancel_result<'ctx>(
    cg: &CodegenContext<'ctx>,
    task: BasicValueEnum<'ctx>,
    success: &[CoreType],
    errors: &[CoreType],
    fallible: bool,
) -> Result<BasicValueEnum<'ctx>, CodegenError> {
    let ctx = cg.context;
    let offset = if errors.is_empty() {
        u64::MAX
    } else {
        super::supervision::error_offset(cg, success, errors)?
    };
    let raw = ctx.i8_type().ptr_type(AddressSpace::default());
    let action = raw.fn_type(&[raw.into(), ctx.i64_type().into()], false);
    let finish = declare(&cg.module, "opal_async_cancel_result", action);
    let error = cg
        .builder
        .build_call(
            finish,
            &[task.into(), ctx.i64_type().const_int(offset, false).into()],
            "cancel.result",
        )?
        .try_as_basic_value()
        .basic()
        .ok_or_else(|| CodegenError::new("missing cancellation outcome"))?
        .into_pointer_value();
    if fallible {
        Ok(crate::codegen::error_abi::build_void_error_aggregate(cg, error)?.into())
    } else {
        Ok(ctx.struct_type(&[], false).const_zero().into())
    }
}
