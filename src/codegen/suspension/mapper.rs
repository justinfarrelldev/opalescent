//! Bounded mapper adapters borrow the source snapshot and captured closure
//! only while constructing one child. The cold factory takes its own shares.
use super::{CodegenContext, CodegenEnv, CodegenError, closure, declare, start};
use crate::ast::Expr;
use crate::codegen::{
    binding_store, expressions, expressions_array, functions_call::native::indirect,
    native_callable, statements::inference,
};
use crate::type_system::{async_types, types::CoreType};
use inkwell::{
    AddressSpace,
    module::Linkage,
    values::{BasicValueEnum, CallableValue, FunctionValue, PointerValue},
};

/// Generated adapters have fixed argument lists; never substitute a null
/// capture when the signature and wrapper disagree.
fn parameter(function: FunctionValue<'_>, index: u32) -> Result<BasicValueEnum<'_>, CodegenError> {
    function
        .get_nth_param(index)
        .ok_or_else(|| CodegenError::new("missing map adapter parameter"))
}

/// Both normal completion and abandonment of the cold wrapper own exactly
/// one share of each captured operand.
fn drop_inputs<'ctx>(
    cg: &CodegenContext<'ctx>,
    source: Option<&CoreType>,
    callback: Option<&CoreType>,
) -> Result<PointerValue<'ctx>, CodegenError> {
    let raw = cg.context.i8_type().ptr_type(AddressSpace::default());
    // A stream's runtime owner already retires the receiver itself.
    let args = vec![raw.into(); if source.is_some() { 2 } else { 1 }];
    let ty = cg.context.void_type().fn_type(&args, false);
    let drop = cg
        .module
        .add_function("__opal.map.drop", ty, Some(Linkage::Internal));
    cg.builder
        .position_at_end(cg.context.append_basic_block(drop, "entry"));
    let captures = [(u32::from(source.is_some()), callback), (0, source)];
    for (index, capture) in captures {
        let Some(capture) = capture else {
            continue;
        };
        binding_store::release_binding_value_if_needed(
            cg,
            capture,
            parameter(drop, index)?,
            "map capture",
        )?;
    }
    cg.builder.build_return(None)?;
    Ok(drop.as_global_value().as_pointer_value())
}

/// The owner has already reserved a permit. Read exactly one element and
/// invoke the closure thunk through its actual application or native ABI.
fn factory<'ctx>(
    cg: &CodegenContext<'ctx>,
    env: &mut CodegenEnv<'ctx>,
    callback: &CoreType,
    each: bool,
    parallel: Option<&Expr>,
) -> Result<PointerValue<'ctx>, CodegenError> {
    let CoreType::Function {
        ref parameters,
        ref return_types,
        ref error_types,
        ..
    } = *callback
    else {
        return Err(CodegenError::new("missing mapper signature"));
    };
    let [ref element] = *parameters.as_slice() else {
        return Err(CodegenError::new("expected unary mapper"));
    };
    // Query the caller before switching to the adapter's non-native block.
    let native_caller = native_callable::active(cg);
    let ctx = cg.context;
    let b = &cg.builder;
    let raw = ctx.i8_type().ptr_type(AddressSpace::default());
    let mut args = vec![raw.into(), raw.into()];
    if !each {
        args.push(ctx.i64_type().into());
    }
    let ty = raw.fn_type(&args, false);
    let make = cg
        .module
        .add_function("__opal.map.make", ty, Some(Linkage::Internal));
    b.position_at_end(ctx.append_basic_block(make, "entry"));
    let receiver = parameter(make, u32::from(!each))?.into_pointer_value();
    let slot = if each {
        use inkwell::types::BasicType as _;
        let item = crate::codegen::types::core_type_to_llvm(ctx, element);
        b.build_pointer_cast(
            parameter(make, 1)?.into_pointer_value(),
            item.ptr_type(AddressSpace::default()),
            "handler.item",
        )?
    } else {
        let source = parameter(make, 0)?.into_pointer_value();
        let index = parameter(make, 2)?.into_int_value();
        let data = expressions_array::load_array_data_ptr_for_element_type(
            cg, env, source, element, "map",
        )?;
        // SAFETY: runtime admission bounds the index by the length of this
        // same retained array. The array remains live until every join finishes.
        unsafe { b.build_in_bounds_gep(data, &[index], "map.slot")? }
    };
    let value = b.build_load(slot, "map.value")?;
    if let Some(mapper) = parallel {
        let job =
            crate::codegen::functions_call::worker::mapped_job(cg, env, mapper, callback, value)?;
        b.build_return(Some(&job))?;
        return Ok(make.as_global_value().as_pointer_value());
    }
    let (abi, outcome) = if native_caller {
        let (abi, outcome) = indirect::abi(cg, parameters, return_types, error_types)?;
        (abi, Some(outcome))
    } else {
        (
            indirect::application_abi(cg, parameters, return_types, error_types)?,
            None,
        )
    };
    let code = closure::code(cg, receiver)?;
    let signature = closure::signature(cg, abi, 1)?;
    let typed = b.build_pointer_cast(
        code,
        signature.ptr_type(AddressSpace::default()),
        "map.factory",
    )?;
    let function =
        CallableValue::try_from(typed).map_err(|()| CodegenError::new("invalid mapper ABI"))?;
    let result = b
        .build_call(function, &[value.into(), receiver.into()], "map.result")?
        .try_as_basic_value()
        .basic()
        .ok_or_else(|| CodegenError::new("missing mapper result"))?;
    let job = if let Some(native) = outcome {
        let packet = result.into_struct_value();
        let edges = native.branch_after_call(cg, packet)?;
        b.position_at_end(edges.aborted);
        let abort = declare(
            &cg.module,
            "opal_async_map_factory_abort",
            ctx.void_type().fn_type(&[ctx.i64_type().into()], false),
        );
        b.build_call(abort, &[edges.failure_identity.into()], "")?;
        b.build_return(Some(&raw.const_null()))?;
        b.position_at_end(edges.completed);
        native
            .completed_application_value(cg, packet)?
            .ok_or_else(|| CodegenError::new("missing native mapper result"))?
    } else {
        result
    };
    b.build_return(Some(&job))?;
    Ok(make.as_global_value().as_pointer_value())
}

/// A listener keeps lexical close authority. The dispatcher retains a share
/// only when the remaining arguments have finished evaluation.
fn capture_source<'ctx>(
    cg: &CodegenContext<'ctx>,
    env: &mut CodegenEnv<'ctx>,
    source: &Expr,
    ty: &CoreType,
    scoped: bool,
) -> Result<BasicValueEnum<'ctx>, CodegenError> {
    if !scoped {
        return binding_store::lower_initializer(cg, env, source, ty);
    }
    let Expr::Member { ref object, .. } = *source.direct_callee() else {
        return Err(CodegenError::new("missing scoped listener projection"));
    };
    super::channel::borrow(cg, env, object)
}

/// Capture in source order under an operand frame. Neither validation nor
/// member construction occurs until the scheduler starts this cold wrapper.
pub(in crate::codegen) fn emit<'ctx>(
    cg: &CodegenContext<'ctx>,
    env: &mut CodegenEnv<'ctx>,
    args: &[Expr],
    kind: async_types::Consumer,
) -> Result<BasicValueEnum<'ctx>, CodegenError> {
    let each = kind == async_types::Consumer::Each;
    let parallel = kind == async_types::Consumer::MapThreaded;
    let (source, limit, mapper) = match *args {
        [ref source, ref mapper] if parallel => (source, None, mapper),
        [ref source, ref limit, ref mapper] if !parallel => (source, Some(limit), mapper),
        _ => return Err(CodegenError::new("invalid bounded mapping")),
    };
    let callback = inference::batch_operand(env, mapper)
        .ok_or_else(|| CodegenError::new("missing checked mapper signature"))?;
    let CoreType::Function {
        parameters,
        return_types,
        error_types,
        ..
    } = async_types::root_signature(callback.clone())
    else {
        return Err(CodegenError::new("invalid mapper callback"));
    };
    let [ref element] = *parameters.as_slice() else {
        return Err(CodegenError::new("missing mapper element type"));
    };
    let source_type = if each {
        inference::batch_operand(env, source)
            .ok_or_else(|| CodegenError::new("missing stream layout"))?
    } else {
        CoreType::Array(Box::new(element.clone()))
    };
    let ctx = cg.context;
    let b = &cg.builder;
    let caller = b
        .get_insert_block()
        .ok_or_else(|| CodegenError::new("missing map capture block"))?;
    let make = factory(cg, env, &callback, each, parallel.then_some(mapper))?;
    let release = drop_inputs(
        cg,
        (!each).then_some(&source_type),
        (!parallel).then_some(&callback),
    )?;
    b.position_at_end(caller);
    let dispose = start::visitor(cg, &return_types, &error_types)?;
    env.enter_operand_scope();
    let http = each && source_type == async_types::requests();
    let scoped = http || (each && source_type == async_types::connections());
    let inputs = capture_source(cg, env, source, &source_type, scoped)?;
    let length = if each {
        None
    } else {
        Some(expressions_array::load_array_length_from_value(
            cg,
            env,
            inputs.into_pointer_value(),
            "map",
        )?)
    };
    let (capacity, dynamic) = admission(cg, env, limit)?;
    let receiver = if parallel {
        ctx.i8_type()
            .ptr_type(AddressSpace::default())
            .const_null()
            .into()
    } else {
        binding_store::lower_initializer(cg, env, mapper, &callback)?
    };
    let flag = |value| ctx.i32_type().const_int(u64::from(value), false);
    let mut operands = vec![inputs];
    if let Some(count) = length {
        operands.push(count.into());
    }
    operands.extend([
        BasicValueEnum::from(capacity),
        receiver,
        make.into(),
        release.into(),
        dispose.into(),
    ]);
    let name = if each {
        let checked = dynamic
            || !error_types.is_empty()
            || async_types::channels::pull(&source_type)
                .is_some_and(|(_, errors)| !errors.is_empty());
        operands.push(flag(checked).into());
        if http {
            "opal_std_http_each"
        } else if scoped {
            "opal_std_tcp_each"
        } else {
            "opal_std_channel_each"
        }
    } else {
        operands.push(flag(!error_types.is_empty()).into());
        operands.push(flag(dynamic).into());
        "opal_async_map_concurrent"
    };
    let job = construct(cg, name, operands)?;
    if parallel && error_types.is_empty() {
        configure_values(cg, job, &return_types)?;
    }
    env.finish_construction(cg)?;
    Ok(job)
}

/// Parallel maps reserve a window of two running and four queued jobs.
/// Only an explicit dynamic limit adds an admission error lane.
fn admission<'ctx>(
    cg: &CodegenContext<'ctx>,
    env: &mut CodegenEnv<'ctx>,
    limit: Option<&Expr>,
) -> Result<(inkwell::values::IntValue<'ctx>, bool), CodegenError> {
    let Some(expr) = limit else {
        return Ok((cg.context.i32_type().const_int(6, false), false));
    };
    if let Some(n) = async_types::limits::constant_limit(expr) {
        let positive = u64::try_from(n)
            .map_err(|err| CodegenError::new(format!("invalid checked limit: {err}")))?;
        return Ok((cg.context.i32_type().const_int(positive, false), false));
    }
    let value = expressions::codegen_expression(cg, env, expr, Some(&CoreType::Int32))?;
    Ok((value.into_int_value(), true))
}

/// Invoke the selected cold constructor using the checked target ABI.
fn construct<'ctx>(
    cg: &CodegenContext<'ctx>,
    name: &str,
    operands: Vec<BasicValueEnum<'ctx>>,
) -> Result<BasicValueEnum<'ctx>, CodegenError> {
    let raw = cg.context.i8_type().ptr_type(AddressSpace::default());
    let signature = operands
        .iter()
        .map(|v| v.get_type().into())
        .collect::<Vec<_>>();
    let constructor = declare(&cg.module, name, raw.fn_type(&signature, false));
    let values = operands.into_iter().map(Into::into).collect::<Vec<_>>();
    cg.builder
        .build_call(constructor, &values, "map.cold")?
        .try_as_basic_value()
        .basic()
        .ok_or_else(|| CodegenError::new("missing map handle"))
}

/// A packetless void map uses a zero stride. Every non-void element
/// moves from a worker's local import into the published array prefix.
fn configure_values<'ctx>(
    cg: &CodegenContext<'ctx>,
    job: BasicValueEnum<'ctx>,
    results: &[CoreType],
) -> Result<(), CodegenError> {
    use crate::codegen::expressions_array::{array_drop_children_fn_ptr, array_element_layout};
    let [ref element] = *results else {
        return Err(CodegenError::new("missing map result"));
    };
    let word = cg.context.i64_type();
    let (size, align) = if *element == CoreType::Unit {
        (word.const_zero(), word.const_int(1, false))
    } else {
        array_element_layout(cg, element)?
    };
    let drop = array_drop_children_fn_ptr(cg, element)?;
    let signature = cg.context.void_type().fn_type(
        &[
            job.get_type().into(),
            word.into(),
            word.into(),
            drop.get_type().into(),
        ],
        false,
    );
    let configure = declare(&cg.module, "opal_std_map_values", signature);
    cg.builder.build_call(
        configure,
        &[job.into(), size.into(), align.into(), drop.into()],
        "",
    )?;
    Ok(())
}
