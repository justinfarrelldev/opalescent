//! Native callable values share one verified source outcome ABI.
use super::{context::CodegenContext, error::CodegenError, expressions::CodegenEnv};
use crate::{
    ast::{Expr, Type},
    type_system::types::CoreType,
};
use inkwell::values::BasicValueEnum;

/// Test functions are recognized by their explicit declaration metadata.
pub(super) fn active(ctx: &CodegenContext<'_>) -> bool {
    ctx.builder
        .get_insert_block()
        .and_then(inkwell::basic_block::BasicBlock::get_parent)
        .is_some_and(|function| ctx.native_function_outcome(function).is_some())
}

/// Inline callbacks need an isolated body for native outcomes or stop unwind.
pub(super) fn needs_lifting(ctx: &CodegenContext<'_>) -> bool {
    active(ctx)
        || super::expressions::current_function(ctx).is_ok_and(super::suspension::can_unwind)
}

/// Borrowed literals require the source ABI even in a synchronous caller.
/// Inference and dispatch must agree so the caller selects the right drop.
pub(super) fn lift_immediate(ctx: &CodegenContext<'_>, expr: &Expr) -> bool {
    matches!(*expr, Expr::Lambda { ref params, .. } if needs_lifting(ctx) || params.iter().any(|param| param.borrow_kind != crate::ast::BorrowKind::Owned))
}

/// Checker already verified the full error set. Codegen annotations can
/// retain set aliases, so decide thunk creation and share ownership by the
/// concrete argument ABI, never by comparing those alias spellings.
pub(super) fn specialized_printer(actual: &CoreType, expected: &CoreType) -> bool {
    use crate::type_system::async_types::{generic_diagnostic, generic_print};
    (generic_print(actual) || generic_diagnostic(actual))
        && matches!(*expected, CoreType::Function { ref parameters, .. } if matches!(parameters.as_slice(), &[ref input] if !matches!(*input, CoreType::Variable(_))))
}

/// Convert a checked named source function to the ordinary opaque function value.
pub(super) fn named<'ctx>(
    ctx: &CodegenContext<'ctx>,
    env: &CodegenEnv<'ctx>,
    name: &str,
    expected: Option<&CoreType>,
) -> Result<Option<BasicValueEnum<'ctx>>, CodegenError> {
    if let Some(binding) = env.variables.get(name) {
        if let Some(ty @ &CoreType::Function { .. }) = expected {
            if specialized_printer(&binding.core_type, ty) {
                let symbol =
                    if crate::type_system::async_types::generic_diagnostic(&binding.core_type) {
                        "opal_async_diagnostic"
                    } else {
                        "opal_async_print_async"
                    };
                return scheduler_value(ctx, env, symbol, ty).map(Some);
            }
        }
        return Ok(None);
    }
    if env.value_accessors.contains_key(name) {
        return Ok(None);
    }
    if env.native_double_calls.contains_key(name) {
        return Err(CodegenError::new(
            "indirect interception of a doubled source import is unsupported",
        ));
    }
    let Some(
        signature @ &CoreType::Function {
            ref parameters,
            ref return_types,
            ref error_types,
            ..
        },
    ) = expected
        .filter(|ty| matches!(**ty, CoreType::Function { .. }))
        .or_else(|| env.imported_signatures.get(name))
    else {
        return Ok(None);
    };
    let native = active(ctx);
    let symbol = env
        .imported_functions
        .get(name)
        .map_or(name, String::as_str);
    if symbol.strip_prefix("opal_async_").is_some_and(|builtin| {
        use crate::type_system::async_types;
        async_types::HTTP_CONSTRUCTORS.contains(&builtin)
            || async_types::DEBUG_FUNCTIONS.contains(&builtin)
            || async_types::SCHEDULER_FUNCTIONS.contains(&builtin)
                && (async_types::is_async_callable(signature) || builtin == "diagnostic")
    }) {
        return scheduler_value(ctx, env, symbol, signature).map(Some);
    }
    let function = ctx
        .module
        .get_function(symbol)
        .ok_or_else(|| CodegenError::new("callback must name a concrete native source function"))?;
    if super::suspension::scans::standard_count(env, function, name) {
        return super::suspension::scans::callback(ctx, signature, None, false).map(Some);
    }
    if let Some(scan) = super::suspension::scans::Scan::binding(env, function, name) {
        return super::suspension::scans::callback(ctx, signature, Some(scan), false).map(Some);
    }
    let (abi, _) = super::functions_call::native::indirect::callback_abi(
        ctx,
        parameters,
        return_types,
        error_types,
    )?;
    if ctx.native_function_outcome(function).is_some() != native || function.get_type() != abi {
        return Err(CodegenError::new(
            "foreign or incompatible source callback ABI is unsupported in native tests",
        ));
    }
    if crate::type_system::async_types::is_async_callable(signature) {
        return super::suspension::closure::create(ctx, env, function, &[]).map(Some);
    }
    let erased = super::types::core_type_to_llvm(ctx.context, signature).into_pointer_type();
    Ok(Some(
        ctx.builder
            .build_pointer_cast(
                function.as_global_value().as_pointer_value(),
                erased,
                "source.callback.value",
            )?
            .into(),
    ))
}

/// Runtime factories return raw cold handles. A native test callback must
/// additionally return the completed test outcome, never reinterpret a handle
/// as a struct or treat a checked error as an assertion abort.
fn scheduler_value<'ctx>(
    ctx: &CodegenContext<'ctx>,
    env: &CodegenEnv<'ctx>,
    symbol: &str,
    signature: &CoreType,
) -> Result<BasicValueEnum<'ctx>, CodegenError> {
    use super::functions_call::native::indirect;
    use inkwell::module::Linkage;
    let CoreType::Function {
        ref parameters,
        ref return_types,
        ref error_types,
        ..
    } = *signature
    else {
        return Err(CodegenError::new("scheduler callback requires a signature"));
    };
    let diagnostic = symbol == "opal_async_diagnostic";
    let target = if diagnostic || symbol == "opal_async_print_async" {
        // The erased pointer entry handles text; polymorphic invocations
        // select a concrete numeric entry before evaluating the argument.
        let input = match parameters.first() {
            Some(&CoreType::Variable(_)) => &CoreType::String,
            Some(ty) => ty,
            None => return Err(CodegenError::new("missing print parameter")),
        };
        super::suspension::typed_print(
            ctx,
            input,
            super::types::core_type_to_llvm(ctx.context, input),
            diagnostic,
        )?
    } else {
        ctx.module
            .get_function(symbol)
            .ok_or_else(|| CodegenError::new("missing scheduler factory"))?
    };
    if target.get_type() != indirect::application_abi(ctx, parameters, return_types, error_types)? {
        return Err(CodegenError::new("scheduler callback signature mismatch"));
    }
    let factory = if active(ctx) {
        let (ty, outcome) = indirect::abi(ctx, parameters, return_types, error_types)?;
        let wrapper =
            ctx.module
                .add_function("__opal.scheduler.callback", ty, Some(Linkage::Internal));
        let saved = ctx
            .builder
            .get_insert_block()
            .ok_or_else(|| CodegenError::new("missing callback use site"))?;
        ctx.builder
            .position_at_end(ctx.context.append_basic_block(wrapper, "entry"));
        let args = wrapper.get_param_iter().map(Into::into).collect::<Vec<_>>();
        let result = ctx
            .builder
            .build_call(target, &args, "cold")?
            .try_as_basic_value()
            .basic();
        let completed = outcome.build_completed(ctx, result)?;
        ctx.builder.build_return(Some(&completed))?;
        ctx.builder.position_at_end(saved);
        wrapper
    } else {
        target
    };
    // Synchronous builtins use a plain function pointer, not a managed
    // async closure. Native workers still need the outcome adapter above.
    if !crate::type_system::async_types::is_async_callable(signature) {
        let erased = super::types::core_type_to_llvm(ctx.context, signature).into_pointer_type();
        return Ok(ctx
            .builder
            .build_pointer_cast(
                factory.as_global_value().as_pointer_value(),
                erased,
                "builtin.value",
            )?
            .into());
    }
    super::suspension::closure::create(ctx, env, factory, &[])
}

/// Convert a non-polymorphic lambda signature using the enclosing concrete type bindings.
pub(super) fn signature(env: &CodegenEnv<'_>, expr: &Expr) -> Result<CoreType, CodegenError> {
    let Expr::Lambda {
        ref params,
        ref return_types,
        ref error_types,
        ref generic_params,
        ref metadata,
        span,
        ..
    } = *expr
    else {
        return Err(CodegenError::new("expected source lambda"));
    };
    if generic_params
        .as_ref()
        .is_some_and(|types| !types.is_empty())
    {
        return Err(CodegenError::new(
            "generic local lambda requires concrete specialization",
        ));
    }
    let map = |ty: &Type| super::native_generics::annotation(env, ty);
    let function = CoreType::Function {
        generic_params: Vec::new(),
        parameters: params
            .iter()
            .map(|p| map(&p.param_type))
            .collect::<Result<Vec<_>, _>>()?,
        return_types: return_types
            .iter()
            .map(map)
            .collect::<Result<Vec<_>, _>>()?,
        error_types: error_types
            .iter()
            .map(|name| {
                map(&Type::Basic {
                    name: name.clone(),
                    span,
                })
            })
            .collect::<Result<Vec<_>, _>>()?,
    };
    Ok(crate::type_system::async_types::callable(
        function,
        metadata.is_async,
    ))
}

/// Emit a local function in an isolated lexical environment, then resume its creator.
pub(super) fn lambda<'ctx>(
    ctx: &CodegenContext<'ctx>,
    env: &mut CodegenEnv<'ctx>,
    expr: &Expr,
) -> Result<BasicValueEnum<'ctx>, CodegenError> {
    let Expr::Lambda {
        ref params,
        ref body,
        ref captured_variables,
        span,
        ..
    } = *expr
    else {
        return Err(CodegenError::new("expected source lambda"));
    };
    if params
        .iter()
        .any(|parameter| parameter.borrow_kind != crate::ast::BorrowKind::Owned)
    {
        return Err(CodegenError::new(
            "borrowed lambda parameters are not representable in the source function-value ABI",
        ));
    }
    if matches!(*expr, Expr::Lambda { ref metadata, .. } if metadata.is_async) {
        let (factory, _, captures) = lift(ctx, env, expr)?;
        return super::suspension::closure::create(ctx, env, factory, &captures);
    }
    if captured_variables
        .iter()
        .any(|name| env.variables.contains_key(name))
    {
        return Err(CodegenError::new(
            "capturing function values require a closure representation in native tests",
        ));
    }
    let signature = signature(env, expr)?;
    let function = emit_lambda(ctx, env, params, &signature, body, span)?;
    let erased = super::types::core_type_to_llvm(ctx.context, &signature).into_pointer_type();
    Ok(ctx
        .builder
        .build_pointer_cast(
            function.as_global_value().as_pointer_value(),
            erased,
            "source.lambda.value",
        )?
        .into())
}

/// Lift lexical captures into explicit call-local parameters; they cannot escape as a closure.
pub(super) fn immediate<'ctx>(
    ctx: &CodegenContext<'ctx>,
    env: &mut CodegenEnv<'ctx>,
    expr: &Expr,
    args: &[Expr],
    expected: Option<&CoreType>,
) -> Result<BasicValueEnum<'ctx>, CodegenError> {
    use crate::ast::{AstNode, NodeId};
    let (function, signature, captures) = lift(ctx, env, expr)?;
    let span = expr.span();
    let mut inputs = args.to_vec();
    inputs.extend(captures.into_iter().map(|name| Expr::Identifier {
        name,
        span,
        id: NodeId(0),
    }));
    let alias = env.next_name("__native_immediate_lambda");
    // This is still a source call: retain its array ABI and stop check.
    // Lifted captures are owned parameters after the explicit inputs.
    let Expr::Lambda { ref params, .. } = *expr else {
        return Err(CodegenError::new("expected immediate lambda"));
    };
    let mut modes = params
        .iter()
        .map(|param| param.borrow_kind)
        .collect::<Vec<_>>();
    modes.resize(inputs.len(), crate::ast::BorrowKind::Owned);
    env.source_borrow_modes.insert(alias.clone(), modes);
    env.imported_functions.insert(
        alias.clone(),
        function.get_name().to_string_lossy().into_owned(),
    );
    env.imported_signatures.insert(alias.clone(), signature);
    super::functions_call::codegen_call_expression(
        ctx,
        env,
        &Expr::Identifier {
            name: alias,
            span,
            id: NodeId(0),
        },
        None,
        &inputs,
        expected,
    )
}

/// Compiles a non-escaping lambda with an explicit owned argument for each lexical capture.
pub(super) fn lift<'ctx>(
    ctx: &CodegenContext<'ctx>,
    env: &mut CodegenEnv<'ctx>,
    expr: &Expr,
) -> Result<(inkwell::values::FunctionValue<'ctx>, CoreType, Vec<String>), CodegenError> {
    use crate::ast::{BorrowKind, Parameter};
    let Expr::Lambda {
        ref params,
        ref body,
        ref captured_variables,
        span,
        ..
    } = *expr
    else {
        return Err(CodegenError::new("expected source lambda"));
    };
    let mut signature = signature(env, expr)?;
    let CoreType::Function {
        ref mut parameters, ..
    } = signature
    else {
        return Err(CodegenError::new("missing lambda signature"));
    };
    let mut lifted = params.clone();
    let mut captures = Vec::new();
    for name in captured_variables {
        let Some(binding) = env.variables.get(name) else {
            continue;
        };
        parameters.push(binding.core_type.clone());
        lifted.push(Parameter {
            name: name.clone(),
            param_type: Type::Basic {
                name: "void".to_owned(),
                span,
            },
            borrow_kind: BorrowKind::Owned,
            span,
        });
        captures.push(name.clone());
    }
    let function = emit_lambda(ctx, env, &lifted, &signature, body, span)?;
    Ok((function, signature, captures))
}

/// Emit a typed body and restore the caller insertion point even on failure.
fn emit_lambda<'ctx>(
    ctx: &CodegenContext<'ctx>,
    env: &mut CodegenEnv<'ctx>,
    params: &[crate::ast::Parameter],
    signature: &CoreType,
    body: &crate::ast::LambdaBody,
    span: crate::token::Span,
) -> Result<inkwell::values::FunctionValue<'ctx>, CodegenError> {
    let caller = ctx
        .builder
        .get_insert_block()
        .ok_or_else(|| CodegenError::new("source lambda has no enclosing block"))?;
    let parent = caller
        .get_parent()
        .ok_or_else(|| CodegenError::new("source lambda has no enclosing function"))?;
    let name = format!(
        "{}.{}",
        parent.get_name().to_string_lossy(),
        env.next_name("source.lambda")
    );
    let mut nested = module_environment(env);
    // Static captures are names, never caller allocas. Only lexical lambdas
    // inherit these; a specialized module definition has its own namespace.
    let mut lexical = super::scope_tracker::OwnershipFrame::default();
    for frame in &env.scope_stack {
        lexical.templates.extend(frame.templates.clone());
    }
    if !lexical.templates.is_empty() {
        nested.scope_stack.push(lexical);
    }
    let body = super::native_project::source::lambda_body(body, span);
    let result = if active(ctx) {
        if super::suspension::can_unwind(parent)
            && !crate::type_system::async_types::is_async_callable(signature)
        {
            let function =
                super::native_declarations::declare_source_function(ctx, &name, params, signature)?;
            super::suspension::mark_helper(ctx, function);
        }
        super::native_declarations::emit_source_function(
            ctx,
            &mut nested,
            &name,
            params,
            signature,
            &body,
        )
    } else {
        super::native_declarations::emit_application_lambda(
            ctx,
            &mut nested,
            &name,
            params,
            signature,
            &body,
            super::suspension::can_unwind(super::expressions::current_function(ctx)?),
        )
    };
    ctx.builder.position_at_end(caller);
    result
}

/// Share only module metadata; never carry outer allocas, guard slots or cleanup scopes into a function.
pub(super) fn module_environment<'ctx>(env: &CodegenEnv<'ctx>) -> CodegenEnv<'ctx> {
    let mut nested = CodegenEnv::new(env.debug_mode);
    nested.batch_layouts.clone_from(&env.batch_layouts);
    nested
        .imported_functions
        .clone_from(&env.imported_functions);
    nested
        .imported_signatures
        .clone_from(&env.imported_signatures);
    nested
        .source_borrow_modes
        .clone_from(&env.source_borrow_modes);
    nested.value_accessors.clone_from(&env.value_accessors);
    nested
        .owned_string_functions
        .clone_from(&env.owned_string_functions);
    nested
        .current_source_path
        .clone_from(&env.current_source_path);
    nested
        .current_source_text
        .clone_from(&env.current_source_text);
    nested.adt_field_indices.clone_from(&env.adt_field_indices);
    nested.adt_field_layouts.clone_from(&env.adt_field_layouts);
    nested
        .adt_product_layouts
        .clone_from(&env.adt_product_layouts);
    nested
        .adt_layout_aliases
        .clone_from(&env.adt_layout_aliases);
    nested
        .transitive_layouts
        .clone_from(&env.transitive_layouts);
    nested
        .adt_variant_discriminants
        .clone_from(&env.adt_variant_discriminants);
    nested
        .native_assertion_types
        .clone_from(&env.native_assertion_types);
    nested
        .native_double_descriptors
        .clone_from(&env.native_double_descriptors);
    nested
        .native_double_signatures
        .clone_from(&env.native_double_signatures);
    nested
        .native_double_calls
        .clone_from(&env.native_double_calls);
    nested
        .native_generic_parameters
        .clone_from(&env.native_generic_parameters);
    nested
        .native_type_arguments
        .clone_from(&env.native_type_arguments);
    nested
}
