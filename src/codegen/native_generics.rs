//! Demand-driven specialization preserves the native source ABI and defining module.
extern crate alloc;
use self::alloc::{boxed::Box, collections::BTreeMap};
use super::{context::CodegenContext, error::CodegenError, expressions::CodegenEnv};
use crate::{
    ast::{Expr, Type},
    type_system::{substitution::Substitution, types::CoreType},
};

/// Concrete signature and original definition for a deferred body emission.
#[derive(Clone)]
pub(super) struct Specialization {
    /// Canonical generic source definition symbol.
    pub base: String,
    /// Original type parameter names and their concrete values, in declaration order.
    pub arguments: Vec<(String, CoreType)>,
    /// Fully instantiated native function signature.
    pub signature: CoreType,
}

/// A template has no executable ABI until a call supplies concrete arguments.
pub(super) fn is_template(signature: &CoreType) -> bool {
    matches!(*signature,CoreType::Function {ref generic_params,..} if !generic_params.is_empty())
}

/// An immutable name can stand for multiple concrete ABIs in the same
/// scope. Flatten chains at binding time, before any later shadowing.
fn template_name<'scope>(env: &'scope CodegenEnv<'_>, local: &'scope str) -> &'scope str {
    env.scope_stack
        .iter()
        .rev()
        .find_map(|frame| frame.templates.get(local))
        .map_or(local, String::as_str)
}

/// Do not manufacture a pointer to a template that has no executable body.
/// Calls resolve the original checked declaration and demand a concrete ABI.
pub(super) fn bind_template(
    ctx: &CodegenContext<'_>,
    env: &mut CodegenEnv<'_>,
    binding: &crate::ast::LetBinding,
    expr: &Expr,
) -> bool {
    let Expr::Identifier { ref name, .. } = *expr.direct_callee() else {
        return false;
    };
    if binding.is_mutable || binding.type_annotation.is_some() || env.variables.contains_key(name) {
        return false;
    }
    let origin = template_name(env, name);
    if !ctx.cold_origins.contains_key(origin)
        && !env
            .imported_functions
            .get(origin)
            .is_some_and(|symbol| env.native_generic_parameters.contains_key(symbol))
    {
        return false;
    }
    let origin = origin.to_owned();
    env.prepare_binding_shadow(&binding.name);
    let Some(frame) = env.scope_stack.last_mut() else {
        return false;
    };
    frame.templates.insert(binding.name.clone(), origin);
    true
}

/// Normalize explicit and inferred operands before crossing a module boundary.
/// A caller's spelling is not a provider's destructor identity.
pub(super) fn resolve(env: &CodegenEnv<'_>, mapped: CoreType) -> CoreType {
    match mapped {
        // Checked templates retain a type variable where source annotations
        // encode the same parameter as a zero-argument nominal.
        CoreType::Variable(ref var) => env
            .native_type_arguments
            .get(&var.name)
            .cloned()
            .unwrap_or(mapped),
        CoreType::Generic { name, type_args } => {
            if type_args.is_empty() {
                if let Some(concrete) = env.native_type_arguments.get(&name) {
                    return concrete.clone();
                }
            }
            CoreType::Generic {
                name: env.adt_layout_aliases.get(&name).cloned().unwrap_or(name),
                type_args: type_args.into_iter().map(|ty| resolve(env, ty)).collect(),
            }
        }
        CoreType::Array(element) => CoreType::Array(Box::new(resolve(env, *element))),
        CoreType::Function {
            generic_params,
            parameters,
            return_types,
            error_types,
        } => CoreType::Function {
            generic_params,
            parameters: parameters.into_iter().map(|ty| resolve(env, ty)).collect(),
            return_types: return_types
                .into_iter()
                .map(|ty| resolve(env, ty))
                .collect(),
            error_types: error_types.into_iter().map(|ty| resolve(env, ty)).collect(),
        },
        other => other,
    }
}

/// Resolve an explicit type through the caller's concrete type bindings and nominal aliases.
pub(super) fn annotation(env: &CodegenEnv<'_>, source: &Type) -> Result<CoreType, CodegenError> {
    let core = crate::type_system::type_mapping::ast_type_to_core_type(source).map_err(
        |crate::type_system::type_mapping::AstTypeMappingError::TypeNotFound {
             type_name, ..
         }| CodegenError::new(format!("could not lower native generic type '{type_name}'")),
    )?;
    Ok(resolve(env, core))
}

/// Resolve a call without emitting it. Observation, local inference and
/// lowering must all use this same concrete continuation and ownership ABI.
pub(super) fn specialize<'ctx>(
    ctx: &CodegenContext<'ctx>,
    env: &CodegenEnv<'ctx>,
    local: &str,
    explicit: Option<&[Type]>,
    args: &[Expr],
    expected: Option<&CoreType>,
) -> Result<Option<Specialization>, CodegenError> {
    if env.variables.contains_key(local) {
        return Ok(None);
    }
    let local = template_name(env, local);
    let Some(base) = env.imported_functions.get(local).cloned() else {
        return Ok(None);
    };
    if !env.native_generic_parameters.contains_key(&base) && !ctx.cold_origins.contains_key(local) {
        return Ok(None);
    }
    let Some(&CoreType::Function {
        ref generic_params,
        parameters: ref types,
        ref return_types,
        ref error_types,
    }) = env.imported_signatures.get(local)
    else {
        return Err(CodegenError::new(
            "native generic call is missing its checked signature",
        ));
    };
    let mut inferred = BTreeMap::new();
    if explicit.is_none() {
        for (pattern, expr) in types.iter().zip(args) {
            let source = if let Expr::BorrowArgument { ref target, .. } = *expr {
                target.as_ref()
            } else {
                expr
            };
            // An assertion fallback can describe an unspecialized callee's
            // declaration ($async_result), not the constructed Promise<T>.
            // Infer nested calls from their concrete operands first.
            let actual = if matches!(super::reuse::allocation_root(source), &Expr::Call { .. }) {
                super::statements::inference::infer_core_type_from_expr(ctx, env, source)
            } else {
                super::native_assertions::operand_core_type(env, source).unwrap_or_else(|| {
                    super::statements::inference::infer_core_type_from_expr(ctx, env, source)
                })
            };
            infer(pattern, &resolve(env, actual), &mut inferred);
        }
        if let (Some(result), Some(ty)) = (return_types.first(), expected) {
            infer(result, &resolve(env, ty.clone()), &mut inferred);
        }
    }
    let concrete = if let Some(explicit) = explicit {
        explicit
            .iter()
            .map(|ty| annotation(env, ty))
            .collect::<Result<Vec<_>, _>>()?
    } else {
        generic_params.iter().map(|parameter|inferred.get(&parameter.type_var.id).cloned().ok_or_else(||CodegenError::new(format!("could not infer native specialization for '{}'; supply a concrete type argument",parameter.name)))).collect::<Result<Vec<_>,_>>()?
    };
    if concrete.len() != generic_params.len() {
        return Err(CodegenError::new(
            "native specialization type argument count mismatch",
        ));
    }
    let mut subst = Substitution::empty();
    for (parameter, ty) in generic_params.iter().zip(&concrete) {
        subst = subst.compose(&Substitution::single(parameter.type_var.id, ty.clone()));
    }
    let arguments: Vec<_> = generic_params
        .iter()
        .zip(concrete)
        .map(|(param, ty)| (param.name.clone(), ty))
        .collect();
    let signature = CoreType::Function {
        generic_params: Vec::new(),
        parameters: types.iter().map(|ty| subst.apply(ty)).collect(),
        return_types: return_types.iter().map(|ty| subst.apply(ty)).collect(),
        error_types: error_types.iter().map(|ty| subst.apply(ty)).collect(),
    };
    Ok(Some(Specialization {
        base,
        arguments,
        signature,
    }))
}

/// Register a concrete declaration before emitting its body so recursion
/// resolves to the same factory. Native bodies use the project worklist.
pub(super) fn call_alias<'ctx>(
    ctx: &CodegenContext<'ctx>,
    env: &mut CodegenEnv<'ctx>,
    local: &str,
    explicit: Option<&[Type]>,
    args: &[Expr],
    expected: Option<&CoreType>,
) -> Result<Option<String>, CodegenError> {
    let Some(specialization) = specialize(ctx, env, local, explicit, args, expected)? else {
        return Ok(None);
    };
    let origin_name = template_name(env, local);
    if let Some(origin) = ctx.cold_origins.get(origin_name) {
        let signature = specialization.signature.clone();
        let modes = env
            .source_borrow_modes
            .get(origin_name)
            .cloned()
            .unwrap_or_default();
        let alias = env.next_name("__imported_cold");
        let symbol = ctx
            .cold_requests
            .import(ctx, origin, specialization, &modes)?;
        // Presence marks a source call for post-helper stop delivery, even
        // when the concrete helper takes no arguments.
        env.source_borrow_modes.insert(alias.clone(), modes);
        env.imported_signatures.insert(alias.clone(), signature);
        env.imported_functions.insert(alias.clone(), symbol);
        return Ok(Some(alias));
    }
    let Specialization {
        ref base,
        ref arguments,
        ref signature,
    } = specialization;
    let parameters = &env.native_generic_parameters[base];
    let application = ctx.cold_templates.get(base);
    let mut existing = ctx.native_specializations.borrow_mut();
    let symbol = if let Some((symbol, _)) = existing
        .iter()
        .find(|&(_, value)| &value.base == base && &value.arguments == arguments)
    {
        symbol.clone()
    } else {
        let symbol = format!("{base}.specialization.{}", existing.len());
        existing.insert(symbol.clone(), specialization.clone());
        drop(existing);
        if let Some(body) = application {
            let block = ctx
                .builder
                .get_insert_block()
                .ok_or_else(|| CodegenError::new("missing generic caller block"))?;
            let mut nested = super::native_callable::module_environment(env);
            nested.native_type_arguments = arguments.iter().cloned().collect();
            let result = super::native_declarations::emit_application_lambda(
                ctx,
                &mut nested,
                &symbol,
                parameters,
                signature,
                body,
                true,
            );
            ctx.builder.position_at_end(block);
            result?;
        } else {
            super::native_declarations::declare_source_function(
                ctx, &symbol, parameters, signature,
            )?;
        }
        symbol
    };
    let modes = application.map(|_| parameters.iter().map(|p| p.borrow_kind).collect());
    let alias = env.next_name("__native_generic_call");
    if let Some(modes) = modes {
        env.source_borrow_modes.insert(alias.clone(), modes);
    }
    env.imported_signatures
        .insert(alias.clone(), signature.clone());
    env.imported_functions.insert(alias.clone(), symbol);
    Ok(Some(alias))
}

/// Recover a quantified argument from ordinary typed call operands, including nested types.
fn infer(pattern: &CoreType, actual: &CoreType, types: &mut BTreeMap<usize, CoreType>) {
    match (pattern, actual) {
        (&CoreType::Variable(ref var), actual) => {
            types.entry(var.id).or_insert_with(|| actual.clone());
        }
        (&CoreType::Array(ref left), &CoreType::Array(ref right)) => infer(left, right, types),
        (
            &CoreType::Function {
                parameters: ref inputs,
                return_types: ref results,
                error_types: ref failures,
                ..
            },
            &CoreType::Function {
                parameters: ref args,
                return_types: ref outputs,
                error_types: ref errors,
                ..
            },
        ) => {
            for (patterns, concrete) in [(inputs, args), (results, outputs), (failures, errors)] {
                for (formal, supplied) in patterns.iter().zip(concrete) {
                    infer(formal, supplied, types);
                }
            }
        }
        (
            &CoreType::Generic {
                name: ref left,
                type_args: ref left_args,
            },
            &CoreType::Generic {
                name: ref right,
                type_args: ref right_args,
            },
        ) if left == right => {
            for (formal, concrete) in left_args.iter().zip(right_args) {
                infer(formal, concrete, types);
            }
        }
        _ => {}
    }
}
