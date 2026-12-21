//! Typed source callbacks. Async factories have the ordinary application ABI;
//! native-test executions add an independent assertion outcome layer.
use super::{
    BasicValueEnum, CodegenContext, CodegenEnv, CodegenError, CoreType, Expr,
    lower_native_argument, unwrap,
};
use crate::codegen::{native_outcome::NativeOutcomeType, types::core_type_to_llvm};
use inkwell::{AddressSpace, values::CallableValue};

/// Application callbacks return their ordinary result or, for an async
/// signature, the single cold handle rather than its eventual packet.
pub(in crate::codegen) fn application_abi<'ctx>(
    ctx: &CodegenContext<'ctx>,
    parameters: &[CoreType],
    returns: &[CoreType],
    errors: &[CoreType],
) -> Result<inkwell::types::FunctionType<'ctx>, CodegenError> {
    let args = parameters
        .iter()
        .map(|ty| core_type_to_llvm(ctx.context, ty).into())
        .collect::<Vec<_>>();
    super::super::build_function_type(ctx, &args, returns, errors)
}

/// Derive the ordinary owned-parameter callback ABI, then wrap its result.
pub(in crate::codegen) fn abi<'ctx>(
    ctx: &CodegenContext<'ctx>,
    parameters: &[CoreType],
    returns: &[CoreType],
    errors: &[CoreType],
) -> Result<(inkwell::types::FunctionType<'ctx>, NativeOutcomeType<'ctx>), CodegenError> {
    let original = application_abi(ctx, parameters, returns, errors)?;
    let llvm = original.get_param_types();
    let outcome = NativeOutcomeType::new(ctx.context, original.get_return_type());
    Ok((outcome.llvm_type().fn_type(&llvm, false), outcome))
}

/// Select the same result envelope when building and invoking a callback.
pub(in crate::codegen) fn callback_abi<'ctx>(
    ctx: &CodegenContext<'ctx>,
    parameters: &[CoreType],
    returns: &[CoreType],
    errors: &[CoreType],
) -> Result<
    (
        inkwell::types::FunctionType<'ctx>,
        Option<NativeOutcomeType<'ctx>>,
    ),
    CodegenError,
> {
    if crate::codegen::native_callable::active(ctx) {
        let (ty, outcome) = abi(ctx, parameters, returns, errors)?;
        Ok((ty, Some(outcome)))
    } else {
        Ok((application_abi(ctx, parameters, returns, errors)?, None))
    }
}

/// Use only checked source callbacks; foreign pointers are not callbacks.
pub(super) fn lower<'ctx>(
    ctx: &CodegenContext<'ctx>,
    env: &mut CodegenEnv<'ctx>,
    callee: &Expr,
    name: &str,
    args: &[Expr],
) -> Result<Option<BasicValueEnum<'ctx>>, CodegenError> {
    let Some(binding) = env.variables.get(name).cloned() else {
        let Some(signature @ CoreType::Function { .. }) = env
            .value_accessors
            .get(name)
            .map(|value| value.core_type.clone())
        else {
            return Ok(None);
        };
        let value =
            crate::codegen::expressions::codegen_expression(ctx, env, callee, Some(&signature))?;
        return invoke(
            ctx,
            env,
            callee,
            &signature,
            value.into_pointer_value(),
            args,
        )
        .map(Some);
    };
    if !matches!(binding.core_type, CoreType::Function { .. }) {
        return Ok(None);
    }
    let diagnostic = crate::type_system::async_types::generic_diagnostic(&binding.core_type);
    if diagnostic || crate::codegen::suspension::generic_print(&binding.core_type) {
        let [argument] = args else {
            return Err(CodegenError::new("print_async requires one argument"));
        };
        let depth = env.current_scope_depth();
        env.enter_operand_scope();
        let mut cleanup = Vec::new();
        let value = lower_native_argument(ctx, env, callee, 0, argument, None, &mut cleanup)?;
        let factory =
            crate::codegen::suspension::print_factory(ctx, env, argument, value, diagnostic)?;
        let call = ctx
            .builder
            .build_call(factory, &[value.into()], "print.value")?;
        let result = if diagnostic {
            ctx.context.struct_type(&[], false).const_zero().into()
        } else {
            call.try_as_basic_value()
                .basic()
                .ok_or_else(|| CodegenError::new("missing print handle"))?
        };
        super::super::call_arg_cleanup::cleanup_call_argument_temporaries(
            ctx, env, depth, &cleanup,
        )?;
        return Ok(Some(result));
    }
    let pointer = ctx
        .builder
        .build_load(binding.alloca, "source.callback")?
        .into_pointer_value();
    invoke(ctx, env, callee, &binding.core_type, pointer, args).map(Some)
}

/// Call an evaluated source callable, without retaining its lexical storage address.
pub(super) fn invoke<'ctx>(
    ctx: &CodegenContext<'ctx>,
    env: &mut CodegenEnv<'ctx>,
    callee: &Expr,
    signature: &CoreType,
    pointer: inkwell::values::PointerValue<'ctx>,
    args: &[Expr],
) -> Result<BasicValueEnum<'ctx>, CodegenError> {
    let CoreType::Function {
        ref parameters,
        ref return_types,
        ref error_types,
        ..
    } = *signature
    else {
        return Err(CodegenError::new(
            "indirect source call requires a function signature",
        ));
    };
    if args.len() != parameters.len() {
        return Err(CodegenError::new(
            "typed source callback argument count mismatch",
        ));
    }
    let (function_type, outcome) = callback_abi(ctx, parameters, return_types, error_types)?;
    let closure = crate::type_system::async_types::is_async_callable(signature);
    let (function_type, code) = if closure {
        use crate::codegen::suspension::closure;
        (
            closure::signature(ctx, function_type, parameters.len())?,
            closure::code(ctx, pointer)?,
        )
    } else {
        (
            function_type,
            crate::codegen::suspension::scans::scheduled_target(ctx, signature, pointer)?,
        )
    };
    let typed = ctx.builder.build_pointer_cast(
        code,
        function_type.ptr_type(AddressSpace::default()),
        "source.callback.abi",
    )?;
    let function = CallableValue::try_from(typed)
        .map_err(|()| CodegenError::new("invalid native source callback ABI"))?;
    let depth = env.current_scope_depth();
    env.enter_operand_scope();
    if closure {
        // A later argument can suspend, unwind, or rebind the original cell.
        crate::codegen::binding_store::hold_managed_value(
            ctx,
            env,
            signature,
            pointer.into(),
            crate::codegen::binding_store::value_expr_is_borrowed(env, callee),
        )?;
    }
    let mut cleanup = Vec::new();
    let mut lowered = Vec::new();
    for (index, (arg, ty)) in args.iter().zip(parameters).enumerate() {
        lowered.push(
            lower_native_argument(ctx, env, callee, index, arg, Some(ty), &mut cleanup)?.into(),
        );
    }
    if closure {
        lowered.push(pointer.into());
    }
    let call = ctx
        .builder
        .build_call(function, &lowered, "source.callback.outcome")?;
    let value = if function_type.get_return_type().is_none() {
        ctx.context.struct_type(&[], false).const_zero().into()
    } else {
        call.try_as_basic_value()
            .basic()
            .ok_or_else(|| CodegenError::new("typed source callback omitted its outcome"))?
    };
    let completed = if let Some(outcome) = outcome {
        unwrap(ctx, env, outcome, value.into_struct_value(), &cleanup)?
    } else {
        value
    };
    super::super::call_arg_cleanup::cleanup_call_argument_temporaries(ctx, env, depth, &cleanup)?;
    if !closure && outcome.is_none() {
        crate::codegen::suspension::after_helper(ctx, env)?;
    }
    Ok(completed)
}
