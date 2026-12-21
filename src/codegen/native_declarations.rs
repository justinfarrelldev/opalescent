//! Lower checked source function definitions with explicit native parameter ABI.
use super::binding_store::initialize_binding_value;
use super::context::CodegenContext;
use super::error::CodegenError;
use super::expressions::{CodegenEnv, VariableBinding};
use super::functions_call::{build_function_type, emit_default_return};
use super::statements::{codegen_statement, unwind_scope_without_cleanup};
use super::types::core_type_to_llvm;
use crate::ast::{BorrowKind, Parameter, Stmt};
use crate::type_system::types::CoreType;
use inkwell::AddressSpace;
use inkwell::types::{BasicMetadataTypeEnum, BasicType};
use inkwell::values::FunctionValue;

/// Declare a checked concrete source ABI before emitting any function bodies.
///
/// Native owned arrays are opaque value pointers; reference parameters
/// are addresses of original values, not copied callback-local substitutes.
///
/// # Errors
/// Rejects inconsistent signatures, unresolved generics and invalid lowering.
pub fn declare_source_function<'context>(
    codegen: &CodegenContext<'context>,
    name: &str,
    parameters: &[Parameter],
    signature: &CoreType,
) -> Result<FunctionValue<'context>, CodegenError> {
    let &CoreType::Function {
        ref generic_params,
        parameters: ref parameter_types,
        ref return_types,
        ref error_types,
    } = signature
    else {
        return Err(CodegenError::new(
            "native source declaration requires a checked function signature",
        ));
    };
    if !generic_params.is_empty() {
        return Err(CodegenError::new(
            "generic source functions require concrete monomorphization before native declaration",
        ));
    }
    let llvm_parameters = parameter_abi(codegen, parameters, parameter_types)?;
    let original = build_function_type(codegen, &llvm_parameters, return_types, error_types)?;
    codegen.declare_native_test_function(name, original, None)
}

/// A lifted synchronous lambda uses the same explicit borrow modes in
/// applications and native tests. Only the return wrapper differs.
fn parameter_abi<'context>(
    codegen: &CodegenContext<'context>,
    parameters: &[Parameter],
    parameter_types: &[CoreType],
) -> Result<Vec<BasicMetadataTypeEnum<'context>>, CodegenError> {
    if parameters.len() != parameter_types.len() {
        return Err(CodegenError::new(
            "native source parameter metadata does not match its signature",
        ));
    }
    let llvm_parameters: Vec<BasicMetadataTypeEnum<'context>> = parameters
        .iter()
        .zip(parameter_types)
        .map(|(parameter, core)| {
            let value = core_type_to_llvm(codegen.context, core);
            match parameter.borrow_kind {
                BorrowKind::Owned => value.into(),
                BorrowKind::Ref | BorrowKind::MutableRef => {
                    value.ptr_type(AddressSpace::default()).into()
                }
            }
        })
        .collect();
    Ok(llvm_parameters)
}

/// Compile a checked source body against its previously declared native ABI.
///
/// # Errors
/// Rejects conflicting declarations, duplicate bodies and invalid lowering.
pub fn emit_source_function<'context>(
    codegen: &CodegenContext<'context>,
    env: &mut CodegenEnv<'context>,
    name: &str,
    parameters: &[Parameter],
    signature: &CoreType,
    body: &Stmt,
) -> Result<FunctionValue<'context>, CodegenError> {
    let function = declare_source_function(codegen, name, parameters, signature)?;
    let &CoreType::Function {
        parameters: ref parameter_types,
        ..
    } = signature
    else {
        return Err(CodegenError::new(
            "native source body requires a checked function signature",
        ));
    };
    if function.count_basic_blocks() != 0 {
        return Err(CodegenError::new(
            "native source function body was already emitted",
        ));
    }
    if crate::type_system::async_types::is_async_callable(signature) {
        let factory = super::suspension::cold::constructor(
            codegen,
            name,
            &function.get_type().get_param_types(),
            parameter_types,
            None,
        )?;
        let continuation = crate::type_system::async_types::root_signature(signature.clone());
        let body_name = format!("{}{name}", super::suspension::cold::BODY);
        let resumer = declare_source_function(codegen, &body_name, parameters, &continuation)?;
        super::suspension::mark_cold(codegen, resumer, name);
        emit_source_function(codegen, env, &body_name, parameters, &continuation, body)?;
        return Ok(factory);
    }
    emit_body(codegen, env, function, parameters, signature, body)
}

/// Application lambdas use the same parameter transfer and lexical scopes
/// but no test outcome wrapper. Captures are additional owned arguments.
pub(super) fn emit_application_lambda<'ctx>(
    cg: &CodegenContext<'ctx>,
    env: &mut CodegenEnv<'ctx>,
    name: &str,
    parameters: &[Parameter],
    signature: &CoreType,
    body: &Stmt,
    scheduled: bool,
) -> Result<FunctionValue<'ctx>, CodegenError> {
    let continuation = crate::type_system::async_types::root_signature(signature.clone());
    let CoreType::Function {
        parameters: ref types,
        ref return_types,
        ref error_types,
        ..
    } = continuation
    else {
        return Err(CodegenError::new("missing lifted lambda signature"));
    };
    let inputs = parameter_abi(cg, parameters, types)?;
    let linkage = Some(inkwell::module::Linkage::Internal);
    let ty = build_function_type(cg, &inputs, return_types, error_types)?;
    if !crate::type_system::async_types::is_async_callable(signature) {
        // A provider can be emitted without a current caller. Use the
        // scheduler demand from the checker, not the builder's last block.
        let function = cg.module.add_function(name, ty, linkage);
        if scheduled {
            super::suspension::mark_helper(cg, function);
        }
        return emit_body(cg, env, function, parameters, signature, body);
    }
    let factory = super::suspension::cold::constructor(cg, name, &inputs, types, linkage)?;
    let resumer = cg.module.add_function(
        &format!("{}{name}", super::suspension::cold::BODY),
        ty,
        linkage,
    );
    super::suspension::mark_cold(cg, resumer, name);
    emit_body(cg, env, resumer, parameters, &continuation, body)?;
    Ok(factory)
}

/// Lower a native callable using its eventual result signature, not the
/// factory signature whose sole immediate return is a cold handle.
fn emit_body<'context>(
    codegen: &CodegenContext<'context>,
    env: &mut CodegenEnv<'context>,
    function: FunctionValue<'context>,
    parameters: &[Parameter],
    signature: &CoreType,
    body: &Stmt,
) -> Result<FunctionValue<'context>, CodegenError> {
    let CoreType::Function {
        parameters: ref parameter_types,
        ref return_types,
        ref error_types,
        ..
    } = *signature
    else {
        return Err(CodegenError::new("missing source body signature"));
    };
    codegen
        .builder
        .position_at_end(codegen.context.append_basic_block(function, "entry"));
    env.imported_signatures.insert(
        function.get_name().to_string_lossy().into_owned(),
        signature.clone(),
    );
    if !error_types.is_empty() && super::suspension::needs_frame(function) {
        super::suspension::supervision::mark_fallible(codegen, function);
    }
    env.enter_function_frame(!error_types.is_empty());
    let previous = bind_parameters(codegen, env, function, parameters, parameter_types)?;
    env.current_function_return_types.push(return_types.clone());
    if super::suspension::is_helper(function) {
        super::suspension::loop_checkpoint(codegen, env)?;
    }
    let normalized = crate::ast::declaration_body(
        body,
        !matches!(*return_types.as_slice(), [] | [CoreType::Unit]),
    );
    let result = env.with_loop_isolated(|environment| {
        codegen_statement(codegen, environment, normalized.as_ref())
    });
    env.current_function_return_types.pop();
    result?;
    if codegen
        .builder
        .get_insert_block()
        .is_some_and(|block| block.get_terminator().is_none())
    {
        emit_default_return(codegen, env, return_types)?;
    }
    unwind_scope_without_cleanup(env);
    for (parameter_name, original_binding) in previous {
        if let Some(binding) = original_binding {
            env.variables.insert(parameter_name, binding);
        } else {
            env.variables.remove(&parameter_name);
        }
    }
    Ok(function)
}

/// Previous visible bindings are restored after the parameter scope ends.
type ShadowedParameters<'context> = Vec<(String, Option<VariableBinding<'context>>)>;

/// Borrowed parameters alias original storage and do not acquire RC ownership.
fn bind_parameters<'context>(
    codegen: &CodegenContext<'context>,
    env: &mut CodegenEnv<'context>,
    function: FunctionValue<'context>,
    parameters: &[Parameter],
    types: &[CoreType],
) -> Result<ShadowedParameters<'context>, CodegenError> {
    let mut previous = Vec::new();
    for (index, (parameter, core)) in parameters.iter().zip(types).enumerate() {
        let index = u32::try_from(index).map_err(|error| CodegenError::new(error.to_string()))?;
        let argument = function.get_nth_param(index).ok_or_else(|| {
            CodegenError::new("native source function omitted a declared parameter")
        })?;
        let borrowed = parameter.borrow_kind != BorrowKind::Owned;
        let slot = if borrowed {
            crate::codegen::binding_store::load_borrowed_address(codegen, argument)?
        } else {
            codegen
                .builder
                .build_alloca(argument.get_type(), &parameter.name)?
        };
        previous.push((
            parameter.name.clone(),
            env.variables.insert(
                parameter.name.clone(),
                VariableBinding {
                    alloca: slot,
                    core_type: core.clone(),
                    length: None,
                    capacity: None,
                    is_mutable: parameter.borrow_kind == BorrowKind::MutableRef,
                },
            ),
        ));
        if parameter.borrow_kind == BorrowKind::Ref {
            env.register_readonly_parameter(slot);
        }
        if !borrowed {
            env.register_scope_binding(&parameter.name);
            initialize_binding_value(
                codegen,
                env,
                &parameter.name,
                argument,
                "native parameter",
                !super::suspension::is_cold(function),
            )?;
        }
    }
    Ok(previous)
}
