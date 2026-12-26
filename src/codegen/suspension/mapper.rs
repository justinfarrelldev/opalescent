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
    callback: &CoreType,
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
    let captures = [(u32::from(source.is_some()), Some(callback)), (0, source)];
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
    let (abi, outcome) = if native_callable::active(cg) {
        let (ty, outcome) = indirect::abi(cg, parameters, return_types, error_types)?;
        (ty, Some(outcome))
    } else {
        (
            indirect::application_abi(cg, parameters, return_types, error_types)?,
            None,
        )
    };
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
    each: bool,
) -> Result<BasicValueEnum<'ctx>, CodegenError> {
    let [ref source, ref limit, ref mapper] = *args else {
        return Err(CodegenError::new("invalid bounded mapping"));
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
    let make = factory(cg, env, &callback, each)?;
    let release = drop_inputs(cg, (!each).then_some(&source_type), &callback)?;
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
    let proof = async_types::limits::constant_limit(limit);
    let capacity = if let Some(n) = proof {
        let positive = u64::try_from(n)
            .map_err(|err| CodegenError::new(format!("invalid checked limit: {err}")))?;
        ctx.i32_type().const_int(positive, false)
    } else {
        expressions::codegen_expression(cg, env, limit, Some(&CoreType::Int32))?.into_int_value()
    };
    let receiver = binding_store::lower_initializer(cg, env, mapper, &callback)?;
    let flag = |value| ctx.i32_type().const_int(u64::from(value), false);
    let raw = ctx.i8_type().ptr_type(AddressSpace::default());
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
        let checked = proof.is_none()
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
        operands.push(flag(proof.is_none()).into());
        "opal_async_map_concurrent"
    };
    let signature = operands
        .iter()
        .map(|v| v.get_type().into())
        .collect::<Vec<_>>();
    let constructor = declare(&cg.module, name, raw.fn_type(&signature, false));
    let values = operands.into_iter().map(Into::into).collect::<Vec<_>>();
    let job = b
        .build_call(constructor, &values, "map.cold")?
        .try_as_basic_value()
        .basic()
        .ok_or_else(|| CodegenError::new("missing map handle"))?;
    env.finish_construction(cg)?;
    Ok(job)
}
