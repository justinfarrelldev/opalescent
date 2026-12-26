#![allow(
    clippy::all,
    clippy::similar_names,
    clippy::missing_docs_in_private_items,
    clippy::unnecessary_wraps,
    reason = "internal codegen implementation module"
)]
extern crate alloc;

use crate::ast::Type;
use crate::codegen::context::CodegenContext;
use crate::codegen::error::CodegenError;
use crate::codegen::expressions::CodegenEnv;
use crate::codegen::types::core_type_to_llvm;
use crate::type_system::type_mapping::{AstTypeMappingError, ast_type_to_core_type};
use crate::type_system::types::CoreType;
use alloc::boxed::Box;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use inkwell::AddressSpace;
use inkwell::IntPredicate;
use inkwell::types::{BasicMetadataTypeEnum, BasicType};
use inkwell::values::{BasicMetadataValueEnum, BasicValue, FunctionValue, IntValue, PointerValue};

pub fn declare_external_imported_function<'context>(
    codegen_context: &CodegenContext<'context>,
    function_name: &str,
    signature: &CoreType,
) -> Result<FunctionValue<'context>, CodegenError> {
    if let Some(existing) = codegen_context.module.get_function(function_name) {
        return Ok(existing);
    }

    let CoreType::Function {
        ref parameters,
        ref return_types,
        ref error_types,
        ..
    } = *signature
    else {
        return Err(CodegenError::new(format!(
            "imported symbol '{function_name}' is not callable"
        )));
    };

    let mut lowered_parameter_core_types = Vec::new();
    for core_type in parameters {
        lowered_parameter_core_types.push(core_type.clone());
        if matches!(*core_type, CoreType::Array(_)) {
            lowered_parameter_core_types.push(CoreType::Int64);
        }
    }

    let parameter_types = lowered_parameter_core_types
        .iter()
        .map(|core_type| core_type_to_llvm(codegen_context.context, core_type).into())
        .collect::<Vec<BasicMetadataTypeEnum<'context>>>();
    let function_type =
        build_function_type(codegen_context, &parameter_types, return_types, error_types)?;

    Ok(codegen_context.module.add_function(
        function_name,
        function_type,
        Some(inkwell::module::Linkage::External),
    ))
}

pub fn build_function_type<'context>(
    codegen_context: &CodegenContext<'context>,
    parameters: &[BasicMetadataTypeEnum<'context>],
    returns: &[CoreType],
    error_types: &[CoreType],
) -> Result<inkwell::types::FunctionType<'context>, CodegenError> {
    if error_types.is_empty() {
        if returns.is_empty() || (returns.len() == 1 && matches!(returns[0], CoreType::Unit)) {
            return Ok(codegen_context
                .context
                .void_type()
                .fn_type(parameters, false));
        }
        if returns.len() == 1 {
            let return_type = core_type_to_llvm(codegen_context.context, &returns[0]);
            return Ok(return_type.fn_type(parameters, false));
        }
        let aggregate_fields = returns
            .iter()
            .map(|core_type| core_type_to_llvm(codegen_context.context, core_type))
            .collect::<Vec<_>>();
        let aggregate = codegen_context
            .context
            .struct_type(aggregate_fields.as_slice(), false);
        return Ok(aggregate.fn_type(parameters, false));
    }

    if returns.is_empty() || (returns.len() == 1 && matches!(returns[0], CoreType::Unit)) {
        return Ok(crate::codegen::error_abi::build_error_return_type(
            codegen_context.context,
            None,
        )
        .fn_type(parameters, false));
    }

    let success_type = if returns.len() == 1 {
        core_type_to_llvm(codegen_context.context, &returns[0])
    } else {
        let aggregate_fields = returns
            .iter()
            .map(|core_type| core_type_to_llvm(codegen_context.context, core_type))
            .collect::<Vec<_>>();
        codegen_context
            .context
            .struct_type(aggregate_fields.as_slice(), false)
            .into()
    };
    return Ok(crate::codegen::error_abi::build_error_return_type(
        codegen_context.context,
        Some(success_type),
    )
    .fn_type(parameters, false));
}

pub fn emit_default_return<'context>(
    codegen_context: &CodegenContext<'context>,
    env: &mut CodegenEnv<'context>,
    returns: &[CoreType],
) -> Result<(), CodegenError> {
    if returns.is_empty() || (returns.len() == 1 && matches!(returns[0], CoreType::Unit)) {
        crate::codegen::scope_tracker::cleanup_return_scopes_preserving_codegen_env(
            codegen_context,
            env,
            &[],
        )?;
        let function_return_type = codegen_context
            .builder
            .get_insert_block()
            .and_then(inkwell::basic_block::BasicBlock::get_parent)
            .and_then(|function| codegen_context.application_return_type(function));
        if let Some(return_type) = function_return_type {
            if return_type.is_struct_type()
                && crate::codegen::error_abi::is_error_abi_struct_type(
                    return_type.into_struct_type(),
                )
            {
                let success_aggregate =
                    crate::codegen::error_abi::build_void_success_aggregate(codegen_context)?;
                let _ret = codegen_context
                    .emit_application_return(Some(success_aggregate.as_basic_value_enum()))?;
                return Ok(());
            }
        }
        let _ret = codegen_context.emit_application_return(None)?;
        return Ok(());
    }

    let runtime_fn = crate::codegen::functions_stdlib::declare_stdlib_function(
        codegen_context,
        "opal_runtime_error",
    )
    .ok_or_else(|| CodegenError::new(String::from("opal_runtime_error declaration missing")))?;
    let msg = codegen_context
        .builder
        .build_global_string_ptr("missing return statement", &env.next_name("ret.msg"))?
        .as_pointer_value();
    let _: inkwell::values::CallSiteValue = codegen_context.builder.build_call(
        runtime_fn,
        &[msg.into()],
        &env.next_name("ret.call"),
    )?;
    let _: inkwell::values::InstructionValue = codegen_context.builder.build_unreachable()?;
    Ok(())
}

pub fn ast_type_to_core_type_for_signature(ast_type: &Type) -> Result<CoreType, CodegenError> {
    ast_type_to_core_type(ast_type).map_err(|error| match error {
        AstTypeMappingError::TypeNotFound { type_name, .. } => {
            CodegenError::new(format!("unsupported type '{type_name}'"))
        }
    })
}

fn declare_or_get_opal_array_alloc<'context>(
    codegen_context: &CodegenContext<'context>,
) -> FunctionValue<'context> {
    let i64_type = codegen_context.context.i64_type();
    let i8_ptr_type = codegen_context
        .context
        .i8_type()
        .ptr_type(AddressSpace::default());
    if let Some(function) = codegen_context.module.get_function("opal_array_alloc") {
        return function;
    }
    let function_type = i8_ptr_type.fn_type(
        &[
            i64_type.into(),
            i64_type.into(),
            i64_type.into(),
            i64_type.into(),
            i8_ptr_type.into(),
        ],
        false,
    );
    codegen_context
        .module
        .add_function("opal_array_alloc", function_type, None)
}

fn declare_or_get_opal_array_data<'context>(
    codegen_context: &CodegenContext<'context>,
) -> FunctionValue<'context> {
    let i64_type = codegen_context.context.i64_type();
    let i8_ptr_type = codegen_context
        .context
        .i8_type()
        .ptr_type(AddressSpace::default());
    if let Some(function) = codegen_context.module.get_function("opal_array_data") {
        return function;
    }
    let function_type = i8_ptr_type.fn_type(&[i8_ptr_type.into(), i64_type.into()], false);
    codegen_context
        .module
        .add_function("opal_array_data", function_type, None)
}

#[expect(
    clippy::too_many_lines,
    reason = "entry argv materialization requires explicit loop/lifetime control"
)]
fn build_entry_string_array_arg<'context>(
    codegen_context: &CodegenContext<'context>,
    c_main: FunctionValue<'context>,
    argc_param: IntValue<'context>,
    argv_param: PointerValue<'context>,
) -> Result<PointerValue<'context>, CodegenError> {
    let i64_type = codegen_context.context.i64_type();
    let i8_ptr_type = codegen_context
        .context
        .i8_type()
        .ptr_type(AddressSpace::default());
    let i8_ptr_ptr_type = i8_ptr_type.ptr_type(AddressSpace::default());

    let argc_i64 =
        codegen_context
            .builder
            .build_int_z_extend(argc_param, i64_type, "entry.args.argc.i64")?;

    let alloc_fn = declare_or_get_opal_array_alloc(codegen_context);
    let alloc_call = codegen_context.builder.build_call(
        alloc_fn,
        &[
            i64_type.const_int(8, false).into(),
            i64_type.const_int(8, false).into(),
            argc_i64.into(),
            argc_i64.into(),
            i8_ptr_type.const_null().into(),
        ],
        "entry.args.alloc",
    )?;
    let array_payload = alloc_call
        .try_as_basic_value()
        .basic()
        .ok_or_else(|| CodegenError::new(String::from("opal_array_alloc returned no value")))?
        .into_pointer_value();

    let data_fn = declare_or_get_opal_array_data(codegen_context);
    let data_call = codegen_context.builder.build_call(
        data_fn,
        &[array_payload.into(), i64_type.const_int(8, false).into()],
        "entry.args.data.raw",
    )?;
    let data_raw = data_call
        .try_as_basic_value()
        .basic()
        .ok_or_else(|| CodegenError::new(String::from("opal_array_data returned no value")))?
        .into_pointer_value();
    let data_ptr =
        codegen_context
            .builder
            .build_pointer_cast(data_raw, i8_ptr_ptr_type, "entry.args.data")?;

    let index_alloca = codegen_context
        .builder
        .build_alloca(i64_type, "entry.args.i")?;
    codegen_context
        .builder
        .build_store(index_alloca, i64_type.const_zero())?;

    let loop_block = codegen_context
        .context
        .append_basic_block(c_main, "entry.args.loop");
    let body_block = codegen_context
        .context
        .append_basic_block(c_main, "entry.args.body");
    let done_block = codegen_context
        .context
        .append_basic_block(c_main, "entry.args.done");
    codegen_context
        .builder
        .build_unconditional_branch(loop_block)?;

    codegen_context.builder.position_at_end(loop_block);
    let index_value = codegen_context
        .builder
        .build_load(index_alloca, "entry.args.i.load")?
        .into_int_value();
    let has_next = codegen_context.builder.build_int_compare(
        IntPredicate::ULT,
        index_value,
        argc_i64,
        "entry.args.has_next",
    )?;
    codegen_context
        .builder
        .build_conditional_branch(has_next, body_block, done_block)?;

    codegen_context.builder.position_at_end(body_block);
    // SAFETY: `index_value < argc_i64` from loop guard, so argv index is in bounds.
    let argv_slot = unsafe {
        codegen_context.builder.build_in_bounds_gep(
            argv_param,
            &[index_value],
            "entry.args.argv.slot",
        )?
    };
    let argv_value = codegen_context
        .builder
        .build_load(argv_slot, "entry.args.argv.value")?
        .into_pointer_value();
    // SAFETY: destination array is allocated with `argc_i64` length/capacity; index stays in bounds.
    let data_slot = unsafe {
        codegen_context.builder.build_in_bounds_gep(
            data_ptr,
            &[index_value],
            "entry.args.data.slot",
        )?
    };
    codegen_context.builder.build_store(data_slot, argv_value)?;

    let next_index = codegen_context.builder.build_int_add(
        index_value,
        i64_type.const_int(1, false),
        "entry.args.next",
    )?;
    codegen_context
        .builder
        .build_store(index_alloca, next_index)?;
    codegen_context
        .builder
        .build_unconditional_branch(loop_block)?;

    codegen_context.builder.position_at_end(done_block);
    Ok(array_payload)
}

fn build_entry_call_args<'context>(
    codegen_context: &CodegenContext<'context>,
    c_main: FunctionValue<'context>,
    entry_function: FunctionValue<'context>,
    entry_param_core_types: &[CoreType],
    argc_param: IntValue<'context>,
    argv_param: PointerValue<'context>,
) -> Result<
    (
        Vec<BasicMetadataValueEnum<'context>>,
        Option<PointerValue<'context>>,
    ),
    CodegenError,
> {
    let parameter_types = entry_function.get_type().get_param_types();
    let mut call_args: Vec<BasicMetadataValueEnum<'context>> =
        Vec::with_capacity(parameter_types.len());

    let entry_args_array = (parameter_types.len() == 1
        && entry_param_core_types.len() == 1
        && matches!(entry_param_core_types[0], CoreType::Array(_))
        && matches!(parameter_types[0], BasicMetadataTypeEnum::PointerType(_)))
    .then(|| build_entry_string_array_arg(codegen_context, c_main, argc_param, argv_param))
    .transpose()?;
    let lowered_entry_args = parameter_types.len() == 2
        && entry_param_core_types.len() == 2
        && matches!(entry_param_core_types[0], CoreType::Array(_))
        && matches!(entry_param_core_types[1], CoreType::Int64)
        && matches!(parameter_types[0], BasicMetadataTypeEnum::PointerType(_))
        && matches!(parameter_types[1], BasicMetadataTypeEnum::IntType(_));

    for (index, parameter_type) in parameter_types.iter().enumerate() {
        let argument = match *parameter_type {
            BasicMetadataTypeEnum::PointerType(pointer_type)
                if index == 0 && entry_args_array.is_some() =>
            {
                entry_args_array
                    .expect("entry args array should exist")
                    .const_cast(pointer_type)
                    .into()
            }
            BasicMetadataTypeEnum::PointerType(pointer_type)
                if index == 0 && lowered_entry_args =>
            {
                argv_param.const_cast(pointer_type).into()
            }
            BasicMetadataTypeEnum::IntType(int_type) if index == 1 && lowered_entry_args => {
                codegen_context
                    .builder
                    .build_int_z_extend(argc_param, int_type, "entry.args.len")?
                    .into()
            }
            BasicMetadataTypeEnum::FloatType(float_type) => float_type.const_zero().into(),
            BasicMetadataTypeEnum::IntType(int_type) => int_type.const_zero().into(),
            BasicMetadataTypeEnum::PointerType(pointer_type) => pointer_type.const_null().into(),
            BasicMetadataTypeEnum::ArrayType(array_type) => array_type.const_zero().into(),
            BasicMetadataTypeEnum::StructType(struct_type) => struct_type.const_zero().into(),
            BasicMetadataTypeEnum::VectorType(vector_type) => vector_type.const_zero().into(),
            BasicMetadataTypeEnum::ScalableVectorType(vector_type) => {
                vector_type.get_undef().into()
            }
            BasicMetadataTypeEnum::MetadataType(_) => {
                return Err(CodegenError::new(String::from(
                    "entry function cannot use metadata parameters",
                )));
            }
        };
        call_args.push(argument);
    }

    Ok((call_args, entry_args_array))
}

fn declare_runtime_init_function<'context>(
    codegen_context: &CodegenContext<'context>,
) -> FunctionValue<'context> {
    codegen_context
        .module
        .get_function("opal_runtime_init")
        .unwrap_or_else(|| {
            let runtime_init_type = codegen_context.context.void_type().fn_type(&[], false);
            codegen_context
                .module
                .add_function("opal_runtime_init", runtime_init_type, None)
        })
}

/// Observe the entry packet once, returning a status for the common epilogue.
fn entry_status<'context>(
    codegen_context: &CodegenContext<'context>,
    entry_call: inkwell::values::CallSiteValue<'context>,
    returns: &[CoreType],
    fallible: bool,
) -> Result<inkwell::values::IntValue<'context>, CodegenError> {
    use crate::codegen::suspension::completed::drop_success;
    let status = codegen_context.context.i32_type();
    let Some(packet) = entry_call.try_as_basic_value().basic() else {
        return Ok(status.const_zero());
    };
    // A labeled product can be physically identical to a checked outcome.
    // Only the declared error clause authorizes reading an error sentinel.
    if !fallible {
        drop_success(codegen_context, packet, returns, false)?;
        return Ok(status.const_zero());
    }
    let result_struct = packet.into_struct_value();
    let field_count = result_struct.get_type().count_fields();

    let error_field = codegen_context.builder.build_extract_value(
        result_struct,
        crate::codegen::error_abi::error_field_index(field_count),
        "entry.error",
    )?;
    if !error_field.is_pointer_value() {
        return Err(CodegenError::new("invalid entry error sentinel"));
    }
    let report = codegen_context.module.add_function(
        "opal_std_entry_status",
        status.fn_type(&[error_field.get_type().into()], false),
        None,
    );
    let b = &codegen_context.builder;
    let result = b
        .build_call(report, &[error_field.into()], "entry.status")?
        .try_as_basic_value()
        .basic()
        .ok_or_else(|| CodegenError::new("missing entry status"))?
        .into_int_value();
    if !matches!(*returns, [] | [CoreType::Unit]) {
        let function = crate::codegen::expressions::current_function(codegen_context)?;
        let success = codegen_context
            .context
            .append_basic_block(function, "entry.success");
        let join = codegen_context
            .context
            .append_basic_block(function, "entry.retired");
        let ok = b.build_int_compare(
            inkwell::IntPredicate::EQ,
            result,
            status.const_zero(),
            "entry.ok",
        )?;
        b.build_conditional_branch(ok, success, join)?;
        b.position_at_end(success);
        drop_success(codegen_context, packet, returns, true)?;
        b.build_unconditional_branch(join)?;
        b.position_at_end(join);
    }
    Ok(result)
}

/// Emit C ABI main wrapper that dispatches to the compiled Opalescent entry.
///
/// # Panics
/// Panics if the synthesized C `main` function is missing its expected argc/argv parameters.
pub fn emit_c_main_wrapper<'context>(
    codegen_context: &CodegenContext<'context>,
    entry_function: FunctionValue<'context>,
    returns: &[CoreType],
    fallible: bool,
) -> Result<(), CodegenError> {
    if codegen_context.module.get_function("main").is_some() {
        return Ok(());
    }
    let i32_type = codegen_context.context.i32_type();
    let i8_ptr_type = codegen_context
        .context
        .i8_type()
        .ptr_type(AddressSpace::default());
    let argv_type = i8_ptr_type.ptr_type(AddressSpace::default());
    let c_main_type = i32_type.fn_type(&[i32_type.into(), argv_type.into()], false);
    let c_main = codegen_context
        .module
        .add_function("main", c_main_type, None);
    let block = codegen_context.context.append_basic_block(c_main, "entry");
    codegen_context.builder.position_at_end(block);

    let argc_param = c_main
        .get_nth_param(0)
        .expect("main must have argc param")
        .into_int_value();
    let argv_param = c_main
        .get_nth_param(1)
        .expect("main must have argv param")
        .into_pointer_value();

    let mut entry_param_core_types = Vec::new();
    for parameter in entry_function.get_params() {
        let parameter_type = parameter.get_type();
        let core_type = if parameter_type.is_pointer_type() {
            CoreType::Array(Box::new(CoreType::String))
        } else if parameter_type.is_int_type()
            && parameter_type.into_int_type().get_bit_width() == 64
        {
            CoreType::Int64
        } else {
            CoreType::Unit
        };
        entry_param_core_types.push(core_type);
    }

    let (call_args, owned_args_array) = build_entry_call_args(
        codegen_context,
        c_main,
        entry_function,
        &entry_param_core_types,
        argc_param,
        argv_param,
    )?;
    let runtime_init_function = declare_runtime_init_function(codegen_context);
    let _runtime_init_call =
        codegen_context
            .builder
            .build_call(runtime_init_function, &[], "runtime.init")?;

    let entry_call =
        codegen_context
            .builder
            .build_call(entry_function, call_args.as_slice(), "entry.call")?;
    if let Some(args) = owned_args_array {
        crate::codegen::suspension::mark_owned_argv(codegen_context, entry_function);
        crate::codegen::rc_emitter::RcEmitter::new(
            &codegen_context.builder,
            &codegen_context.module,
        )
        .emit_dec(args)?;
    }
    let status = entry_status(codegen_context, entry_call, returns, fallible)?;
    let teardown = codegen_context.module.add_function(
        "opal_rc_release_module_roots",
        codegen_context.context.void_type().fn_type(&[], false),
        None,
    );
    let _teardown = codegen_context
        .builder
        .build_call(teardown, &[], "module.teardown")?;

    let _ret = codegen_context.builder.build_return(Some(&status))?;
    Ok(())
}
