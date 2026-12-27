#![allow(
    clippy::all,
    clippy::pattern_type_mismatch,
    reason = "internal codegen implementation module"
)]
extern crate alloc;

use crate::ast::{BorrowKind, Decl, Expr, ImportItem, Visibility};
use crate::codegen::binding_store::{initialize_binding_value, retain_new_binding_value_if_needed};
use crate::codegen::context::CodegenContext;
use crate::codegen::error::CodegenError;
use crate::codegen::expressions::{CodegenEnv, ValueAccessorBinding, VariableBinding};
use crate::codegen::statements::{codegen_statement, unwind_scope_without_cleanup};
use crate::codegen::types::core_type_to_llvm;
use crate::type_system::types::CoreType;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use inkwell::AddressSpace;
use inkwell::DLLStorageClass;
use inkwell::module::Linkage;
use inkwell::types::{BasicMetadataTypeEnum, BasicType};
use inkwell::values::FunctionValue;

use crate::codegen::functions_call::declare_external_imported_function;

/// Retain generic async declarations and scheduler helpers for concrete emission.
/// An erased fallback would have the wrong parameter, return and drop ABI.
pub(crate) fn emit_checked_function<'ctx>(
    cg: &mut CodegenContext<'ctx>,
    env: &mut CodegenEnv<'ctx>,
    declaration: &Decl,
    signatures: &alloc::collections::BTreeMap<String, CoreType>,
) -> Result<(), CodegenError> {
    let Decl::Function {
        ref name,
        ref parameters,
        ref body,
        ref metadata,
        ..
    } = *declaration
    else {
        return Err(CodegenError::new("expected checked function declaration"));
    };
    let Some(ty) = signatures.get(name).filter(|ty| {
        (metadata.is_async || cg.scheduler_helpers.contains(name))
            && super::native_generics::is_template(ty)
    }) else {
        return codegen_function_declaration(cg, env, declaration).map(|_| ());
    };
    env.imported_functions.insert(name.clone(), name.clone());
    env.imported_signatures.insert(name.clone(), ty.clone());
    env.native_generic_parameters
        .insert(name.clone(), parameters.clone());
    cg.cold_templates.insert(name.clone(), body.clone());
    Ok(())
}
pub use crate::codegen::functions_call::{
    ast_type_to_core_type_for_signature, build_function_type, codegen_call_expression,
    codegen_guard_expression, codegen_propagate_expression, emit_c_main_wrapper,
    emit_default_return,
};

#[must_use]
pub fn top_level_value_accessor_name(name: &str) -> String {
    format!("__opalescent_value_{name}")
}

/// The source result ABI before async and error-packet lowering. An
/// omitted annotation has exactly the same result as an explicit unit.
pub(crate) fn declaration_results(
    types: Option<&[crate::ast::Type]>,
) -> Result<Vec<CoreType>, CodegenError> {
    let Some(types) = types else {
        return Ok(vec![CoreType::Unit]);
    };
    types
        .iter()
        .map(ast_type_to_core_type_for_signature)
        .collect()
}

#[doc = "Lower a function declaration and optionally emit a C main wrapper."]
#[expect(
    clippy::too_many_lines,
    reason = "Function declaration requires complex parameter binding"
)]
pub fn codegen_function_declaration<'context>(
    codegen_context: &CodegenContext<'context>,
    env: &mut CodegenEnv<'context>,
    declaration: &Decl,
) -> Result<FunctionValue<'context>, CodegenError> {
    let &Decl::Function {
        ref name,
        ref parameters,
        ref return_types,
        ref error_types,
        ref body,
        ref metadata,
        is_entry,
        ref visibility,
        ..
    } = declaration
    else {
        return Err(CodegenError::new(String::from(
            "expected function declaration",
        )));
    };

    if name.starts_with("opal_std_") {
        return Err(CodegenError::new(format!(
            "function '{name}' uses the opal_std_ prefix reserved for standard helpers"
        )));
    }

    let parameter_core_types = parameters
        .iter()
        .map(|parameter| {
            ast_type_to_core_type_for_signature(&parameter.param_type)
                .map(|ty| super::native_generics::resolve(env, ty))
        })
        .collect::<Result<Vec<_>, _>>()?;
    let returns = declaration_results(return_types.as_deref())?;
    let error_core_types = error_types
        .iter()
        .map(|error_type| CoreType::Generic {
            name: error_type.clone(),
            type_args: Vec::new(),
        })
        .collect::<Vec<_>>();
    let cold = metadata.is_async && !is_entry;
    env.imported_signatures.insert(
        name.clone(),
        crate::type_system::async_types::callable(
            CoreType::Function {
                parameters: parameter_core_types.clone(),
                return_types: returns.clone(),
                error_types: error_core_types.clone(),
                generic_params: Vec::new(),
            },
            cold,
        ),
    );
    let function_returns_owned_string =
        !is_entry && !cold && returns.len() == 1 && returns.first() == Some(&CoreType::String);
    let function_name = if is_entry {
        format!("__opalescent_entry_{name}")
    } else if cold {
        format!("{}{name}", super::suspension::cold::BODY)
    } else {
        name.clone()
    };

    let modes: Vec<_> = parameters
        .iter()
        .map(|parameter| parameter.borrow_kind)
        .collect();
    let parameter_types = source_parameter_types(codegen_context, &parameter_core_types, &modes);
    env.source_borrow_modes.insert(name.clone(), modes);
    let function_type = build_function_type(
        codegen_context,
        &parameter_types,
        &returns,
        &error_core_types,
    )?;
    let function_linkage = if is_entry || matches!(*visibility, Visibility::Public) {
        Some(Linkage::External)
    } else {
        Some(Linkage::Internal)
    };
    let factory = cold
        .then(|| {
            super::suspension::cold::constructor(
                codegen_context,
                name,
                &parameter_types,
                &parameter_core_types,
                function_linkage,
            )
        })
        .transpose()?;
    let function = codegen_context.module.add_function(
        function_name.as_str(),
        function_type,
        if cold {
            Some(Linkage::Internal)
        } else {
            function_linkage
        },
    );
    if cold {
        super::suspension::mark_cold(codegen_context, function, name);
    }
    if is_entry && metadata.is_async {
        super::suspension::mark_root(codegen_context, function);
    }
    if metadata.is_async && !error_core_types.is_empty() {
        super::suspension::supervision::mark_fallible(codegen_context, function);
    }
    if function_returns_owned_string {
        env.owned_string_functions.insert(name.clone(), true);
    }

    if (is_entry || matches!(*visibility, Visibility::Public))
        && codegen_context.target.platform == crate::build_system::targets::Platform::Windows
    {
        factory
            .unwrap_or(function)
            .as_global_value()
            .set_dll_storage_class(DLLStorageClass::Export);
    }

    let entry = codegen_context
        .context
        .append_basic_block(function, "entry");
    codegen_context.builder.position_at_end(entry);

    env.enter_function_frame(!error_core_types.is_empty());
    let mut shadowed_parameters = Vec::new();
    for (index, (parameter, core_type)) in parameters.iter().zip(&parameter_core_types).enumerate()
    {
        let value = function
            .get_nth_param(
                u32::try_from(index).map_err(|error| CodegenError::new(error.to_string()))?,
            )
            .ok_or_else(|| CodegenError::new("missing function parameter"))?;
        let borrowed = parameter.borrow_kind != BorrowKind::Owned;
        let alloca = if borrowed {
            crate::codegen::binding_store::load_borrowed_address(codegen_context, value)?
        } else {
            codegen_context
                .builder
                .build_alloca(value.get_type(), parameter.name.as_str())?
        };
        let shadowed = env.variables.insert(
            parameter.name.clone(),
            VariableBinding {
                alloca,
                core_type: core_type.clone(),
                length: None,
                capacity: None,
                is_mutable: parameter.borrow_kind == BorrowKind::MutableRef,
            },
        );
        shadowed_parameters.push((&parameter.name, shadowed));
        if parameter.borrow_kind == BorrowKind::Ref {
            env.register_readonly_parameter(alloca);
        }
        if !borrowed {
            env.register_scope_binding(parameter.name.as_str());
            initialize_binding_value(
                codegen_context,
                env,
                &parameter.name,
                value,
                "function.param.init",
                !cold,
            )?;
        }
    }

    env.current_function_return_types.push(returns.clone());
    if !metadata.is_async && codegen_context.scheduler_helpers.contains(name) {
        super::suspension::mark_helper(codegen_context, function);
        super::suspension::loop_checkpoint(codegen_context, env)?;
    }
    let normalized =
        crate::ast::declaration_body(body, !matches!(*returns.as_slice(), [] | [CoreType::Unit]));
    let body_result = codegen_statement(codegen_context, env, normalized.as_ref());
    env.current_function_return_types.pop();
    body_result?;
    if let Some(block) = codegen_context.builder.get_insert_block() {
        if block.get_terminator().is_none() {
            emit_default_return(codegen_context, env, &returns)?;
        }
    }

    if is_entry {
        emit_c_main_wrapper(
            codegen_context,
            function,
            &returns,
            !error_core_types.is_empty(),
        )?;
    }

    unwind_scope_without_cleanup(env);
    for (parameter_name, shadowed) in shadowed_parameters {
        env.variables.remove(parameter_name);
        if let Some(previous) = shadowed {
            env.variables.insert(parameter_name.clone(), previous);
        }
    }
    Ok(factory.unwrap_or(function))
}

#[expect(
    clippy::too_many_lines,
    reason = "top-level declarations handle cache initialization and RC bookkeeping together"
)]
pub fn codegen_top_level_value_declaration<'context>(
    codegen_context: &CodegenContext<'context>,
    env: &mut CodegenEnv<'context>,
    binding_name: &str,
    initializer: &Expr,
    visibility: &Visibility,
    core_type: &CoreType,
) -> Result<(), CodegenError> {
    let accessor_name = top_level_value_accessor_name(binding_name);
    let value_type = core_type_to_llvm(codegen_context.context, core_type);
    let linkage = if matches!(*visibility, Visibility::Public) {
        Some(Linkage::External)
    } else {
        Some(Linkage::Internal)
    };
    let accessor_function = codegen_context
        .module
        .get_function(accessor_name.as_str())
        .unwrap_or_else(|| {
            codegen_context.module.add_function(
                accessor_name.as_str(),
                value_type.fn_type(&[], false),
                linkage,
            )
        });
    if matches!(*visibility, Visibility::Public)
        && codegen_context.target.platform == crate::build_system::targets::Platform::Windows
    {
        accessor_function
            .as_global_value()
            .set_dll_storage_class(DLLStorageClass::Export);
    }

    let cache_name = format!("{accessor_name}.cache");
    let cache_global = codegen_context
        .module
        .get_global(cache_name.as_str())
        .unwrap_or_else(|| {
            codegen_context
                .module
                .add_global(value_type, None, cache_name.as_str())
        });
    cache_global.set_linkage(Linkage::Internal);
    cache_global.set_initializer(&value_type.const_zero());

    let stamp = if codegen_context.repeatable_entry {
        codegen_context.context.i64_type()
    } else {
        codegen_context.context.bool_type()
    };
    let init_name = format!("{accessor_name}.initialized");
    let init_global = codegen_context
        .module
        .get_global(init_name.as_str())
        .unwrap_or_else(|| {
            codegen_context
                .module
                .add_global(stamp, None, init_name.as_str())
        });
    init_global.set_linkage(Linkage::Internal);
    init_global.set_initializer(&stamp.const_zero());

    let entry_block = codegen_context
        .context
        .append_basic_block(accessor_function, "entry");
    let cached_block = codegen_context
        .context
        .append_basic_block(accessor_function, "cached");
    let init_block = codegen_context
        .context
        .append_basic_block(accessor_function, "init");
    codegen_context.builder.position_at_end(entry_block);
    let init_flag = codegen_context
        .builder
        .build_load(init_global.as_pointer_value(), "value.init.flag")?
        .into_int_value();
    // Ordinary executables keep their single bit. A reusable image owns
    // one root share per initialized cache *per run*, never per mapping.
    let current = if codegen_context.repeatable_entry {
        let module = &codegen_context.module;
        let symbol = "opal_std_root_generation";
        let generation = module
            .get_global(symbol)
            .unwrap_or_else(|| module.add_global(stamp, None, symbol));
        codegen_context
            .builder
            .build_load(generation.as_pointer_value(), "root.generation")?
            .into_int_value()
    } else {
        stamp.const_int(1, false)
    };
    let is_initialized = codegen_context.builder.build_int_compare(
        inkwell::IntPredicate::EQ,
        init_flag,
        current,
        "value.init.ready",
    )?;
    codegen_context
        .builder
        .build_conditional_branch(is_initialized, cached_block, init_block)?;

    codegen_context.builder.position_at_end(cached_block);
    let cached_value = codegen_context
        .builder
        .build_load(cache_global.as_pointer_value(), "value.cached.load")?;
    retain_new_binding_value_if_needed(codegen_context, core_type, cached_value)?;
    codegen_context.builder.build_return(Some(&cached_value))?;

    codegen_context.builder.position_at_end(init_block);
    // Named guard bindings belong to this invocation, not the cache or the
    // caller. Operand scopes alone cannot own their separate lexical shares.
    env.enter_function_frame(false);
    if codegen_context.scheduler_helpers.contains(binding_name) {
        super::suspension::mark_helper(codegen_context, accessor_function);
        super::suspension::loop_checkpoint(codegen_context, env)?;
    }
    let initialized_value = crate::codegen::expressions::codegen_expression(
        codegen_context,
        env,
        initializer,
        Some(core_type),
    )?;
    retain_new_binding_value_if_needed(codegen_context, core_type, initialized_value)?;
    env.exit_scope_cleanup(codegen_context, &[])?;
    super::binding_store::register_module_root(codegen_context, core_type, initialized_value)?;
    codegen_context
        .builder
        .build_store(cache_global.as_pointer_value(), initialized_value)?;
    codegen_context
        .builder
        .build_store(init_global.as_pointer_value(), current)?;
    codegen_context
        .builder
        .build_return(Some(&initialized_value))?;

    env.value_accessors.insert(
        binding_name.to_owned(),
        ValueAccessorBinding {
            accessor_name,
            core_type: core_type.clone(),
        },
    );
    Ok(())
}

#[doc = "Lower import declarations by declaring known stdlib externs and alias mappings."]
#[expect(
    clippy::too_many_lines,
    reason = "import declaration lowering handles local, standard, and terminal proposal imports"
)]
pub fn codegen_import_declaration<'context>(
    codegen_context: &CodegenContext<'context>,
    env: &mut CodegenEnv<'context>,
    declaration: &Decl,
) -> Result<(), CodegenError> {
    let Decl::Import {
        ref items,
        ref source,
        ..
    } = *declaration
    else {
        return Err(CodegenError::new(String::from(
            "expected import declaration",
        )));
    };

    // Local imports (./path or ../path): generate extern declarations from imported_signatures.
    if source.starts_with("./") || source.starts_with("../") {
        return codegen_local_import_declaration(codegen_context, env, items, source);
    }

    for item in items {
        match *item {
            ImportItem::Named {
                ref name,
                ref alias,
                ..
            } => {
                let local_name = alias.as_ref().unwrap_or(name).clone();
                if (source == "standard.async.http"
                    && (name == "listen_http"
                        || crate::type_system::async_types::HTTP_CONSTRUCTORS
                            .contains(&name.as_str())))
                    || (source == "standard.async.debug"
                        && crate::type_system::async_types::DEBUG_FUNCTIONS
                            .contains(&name.as_str()))
                    || (source == "standard.async.tcp"
                        && matches!(name.as_str(), "listen_tcp" | "connect_tcp"))
                    || source == "standard.async"
                        && (crate::type_system::async_types::SCHEDULER_FUNCTIONS
                            .contains(&name.as_str())
                            || crate::type_system::async_types::MANUAL_CLOSES
                                .contains(&name.as_str()))
                {
                    super::suspension::import_scheduler(codegen_context, env, name, local_name);
                    continue;
                }
                if source == "standard"
                    && matches!(
                        name.as_str(),
                        "append" | "array_filled" | "reserve" | "clear" | "weak_ref"
                    )
                {
                    env.imported_functions.insert(local_name, name.clone());
                    continue;
                }
                if matches!(
                    source.as_str(),
                    "standard" | "standard.terminal" | "standard.system"
                ) {
                    // Project signatures are keyed by the binding, not its original export.
                    let terminal_signature = env
                        .imported_signatures
                        .get(local_name.as_str())
                        .cloned()
                        .or_else(|| {
                            crate::type_system::terminal_proposal_function_signature(
                                source.as_str(),
                                name.as_str(),
                            )
                        });
                    if let Some(signature) = terminal_signature {
                        let gate_error = if source == "standard" {
                            crate::codegen::functions_stdlib::terminal_proposal_runtime_gate_error(
                                name.as_str(),
                            )
                        } else {
                            crate::codegen::functions_stdlib::terminal_proposal_import_gate_error(
                                source.as_str(),
                                name.as_str(),
                            )
                            .or_else(|| {
                                crate::codegen::functions_stdlib::terminal_proposal_runtime_gate_error(
                                    name.as_str(),
                                )
                            })
                        };
                        if let Some(error) = gate_error {
                            return Err(error);
                        }
                        let runtime_fn = crate::codegen::functions_stdlib::declare_stdlib_function(
                            codegen_context,
                            name.as_str(),
                        )
                        .map_or_else(
                            || {
                                declare_external_imported_function(
                                    codegen_context,
                                    name.as_str(),
                                    &signature,
                                )
                            },
                            Ok,
                        )?;
                        env.imported_signatures
                            .insert(local_name.clone(), signature.clone());
                        env.imported_functions.insert(
                            local_name,
                            runtime_fn
                                .get_name()
                                .to_str()
                                .map_or_else(|_| name.clone(), alloc::borrow::ToOwned::to_owned),
                        );
                        continue;
                    }
                }
                let runtime_name = crate::codegen::functions_stdlib::resolve_imported_runtime_name(
                    source.as_str(),
                    name.as_str(),
                )?;
                let stdlib_function = crate::codegen::functions_stdlib::declare_stdlib_function(
                    codegen_context,
                    runtime_name.as_str(),
                )
                .ok_or_else(|| {
                    CodegenError::new(format!(
                        "unsupported stdlib import '{name}' from module '{source}'"
                    ))
                })?;
                env.imported_functions.insert(
                    local_name,
                    stdlib_function
                        .get_name()
                        .to_str()
                        .map_or_else(|_| runtime_name.clone(), alloc::borrow::ToOwned::to_owned),
                );
            }
            ImportItem::Type { .. } => {}
            ImportItem::Glob { .. } => {
                return Err(CodegenError::new(format!(
                    "glob imports are not supported in codegen for module '{source}'"
                )));
            }
        }
    }

    Ok(())
}

/// Compute identical source parameter layouts for definitions and import declarations.
pub(super) fn source_parameter_types<'context>(
    codegen: &CodegenContext<'context>,
    parameters: &[CoreType],
    modes: &[BorrowKind],
) -> Vec<BasicMetadataTypeEnum<'context>> {
    parameters
        .iter()
        .enumerate()
        .map(|(index, parameter)| {
            let llvm_type = core_type_to_llvm(codegen.context, parameter);
            if modes
                .get(index)
                .is_some_and(|mode| *mode != BorrowKind::Owned)
            {
                llvm_type.ptr_type(AddressSpace::default()).into()
            } else {
                llvm_type.into()
            }
        })
        .collect()
}

/// Declare extern functions for local (file-based) imports using resolved type signatures.
fn codegen_local_import_declaration<'context>(
    codegen_context: &CodegenContext<'context>,
    env: &mut CodegenEnv<'context>,
    items: &[ImportItem],
    source: &str,
) -> Result<(), CodegenError> {
    for item in items {
        match *item {
            ImportItem::Named {
                ref name,
                ref alias,
                ..
            } => {
                let local_name = alias.as_ref().unwrap_or(name).clone();
                // Look up the resolved type signature from the imported_signatures map.
                let Some(core_type) = env
                    .imported_signatures
                    .get(&local_name)
                    .or_else(|| env.imported_signatures.get(name))
                    .cloned()
                else {
                    // Symbol not found in signatures — may be a type-only import; skip.
                    continue;
                };
                let (parameters, return_types, error_types) = match core_type {
                    CoreType::Function {
                        ref parameters,
                        ref return_types,
                        ref error_types,
                        ..
                    } if !env.value_accessors.contains_key(&local_name) => {
                        (parameters, return_types, error_types)
                    }
                    _ => {
                        let binding = env.value_accessors.entry(local_name).or_insert_with(|| {
                            ValueAccessorBinding {
                                accessor_name: top_level_value_accessor_name(name),
                                core_type,
                            }
                        });
                        let accessor_name = &binding.accessor_name;
                        let accessor_type =
                            core_type_to_llvm(codegen_context.context, &binding.core_type)
                                .fn_type(&[], false);
                        let _extern_accessor = codegen_context
                            .module
                            .get_function(accessor_name.as_str())
                            .unwrap_or_else(|| {
                                codegen_context.module.add_function(
                                    accessor_name.as_str(),
                                    accessor_type,
                                    Some(Linkage::External),
                                )
                            });
                        continue;
                    }
                };
                let modes = env
                    .source_borrow_modes
                    .entry(local_name.clone())
                    .or_insert_with(|| vec![BorrowKind::Owned; parameters.len()]);
                let lowered_params = source_parameter_types(codegen_context, parameters, modes);
                let fn_type = build_function_type(
                    codegen_context,
                    &lowered_params,
                    return_types,
                    error_types,
                )?;
                // Declare the function as external (defined in another object file).
                let extern_fn = codegen_context.module.add_function(
                    name.as_str(),
                    fn_type,
                    Some(Linkage::External),
                );
                let symbol = extern_fn
                    .get_name()
                    .to_str()
                    .map_or_else(|_| name.clone(), alloc::borrow::ToOwned::to_owned);
                env.imported_functions.insert(local_name, symbol);
            }
            ImportItem::Type { .. } => {
                // Type imports have no runtime representation — skip.
            }
            ImportItem::Glob { .. } => {
                return Err(CodegenError::new(format!(
                    "glob imports are not supported in codegen for local module '{source}'"
                )));
            }
        }
    }
    Ok(())
}
