//! Lower a checked worker boundary. Only the generated thunk invokes the
//! synchronous target. The owner constructs a cold task after every argument
//! has succeeded, using ordinary provisional call slots across suspensions.
use super::{
    CodegenContext, CodegenEnv, CodegenError, CoreType, Expr, cleanup_call_argument_temporaries,
    core_type_to_llvm, lower_call_argument, resolve_callee_function,
};
use crate::codegen::{statements::inference, suspension::declare};
use inkwell::{
    AddressSpace, IntPredicate,
    module::Linkage,
    values::{BasicMetadataValueEnum, BasicValueEnum, FunctionValue, PointerValue},
};

mod process;

/// Where an already-checked submission runs. All modes capture operands locally.
#[derive(Clone, Copy)]
pub(in crate::codegen) enum Destination {
    /// Cooperative compute pool.
    Compute,
    /// Dedicated blocking pool.
    Blocking,
    /// Fresh supervised address space.
    Process,
}

/// Widen the bit pattern, not the numeric value. In particular preserve NaN
/// payloads, negative zero and the high bit of signed narrow integers.
fn word<'ctx>(
    cg: &CodegenContext<'ctx>,
    value: BasicValueEnum<'ctx>,
    ty: &CoreType,
) -> Result<BasicValueEnum<'ctx>, CodegenError> {
    let ctx = cg.context;
    let bits = match ty {
        CoreType::Float32 => cg
            .builder
            .build_bit_cast(value, ctx.i32_type(), "worker.bits")?
            .into_int_value(),
        CoreType::Float64 => cg
            .builder
            .build_bit_cast(value, ctx.i64_type(), "worker.bits")?
            .into_int_value(),
        CoreType::Unit => ctx.i64_type().const_zero(),
        _ => value.into_int_value(),
    };
    Ok(cg
        .builder
        .build_int_z_extend_or_bit_cast(bits, ctx.i64_type(), "worker.word")?
        .into())
}

/// Both sides use the source parameter width, not the literal's default.
fn argument<'ctx>(
    cg: &CodegenContext<'ctx>,
    view: PointerValue<'ctx>,
    index: usize,
    ty: &CoreType,
) -> Result<BasicValueEnum<'ctx>, CodegenError> {
    let ctx = cg.context;
    let raw = view.get_type();
    let params = &[raw.into(), ctx.i32_type().into()];
    let binary = *ty == crate::standard_helpers::Kind::Bytes.core();
    let read = if binary {
        declare(
            &cg.module,
            "opal_std_work_bytes",
            raw.fn_type(params, false),
        )
    } else if *ty == CoreType::String {
        declare(&cg.module, "opal_std_work_text", raw.fn_type(params, false))
    } else {
        declare(
            &cg.module,
            "opal_std_work_word",
            ctx.i64_type().fn_type(params, false),
        )
    };
    let value = cg
        .builder
        .build_call(read, &[view.into(), ordinal(cg, index)?], "worker.input")?
        .try_as_basic_value()
        .basic()
        .ok_or_else(|| CodegenError::new("missing worker argument"))?;
    let llvm = core_type_to_llvm(ctx, ty);
    match ty {
        _ if binary => Ok(value),
        CoreType::String => Ok(value),
        CoreType::Unit => Ok(llvm.const_zero()),
        CoreType::Float32 | CoreType::Float64 => {
            let bits = if *ty == CoreType::Float32 {
                cg.builder.build_int_truncate(
                    value.into_int_value(),
                    ctx.i32_type(),
                    "worker.low",
                )?
            } else {
                value.into_int_value()
            };
            Ok(cg.builder.build_bit_cast(bits, llvm, "worker.float")?)
        }
        _ => Ok(cg
            .builder
            .build_int_truncate_or_bit_cast(
                value.into_int_value(),
                llvm.into_int_type(),
                "worker.scalar",
            )?
            .into()),
    }
}

/// Worker sentinel stop means the helper already retired its staged return.
/// Never inspect the default result or try to free it again on that edge.
fn completed<'ctx>(
    cg: &CodegenContext<'ctx>,
    thunk: FunctionValue<'ctx>,
    target: FunctionValue<'ctx>,
    value: Option<BasicValueEnum<'ctx>>,
) -> Result<Option<BasicValueEnum<'ctx>>, CodegenError> {
    let ctx = cg.context;
    let b = &cg.builder;
    let poll = declare(
        &cg.module,
        "opal_async_take_helper_stop",
        ctx.i32_type().fn_type(&[], false),
    );
    let stopped = b
        .build_call(poll, &[], "worker.stopped")?
        .try_as_basic_value()
        .basic()
        .ok_or_else(|| CodegenError::new("missing worker stop flag"))?
        .into_int_value();
    let done = ctx.append_basic_block(thunk, "worker.completed");
    let unwind = ctx.append_basic_block(thunk, "worker.unwound");
    b.build_conditional_branch(
        b.build_int_compare(
            IntPredicate::EQ,
            stopped,
            ctx.i32_type().const_zero(),
            "worker.ok",
        )?,
        done,
        unwind,
    )?;
    b.position_at_end(unwind);
    b.build_return(None)?;
    b.position_at_end(done);
    let Some(native) = cg.native_function_outcome(target) else {
        return Ok(value);
    };
    let packet = value
        .ok_or_else(|| CodegenError::new("missing native worker packet"))?
        .into_struct_value();
    let edges = native.branch_after_call(cg, packet)?;
    b.position_at_end(edges.aborted);
    // Worker certification excludes assertions, lifecycle handles and
    // doubles. An abort here is a compiler/runtime contract violation.
    let trap = declare(&cg.module, "llvm.trap", ctx.void_type().fn_type(&[], false));
    b.build_call(trap, &[], "")?;
    b.build_unreachable()?;
    b.position_at_end(edges.completed);
    native.completed_application_value(cg, packet)
}

/// Export consumes exactly one result share. The caller's packet view owns
/// the imported input shares independently, including when returning one.
fn thunk<'ctx>(
    cg: &CodegenContext<'ctx>,
    target: FunctionValue<'ctx>,
    scan: Option<crate::codegen::suspension::scans::Scan>,
    params: &[CoreType],
    result: &CoreType,
    checked: bool,
    child_errors: Option<&[CoreType]>,
) -> Result<PointerValue<'ctx>, CodegenError> {
    let ctx = cg.context;
    let b = &cg.builder;
    let raw = ctx.i8_type().ptr_type(AddressSpace::default());
    let ty = ctx.void_type().fn_type(&[raw.into()], false);
    let function = cg
        .module
        .add_function("__opal.worker.invoke", ty, Some(Linkage::Internal));
    let view = function
        .get_first_param()
        .ok_or_else(|| CodegenError::new("missing worker view"))?
        .into_pointer_value();
    b.position_at_end(ctx.append_basic_block(function, "entry"));
    let mut inputs = Vec::new();
    for (index, param) in params.iter().enumerate() {
        inputs.push(argument(cg, view, index, param)?.into());
    }
    let called = if let Some(adapter) = scan {
        // The scan adapter always initializes explicit result storage. A
        // raw C call would both skip polling and omit Win64's sret slot.
        Some(adapter.emit(cg, &inputs)?)
    } else if checked && target.get_type().get_return_type().is_none() {
        // Checked legacy bindings use explicit result storage on Win64.
        // The thunk owns that slot, independent of the suspended caller.
        Some(super::aggregate_call(
            cg,
            &mut CodegenEnv::new(false),
            target,
            &inputs,
            "worker.call",
        )?)
    } else {
        b.build_call(target, &inputs, "worker.call")?
            .try_as_basic_value()
            .basic()
    };
    let mut value = completed(cg, function, target, called)?;
    if let Some(errors) = child_errors {
        value = process::drive(cg, function, value, result, errors)?;
    }
    let text_abi = ctx.void_type().fn_type(&[raw.into(), raw.into()], false);
    if checked {
        let packet = value
            .ok_or_else(|| CodegenError::new("missing checked worker result"))?
            .into_struct_value();
        let error = b
            .build_extract_value(packet, 1, "worker.error")?
            .into_pointer_value();
        let failed = ctx.append_basic_block(function, "worker.failed");
        let success = ctx.append_basic_block(function, "worker.success");
        b.build_conditional_branch(b.build_is_null(error, "worker.succeeded")?, success, failed)?;
        b.position_at_end(failed);
        let export = declare(&cg.module, "opal_std_work_return_error", text_abi);
        b.build_call(export, &[view.into(), error.into()], "")?;
        b.build_return(None)?;
        b.position_at_end(success);
        value = Some(b.build_extract_value(packet, 0, "worker.value")?);
    }
    if *result != CoreType::Unit {
        let success = value.ok_or_else(|| CodegenError::new("missing worker success"))?;
        let (export, payload) = if *result == crate::standard_helpers::Kind::Bytes.core() {
            (
                declare(&cg.module, "opal_std_work_return_bytes", text_abi),
                success,
            )
        } else if *result == CoreType::String {
            (
                declare(&cg.module, "opal_std_work_return_text", text_abi),
                success,
            )
        } else {
            let abi = ctx
                .void_type()
                .fn_type(&[raw.into(), ctx.i64_type().into()], false);
            (
                declare(&cg.module, "opal_std_work_return_word", abi),
                word(cg, success, result)?,
            )
        };
        b.build_call(export, &[view.into(), payload.into()], "")?;
    }
    b.build_return(None)?;
    Ok(function.as_global_value().as_pointer_value())
}

/// Slot counts and indices use the same signed C ABI.
fn ordinal<'ctx>(
    cg: &CodegenContext<'ctx>,
    index: usize,
) -> Result<BasicMetadataValueEnum<'ctx>, CodegenError> {
    let n =
        i32::try_from(index).map_err(|_overflow| CodegenError::new("too many worker arguments"))?;
    Ok(cg
        .context
        .i32_type()
        .const_int(u64::from(n.unsigned_abs()), false)
        .into())
}

/// No owner task exists until the last operand has crossed its final unwind
/// point. The capture calls retain strings before the operand scope retires.
pub(in crate::codegen) fn emit<'ctx>(
    cg: &CodegenContext<'ctx>,
    env: &mut CodegenEnv<'ctx>,
    operand: &Expr,
    destination: Destination,
) -> Result<BasicValueEnum<'ctx>, CodegenError> {
    let Expr::Call {
        callee,
        args,
        generic_args,
        ..
    } = operand
    else {
        return Err(CodegenError::new("expected worker call"));
    };
    submission(
        cg,
        env,
        callee.direct_callee(),
        generic_args.as_deref(),
        args,
        destination,
    )
}

/// The blocking pool is selected independently of the result ABI.
pub(super) fn submission<'ctx>(
    cg: &CodegenContext<'ctx>,
    env: &mut CodegenEnv<'ctx>,
    callee: &Expr,
    generic_args: Option<&[crate::ast::Type]>,
    args: &[Expr],
    destination: Destination,
) -> Result<BasicValueEnum<'ctx>, CodegenError> {
    let signature = inference::batch_operand(env, callee)
        .ok_or_else(|| CodegenError::new("missing worker signature"))?;
    let asynchronous = crate::type_system::async_types::is_async_callable(&signature);
    if asynchronous && !matches!(destination, Destination::Process) {
        return Err(CodegenError::new(
            "only an isolated child may drive an asynchronous entry",
        ));
    }
    let CoreType::Function {
        parameters,
        return_types,
        error_types,
        ..
    } = crate::type_system::async_types::root_signature(signature)
    else {
        return Err(CodegenError::new("missing worker signature"));
    };
    let [result] = return_types.as_slice() else {
        return Err(CodegenError::new("missing worker outcome"));
    };
    if args.len() != parameters.len() {
        return Err(CodegenError::new("worker arity mismatch"));
    }
    let checked = !error_types.is_empty();
    let target = resolve_callee_function(cg, env, callee.direct_callee(), generic_args)?;
    let b = &cg.builder;
    let caller = b
        .get_insert_block()
        .ok_or_else(|| CodegenError::new("missing worker call site"))?;
    let Expr::Identifier { name: binding, .. } = callee.direct_callee() else {
        return Err(CodegenError::new(
            "worker target must be a direct declaration",
        ));
    };
    // Even a synchronous factory may create a cold worker operation. The
    // destination is cancellable regardless of the factory's own effect.
    let scan = crate::codegen::suspension::scans::Scan::binding(env, target, binding);
    let entry = thunk(
        cg,
        target,
        scan,
        &parameters,
        result,
        checked,
        asynchronous.then_some(error_types.as_slice()),
    )?;
    b.position_at_end(caller);
    let depth = env.current_scope_depth();
    env.enter_operand_scope();
    let mut records = Vec::new();
    let mut values = Vec::new();
    for (index, (arg, param)) in args.iter().zip(&parameters).enumerate() {
        values.push(lower_call_argument(
            cg,
            env,
            callee,
            index,
            arg,
            Some(param),
            &mut records,
        )?);
    }
    let job = match destination {
        Destination::Process => {
            process::capture(cg, entry, &parameters, result, &error_types, values)?
        }
        Destination::Blocking | Destination::Compute => capture(
            cg,
            entry,
            &parameters,
            result,
            checked,
            matches!(destination, Destination::Blocking),
            values,
        )?,
    };
    cleanup_call_argument_temporaries(cg, env, depth, &records)?;
    Ok(job)
}

/// Create the owner-local job while all borrowed operands are still live.
fn capture<'ctx>(
    cg: &CodegenContext<'ctx>,
    entry: PointerValue<'ctx>,
    parameters: &[CoreType],
    result: &CoreType,
    checked: bool,
    blocking: bool,
    values: Vec<BasicValueEnum<'ctx>>,
) -> Result<BasicValueEnum<'ctx>, CodegenError> {
    let ctx = cg.context;
    let b = &cg.builder;
    let raw = ctx.i8_type().ptr_type(AddressSpace::default());
    let int = ctx.i32_type();
    let make = declare(
        &cg.module,
        "opal_std_work_new",
        raw.fn_type(
            &[entry.get_type().into(), int.into(), int.into(), int.into()],
            false,
        ),
    );
    let kind = if checked {
        2
    } else {
        u64::from(*result == CoreType::Unit)
    };
    let task = b
        .build_call(
            make,
            &[
                entry.into(),
                ordinal(cg, parameters.len())?,
                int.const_int(u64::from(blocking), false).into(),
                int.const_int(kind, false).into(),
            ],
            "worker.cold",
        )?
        .try_as_basic_value()
        .basic()
        .ok_or_else(|| CodegenError::new("missing cold worker task"))?;
    for (index, (value, param)) in values.into_iter().zip(parameters).enumerate() {
        let (name, payload) = if *param == crate::standard_helpers::Kind::Bytes.core() {
            ("opal_std_work_capture_bytes", value)
        } else if *param == CoreType::String {
            ("opal_std_work_capture_text", value)
        } else {
            ("opal_std_work_capture_word", word(cg, value, param)?)
        };
        let abi = ctx
            .void_type()
            .fn_type(&[raw.into(), int.into(), payload.get_type().into()], false);
        b.build_call(
            declare(&cg.module, name, abi),
            &[task.into(), ordinal(cg, index)?, payload.into()],
            "",
        )?;
    }
    Ok(task)
}

/// The factory runs only on the owner. Its element borrow ends after
/// capture, before the independently owned child can be scheduled.
pub(in crate::codegen) fn mapped_job<'ctx>(
    cg: &CodegenContext<'ctx>,
    env: &mut CodegenEnv<'ctx>,
    mapper: &Expr,
    signature: &CoreType,
    value: BasicValueEnum<'ctx>,
) -> Result<BasicValueEnum<'ctx>, CodegenError> {
    let CoreType::Function {
        ref parameters,
        ref return_types,
        ref error_types,
        ..
    } = *signature
    else {
        return Err(CodegenError::new("missing worker mapper signature"));
    };
    let [ref result] = *return_types.as_slice() else {
        return Err(CodegenError::new("missing worker mapper result"));
    };
    let Expr::Identifier { ref name, .. } = *mapper.direct_callee() else {
        return Err(CodegenError::new("expected named worker mapper"));
    };
    let block = cg
        .builder
        .get_insert_block()
        .ok_or_else(|| CodegenError::new("missing worker factory"))?;
    let target = resolve_callee_function(cg, env, mapper.direct_callee(), None)?;
    let scan = crate::codegen::suspension::scans::Scan::binding(env, target, name);
    let checked = !error_types.is_empty();
    let entry = thunk(cg, target, scan, parameters, result, checked, None)?;
    cg.builder.position_at_end(block);
    capture(cg, entry, parameters, result, checked, false, vec![value])
}
