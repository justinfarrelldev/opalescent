//! Stop delivery after child publication. Cancellation before publication
//! has no packet (see `unwind`); here the caller already owns its contents.
//! Keep the child pinned until even a module-local error identity is copied.
use super::{CodegenContext, CodegenEnv, CodegenError, declare, index, unwind};
use crate::codegen::{binding_store, error_abi, expressions::current_function};
use crate::type_system::{async_types, types::CoreType};
use inkwell::{
    IntPredicate,
    values::{BasicValueEnum, PointerValue},
};

/// Neither entry ABI may read the result field of a cancelled activation.
pub(super) fn check_root<'ctx>(
    module: &inkwell::module::Module<'ctx>,
    native: Option<&CodegenContext<'ctx>>,
    driver: &inkwell::builder::Builder<'ctx>,
    root: inkwell::values::FunctionValue<'ctx>,
    task: BasicValueEnum<'ctx>,
) -> Result<(), CodegenError> {
    let ctx = module.get_context();
    let check = declare(
        module,
        "opal_async_child_cancelled",
        ctx.i32_type().fn_type(&[task.get_type().into()], false),
    );
    let status = driver
        .build_call(check, &[task.into()], "root.status")?
        .try_as_basic_value()
        .basic()
        .ok_or_else(|| CodegenError::new("missing root completion tag"))?
        .into_int_value();
    let stopped = driver.build_int_compare(
        IntPredicate::NE,
        status,
        ctx.i32_type().const_zero(),
        "root.cancelled",
    )?;
    let abort = ctx.append_basic_block(root, "root.abort");
    let complete = ctx.append_basic_block(root, "root.completed");
    driver.build_conditional_branch(stopped, abort, complete)?;
    if let Some(cg) = native {
        cg.builder.position_at_end(abort);
        abort_native_root(cg, root, task)?;
    } else {
        driver.position_at_end(abort);
        // The C wrapper owns the original argv array. Its ordinary epilogue
        // cannot run on this edge; the frame released only the callee share.
        if root
            .get_string_attribute(
                inkwell::attributes::AttributeLoc::Param(0),
                super::OWNED_ARGV,
            )
            .is_some()
        {
            let Some(BasicValueEnum::PointerValue(args)) = root.get_first_param() else {
                return Err(CodegenError::new("invalid owned entry argument"));
            };
            crate::codegen::rc_emitter::RcEmitter::new(driver, module).emit_dec(args)?;
        }
        let teardown = declare(
            module,
            "opal_rc_release_module_roots",
            ctx.void_type().fn_type(&[], false),
        );
        driver.build_call(teardown, &[], "")?;
        let exit = declare(
            module,
            "opal_async_cancel_entry",
            ctx.void_type().fn_type(&[task.get_type().into()], false),
        );
        driver.build_call(exit, &[task.into()], "")?;
        driver.build_unreachable()?;
    }
    driver.position_at_end(complete);
    Ok(())
}

/// Return an infrastructure failure so World teardown still runs.
fn abort_native_root<'ctx>(
    cg: &CodegenContext<'ctx>,
    root: inkwell::values::FunctionValue<'ctx>,
    task: BasicValueEnum<'ctx>,
) -> Result<(), CodegenError> {
    let ctx = cg.context;
    let release = declare(
        &cg.module,
        "opal_async_release",
        ctx.void_type().fn_type(&[task.get_type().into()], false),
    );
    cg.builder.build_call(release, &[task.into()], "")?;
    let record = declare(
        &cg.module,
        "opal_test_async_cancelled",
        ctx.i64_type().fn_type(&[], false),
    );
    let id = cg
        .builder
        .build_call(record, &[], "cancel.failure.id")?
        .try_as_basic_value()
        .basic()
        .ok_or_else(|| CodegenError::new("missing native cancellation identity"))?
        .into_int_value();
    let outcome = cg
        .native_function_outcome(root)
        .ok_or_else(|| CodegenError::new("missing native root outcome"))?;
    let value = outcome.build_aborted(cg, id)?;
    cg.builder.build_return(Some(&value))?;
    Ok(())
}

/// Save the enclosing admission before a consuming take can free the child.
/// Restore on every branch before joining any other sibling.
pub(super) fn reporting_enter<'ctx>(
    cg: &CodegenContext<'ctx>,
    child: BasicValueEnum<'ctx>,
) -> Result<BasicValueEnum<'ctx>, CodegenError> {
    let enter = declare(
        &cg.module,
        "opal_reporting_enter",
        cg.context
            .i64_type()
            .fn_type(&[child.get_type().into()], false),
    );
    cg.builder
        .build_call(enter, &[child.into()], "reporting.prior")?
        .try_as_basic_value()
        .basic()
        .ok_or_else(|| CodegenError::new("missing admission context"))
}

/// End the reporting interval without dereferencing the consumed child.
pub(super) fn reporting_leave<'ctx>(
    cg: &CodegenContext<'ctx>,
    prior: BasicValueEnum<'ctx>,
) -> Result<(), CodegenError> {
    let leave = declare(
        &cg.module,
        "opal_reporting_leave",
        cg.context
            .void_type()
            .fn_type(&[cg.context.i64_type().into()], false),
    );
    cg.builder.build_call(leave, &[prior.into()], "")?;
    Ok(())
}

/// Arbitrate cancellation arriving between child completion and parent
/// observation. `None` means the child still owns its full original packet;
/// `Some` describes the already transferred payload and its physical layout.
pub(super) fn observe_stop<'ctx>(
    cg: &CodegenContext<'ctx>,
    env: &mut CodegenEnv<'ctx>,
    child: BasicValueEnum<'ctx>,
    transferred: Option<(BasicValueEnum<'ctx>, &[CoreType], bool)>,
) -> Result<(), CodegenError> {
    let ctx = cg.context;
    let b = &cg.builder;
    let function = current_function(cg)?;
    let check = declare(
        &cg.module,
        "opal_async_stop_after_wait",
        ctx.i32_type().fn_type(&[], false),
    );
    let requested = b
        .build_call(check, &[], "stop.after.wait")?
        .try_as_basic_value()
        .basic()
        .ok_or_else(|| CodegenError::new("missing resumed stop status"))?
        .into_int_value();
    let stop = b.build_int_compare(
        IntPredicate::NE,
        requested,
        ctx.i32_type().const_zero(),
        "stop.pending",
    )?;
    let dispose = ctx.append_basic_block(function, "cancel.completed");
    let resume = ctx.append_basic_block(function, "completed.live");
    b.build_conditional_branch(stop, dispose, resume)?;
    b.position_at_end(dispose);
    let Some((packet, success, fallible)) = transferred else {
        // Before explicit cancellation observation, the child owns the whole
        // packet. Its start-site visitor knows even supervised error layouts.
        let drop_child = declare(
            &cg.module,
            "opal_async_dispose",
            ctx.void_type().fn_type(&[child.get_type().into()], false),
        );
        b.build_call(drop_child, &[child.into()], "")?;
        unwind::cancel(cg, env, None, None)?;
        b.position_at_end(resume);
        return Ok(());
    };
    // The packet has left the frame, but still reports under that child's
    // admission. Restore the enclosing key before unwinding other siblings.
    let prior = reporting_enter(cg, child)?;
    // Only a direct acquisition can contribute a declared close failure
    // here. The temporary is consumed before any generated suspension.
    let late = if success
        .iter()
        .any(|ty| matches!(resource_close(ty), Some((_, true))))
    {
        let ptr = ctx.i8_type().ptr_type(inkwell::AddressSpace::default());
        let slot = b.build_alloca(ptr, "late.close")?;
        b.build_store(slot, ptr.const_null())?;
        Some(slot)
    } else {
        None
    };
    dispose_packet(cg, packet, success, fallible, late)?;
    reporting_leave(cg, prior)?;
    let failure = late
        .map(|slot| {
            b.build_load(slot, "late.failure")
                .map(BasicValueEnum::into_pointer_value)
        })
        .transpose()?;
    unwind::cancel(cg, env, Some(child), failure)?;
    b.position_at_end(resume);
    Ok(())
}

/// Both interrupted direct observations and unread started siblings transfer
/// exactly one initialized packet to this semantic destructor.
pub(super) fn dispose_packet<'ctx>(
    cg: &CodegenContext<'ctx>,
    packet: BasicValueEnum<'ctx>,
    success: &[CoreType],
    fallible: bool,
    late: Option<PointerValue<'ctx>>,
) -> Result<(), CodegenError> {
    if !fallible {
        return retire_success(cg, packet, success, false, late);
    }
    discard_outcome(cg, packet, success, late, |error| {
        suppress_failure(cg, error, "opal_async_unread")
    })
}

/// No pending stop: siblings now belong under the outgoing primary.
pub(in crate::codegen) fn commit_cleanup<'ctx>(
    cg: &CodegenContext<'ctx>,
    error: PointerValue<'ctx>,
) -> Result<(), CodegenError> {
    let commit = declare(
        &cg.module,
        "opal_error_commit_cleanup",
        cg.context
            .void_type()
            .fn_type(&[error.get_type().into()], false),
    );
    cg.builder.build_call(commit, &[error.into()], "")?;
    Ok(())
}

/// A close adapter uses a nullable pointer rather than a tagged outcome.
/// Never send its success sentinel to the cancellation reporter.
pub(in crate::codegen) fn record_close<'ctx>(
    cg: &CodegenContext<'ctx>,
    env: &CodegenEnv<'ctx>,
    primary: Option<PointerValue<'ctx>>,
    error: PointerValue<'ctx>,
) -> Result<(), CodegenError> {
    on_close_error(cg, error, || record_cleanup(cg, env, primary, error))
}

/// A successful close returns null and contributes no diagnostic.
fn on_close_error<'ctx>(
    cg: &CodegenContext<'ctx>,
    error: PointerValue<'ctx>,
    report: impl FnOnce() -> Result<(), CodegenError>,
) -> Result<(), CodegenError> {
    let function = current_function(cg)?;
    let failed = cg
        .context
        .append_basic_block(function, "using.close.failed");
    let done = cg.context.append_basic_block(function, "using.close.done");
    let ok = cg.builder.build_is_null(error, "using.close.ok")?;
    cg.builder.build_conditional_branch(ok, done, failed)?;
    cg.builder.position_at_end(failed);
    report()?;
    cg.builder.build_unconditional_branch(done)?;
    cg.builder.position_at_end(done);
    Ok(())
}

/// A checked cleanup transfers the error share into the lexical accumulator.
/// Packetless cancellation instead reports a private copy on the owning task.
pub(in crate::codegen) fn record_cleanup<'ctx>(
    cg: &CodegenContext<'ctx>,
    env: &CodegenEnv<'ctx>,
    primary: Option<PointerValue<'ctx>>,
    error: PointerValue<'ctx>,
) -> Result<(), CodegenError> {
    let Some(slot) = primary else {
        return suppress_failure(cg, error, "opal_async_suppress_cleanup");
    };
    accumulate(cg, slot, error, env.pending_decision(slot))
}

/// Both runtime accumulators ignore a null success sentinel and take the
/// failure share before the provider can be released.
fn accumulate<'ctx>(
    cg: &CodegenContext<'ctx>,
    slot: PointerValue<'ctx>,
    error: PointerValue<'ctx>,
    pending: bool,
) -> Result<(), CodegenError> {
    let record = declare(
        &cg.module,
        if pending {
            "opal_error_stage_cleanup"
        } else {
            "opal_error_record_cleanup"
        },
        cg.context
            .void_type()
            .fn_type(&[slot.get_type().into(), error.get_type().into()], false),
    );
    cg.builder
        .build_call(record, &[slot.into(), error.into()], "")?;
    Ok(())
}

/// The error sentinel decides which payload was initialized.
pub(in crate::codegen) fn discard_outcome<'ctx>(
    cg: &CodegenContext<'ctx>,
    packet: BasicValueEnum<'ctx>,
    success: &[CoreType],
    late: Option<PointerValue<'ctx>>,
    failure: impl FnOnce(PointerValue<'ctx>) -> Result<(), CodegenError>,
) -> Result<(), CodegenError> {
    let ctx = cg.context;
    let b = &cg.builder;
    let function = current_function(cg)?;
    let aggregate = packet.into_struct_value();
    let last = error_abi::error_field_index(aggregate.get_type().count_fields());
    let error = b
        .build_extract_value(aggregate, last, "completed.error")?
        .into_pointer_value();
    let failed = ctx.append_basic_block(function, "cancel.failure");
    let succeeded = ctx.append_basic_block(function, "cancel.success");
    let join = ctx.append_basic_block(function, "cancel.released");
    b.build_conditional_branch(b.build_is_null(error, "completed.ok")?, succeeded, failed)?;
    b.position_at_end(failed);
    failure(error)?;
    b.build_unconditional_branch(join)?;
    b.position_at_end(succeeded);
    retire_success(cg, packet, success, true, late)?;
    b.build_unconditional_branch(join)?;
    b.position_at_end(join);
    Ok(())
}

/// The cancellation report copies the identity; retire the original share
/// before an enclosing cleanup can suspend or abort.
pub(super) fn suppress_failure<'ctx>(
    cg: &CodegenContext<'ctx>,
    error: PointerValue<'ctx>,
    reporter: &str,
) -> Result<(), CodegenError> {
    let report = declare(
        &cg.module,
        reporter,
        cg.context
            .void_type()
            .fn_type(&[error.get_type().into()], false),
    );
    cg.builder.build_call(report, &[error.into()], "")?;
    binding_store::release_binding_value_if_needed(
        cg,
        &CoreType::String,
        error.into(),
        "interrupted error",
    )?;
    Ok(())
}

/// Use semantic result identities, not the erased pointer representation.
/// Never read success fields on the failure edge (they may be undef).
pub(in crate::codegen) fn drop_success<'ctx>(
    cg: &CodegenContext<'ctx>,
    packet: BasicValueEnum<'ctx>,
    success: &[CoreType],
    fallible: bool,
) -> Result<(), CodegenError> {
    retire_success(cg, packet, success, fallible, None)
}

/// These lexical closes require a shield and a joined runtime operation.
pub(in crate::codegen) fn is_io_close(operation: &str) -> bool {
    matches!(
        operation,
        "file_close" | "download_close" | "download_end" | "stream_end"
    )
}

/// Transfer a registered owner or a displaced packet into one shielded
/// close child. The returned error follows ordinary checked cleanup ordering.
pub(in crate::codegen) fn close_io<'ctx>(
    cg: &CodegenContext<'ctx>,
    operation: &str,
    handle: PointerValue<'ctx>,
    displaced: bool,
) -> Result<Option<PointerValue<'ctx>>, CodegenError> {
    let raw = handle.get_type();
    let action = raw.fn_type(&[raw.into()], false);
    let close = declare(&cg.module, &format!("opal_std_{operation}"), action);
    let end = if operation == "stream_end" {
        "opal_std_stream_joined"
    } else {
        "opal_std_async_end_close"
    };
    let finish = declare(&cg.module, end, action);
    let wait = declare(
        &cg.module,
        super::cold::WAIT,
        cg.context.void_type().fn_type(&[raw.into()], false),
    );
    let builder = &cg.builder;
    super::shield(cg, true)?;
    let call = builder.build_call(close, &[handle.into()], "io.close")?;
    if displaced {
        super::ownership::displaced_close(cg, call)?;
    }
    let child = call
        .try_as_basic_value()
        .basic()
        .ok_or_else(|| CodegenError::new("missing IO close task"))?;
    builder.build_call(wait, &[child.into()], "")?;
    let joined = cg
        .context
        .append_basic_block(current_function(cg)?, "io.joined");
    builder.build_unconditional_branch(joined)?;
    builder.position_at_end(joined);
    let result = builder
        .build_call(finish, &[child.into()], "io.close.error")?
        .try_as_basic_value()
        .basic()
        .ok_or_else(|| CodegenError::new("missing IO close result"))?;
    super::shield(cg, false)?;
    Ok((operation == "file_close").then(|| result.into_pointer_value()))
}

/// Only compiler-registered opaque resources have close authority.
fn resource_close(ty: &CoreType) -> Option<(&'static str, bool)> {
    let CoreType::Generic {
        ref name,
        ref type_args,
    } = *ty
    else {
        return None;
    };
    if !type_args.is_empty() {
        return None;
    }
    crate::codegen::statements::cleanup_registration_for_type(name)
        .map(|(operation, errors, _)| (operation, !errors.is_empty()))
}

/// A direct using consumer may transfer a late failure to its checked drain.
/// Other semantic destructors can only report failures to their owner.
fn retire_success<'ctx>(
    cg: &CodegenContext<'ctx>,
    packet: BasicValueEnum<'ctx>,
    success: &[CoreType],
    fallible: bool,
    late: Option<PointerValue<'ctx>>,
) -> Result<(), CodegenError> {
    for (i, ty) in success.iter().enumerate().rev() {
        let linear = async_types::linear(ty);
        let resource = resource_close(ty);
        if !linear && resource.is_none() && !binding_store::binding_requires_rc_cleanup(cg, ty) {
            continue;
        }
        let value = if success.len() > 1 {
            cg.builder
                .build_extract_value(packet.into_struct_value(), index(i)?, "cancel.field")?
        } else if fallible {
            let aggregate = packet.into_struct_value();
            let first = cg
                .builder
                .build_extract_value(aggregate, 0, "cancel.value")?;
            error_abi::single_success(cg, aggregate, first, ty)?
        } else {
            packet
        };
        if let Some((name, checked)) = resource {
            // No lexical registration was installed: the initialized packet
            // owns the handle until the synchronous close has returned.
            let BasicValueEnum::PointerValue(handle) = value else {
                return Err(CodegenError::new(
                    "late acquisition requires an opaque resource pointer",
                ));
            };
            if let Some(error) =
                crate::codegen::scope_tracker::emit_resource_close(cg, name, checked, handle, true)?
            {
                if let Some(slot) = late {
                    accumulate(cg, slot, error, true)?;
                } else {
                    on_close_error(cg, error, || {
                        suppress_failure(cg, error, "opal_async_suppress_cleanup")
                    })?;
                }
            }
        } else if linear {
            super::settled::drop_linear(cg, ty, value)?;
        } else {
            binding_store::release_binding_value_if_needed(cg, ty, value, "interrupted success")?;
        }
    }
    Ok(())
}
