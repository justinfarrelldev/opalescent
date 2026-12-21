#![allow(
    clippy::all,
    clippy::missing_docs_in_private_items,
    reason = "internal codegen implementation module"
)]
extern crate alloc;

use super::string_array_calls::extract_error_abi_success_value;
use crate::ast::Expr;
use crate::codegen::context::CodegenContext;
use crate::codegen::error::CodegenError;
use crate::codegen::expressions::{CodegenEnv, codegen_expression};
use crate::codegen::expressions_array::{
    load_array_data_ptr_for_element_type, load_array_length_from_value,
};
use crate::type_system::types::CoreType;
use alloc::boxed::Box;
use alloc::format;
use alloc::string::String;
use inkwell::IntPredicate;
use inkwell::types::{BasicMetadataTypeEnum, BasicType};
use inkwell::values::{BasicValue, BasicValueEnum, FunctionValue, PointerValue};

/// Emit one application packet using the declaration's ABI. In particular,
/// specialized expression lowerings must not assume two-word C returns are
/// direct on Win64. Argument expressions have already been evaluated once.
pub(in crate::codegen) fn aggregate_call<'ctx>(
    cg: &CodegenContext<'ctx>,
    env: &mut CodegenEnv<'ctx>,
    function: FunctionValue<'ctx>,
    args: &[inkwell::values::BasicMetadataValueEnum<'ctx>],
    name: &str,
) -> Result<BasicValueEnum<'ctx>, CodegenError> {
    let signature = function.get_type();
    if let Some(inkwell::types::BasicTypeEnum::StructType(_)) = signature.get_return_type() {
        return cg
            .builder
            .build_call(function, args, &env.next_name(name))?
            .try_as_basic_value()
            .basic()
            .ok_or_else(|| CodegenError::new("missing direct aggregate result"));
    }
    if !uses_aggregate_result_dispatch(function) {
        return Err(CodegenError::new(
            "missing runtime aggregate result parameter",
        ));
    }
    let result_type = signature.get_param_types()[0]
        .into_pointer_type()
        .get_element_type()
        .into_struct_type();
    let storage = cg
        .builder
        .build_alloca(result_type, &env.next_name("call.result"))?;
    let mut actuals = Vec::with_capacity(args.len().saturating_add(1));
    actuals.push(storage.into());
    actuals.extend_from_slice(args);
    let _call = cg
        .builder
        .build_call(function, &actuals, &env.next_name(name))?;
    Ok(cg
        .builder
        .build_load(storage, &env.next_name("call.result.load"))?)
}

/// Lower the unchanged legacy data/length array-argument ABI in one helper.
pub(super) fn lower_array_argument<'context>(
    codegen_context: &CodegenContext<'context>,
    env: &mut CodegenEnv<'context>,
    argument: &Expr,
    element_core_type: &CoreType,
) -> Result<(PointerValue<'context>, inkwell::values::IntValue<'context>), CodegenError> {
    let argument_value = codegen_expression(
        codegen_context,
        env,
        argument,
        Some(&CoreType::Array(Box::new(element_core_type.clone()))),
    )?;
    let argument_value = extract_error_abi_success_value(codegen_context, env, argument_value)?;
    if !argument_value.is_pointer_value() {
        return Err(CodegenError::new(String::from(
            "array argument should lower to pointer value",
        )));
    }
    let array_type = CoreType::Array(Box::new(element_core_type.clone()));
    let retain = crate::codegen::binding_store::value_expr_is_borrowed(env, argument);
    crate::codegen::binding_store::hold_managed_initializer(
        codegen_context,
        env,
        &array_type,
        argument_value,
        retain,
    )?;
    let array_payload = argument_value.into_pointer_value();
    let length_value =
        load_array_length_from_value(codegen_context, env, array_payload, "call.arg")?;
    let data_ptr = load_array_data_ptr_for_element_type(
        codegen_context,
        env,
        array_payload,
        element_core_type,
        "call.arg",
    )?;
    Ok((data_ptr, length_value))
}

#[doc = "Emit early-return default for propagate error path."]
pub(in crate::codegen) fn emit_function_default_return<'context>(
    codegen_context: &CodegenContext<'context>,
    function: FunctionValue<'context>,
    forwarded_error: Option<PointerValue<'context>>,
) -> Result<(), CodegenError> {
    let return_type = codegen_context.application_return_type(function);
    if return_type.is_none() {
        let _ret = codegen_context.emit_application_return(None)?;
        return Ok(());
    }
    let Some(return_basic_type) = return_type else {
        return Err(CodegenError::new(String::from(
            "invalid function return type",
        )));
    };
    if let Some(error_ptr) = forwarded_error {
        if return_basic_type.is_struct_type() {
            let return_struct_type = return_basic_type.into_struct_type();
            if crate::codegen::error_abi::is_error_abi_struct_type(return_struct_type) {
                let aggregate = crate::codegen::error_abi::build_error_aggregate_for_return_type(
                    codegen_context,
                    return_struct_type,
                    error_ptr,
                )?;
                let _ret = codegen_context
                    .emit_application_return(Some(aggregate.as_basic_value_enum()))?;
                return Ok(());
            }
        }
    }
    let block_name = codegen_context
        .builder
        .get_insert_block()
        .and_then(|block| {
            block
                .get_name()
                .to_str()
                .ok()
                .map(alloc::borrow::ToOwned::to_owned)
        })
        .unwrap_or_else(|| String::from("ret"));
    let msg_name = format!("ret.msg.{block_name}");
    let call_name = format!("ret.call.{block_name}");
    let runtime_fn = crate::codegen::functions_stdlib::declare_stdlib_function(
        codegen_context,
        "opal_runtime_error",
    )
    .ok_or_else(|| CodegenError::new(String::from("opal_runtime_error declaration missing")))?;
    let msg = codegen_context
        .builder
        .build_global_string_ptr("missing return statement", msg_name.as_str())?
        .as_pointer_value();
    let _: inkwell::values::CallSiteValue =
        codegen_context
            .builder
            .build_call(runtime_fn, &[msg.into()], call_name.as_str())?;
    let _: inkwell::values::InstructionValue = codegen_context.builder.build_unreachable()?;
    Ok(())
}

#[doc = "Fetch current LLVM function from builder insertion block."]
pub(super) fn current_function<'context>(
    codegen_context: &CodegenContext<'context>,
) -> Result<FunctionValue<'context>, CodegenError> {
    let Some(block) = codegen_context.builder.get_insert_block() else {
        return Err(CodegenError::new(String::from(
            "builder is not positioned in a block",
        )));
    };
    block
        .get_parent()
        .ok_or_else(|| CodegenError::new(String::from("insert block does not have parent")))
}

pub(super) fn uses_aggregate_result_dispatch(function: FunctionValue<'_>) -> bool {
    function
        .get_type()
        .get_return_type()
        .is_some_and(|return_type| {
            return_type.is_struct_type() && return_type.into_struct_type().count_fields() >= 2
        })
        || function.get_type().get_return_type().is_none()
            && function
                .get_type()
                .get_param_types()
                .first()
                .is_some_and(|first_param| {
                    first_param.is_pointer_type()
                        && first_param
                            .into_pointer_type()
                            .get_element_type()
                            .is_struct_type()
                        && first_param
                            .into_pointer_type()
                            .get_element_type()
                            .into_struct_type()
                            .count_fields()
                            >= 2
                })
}

pub(super) fn caller_returns_error_aggregate<'context>(
    codegen_context: &CodegenContext<'context>,
    function: FunctionValue<'context>,
) -> bool {
    codegen_context
        .application_return_type(function)
        .is_some_and(|return_type| {
            return_type.is_struct_type()
                && crate::codegen::error_abi::is_error_abi_struct_type(
                    return_type.into_struct_type(),
                )
        })
}

pub(super) fn expected_argument_core_type<'context>(
    env: &CodegenEnv<'context>,
    callee: &Expr,
    function: FunctionValue<'context>,
    arg_index: usize,
) -> Option<CoreType> {
    if let Expr::Identifier { ref name, .. } = *callee {
        if matches!(
            env.imported_functions.get(name).unwrap_or(name).as_str(),
            "print" | "opal_async_print_async" | "opal_async_diagnostic"
        ) {
            return None;
        }
        if let Some(&CoreType::Function { ref parameters, .. }) = env.imported_signatures.get(name)
        {
            if let Some(parameter) = parameters.get(arg_index) {
                return Some(parameter.clone());
            }
        }
        // Standalone compilation may lack project signatures. Do not infer a
        // string from i8* when the helper owns a path, array or Bytes operand.
        if let Some(helper) = env
            .imported_functions
            .get(name)
            .and_then(|native| crate::standard_helpers::lookup_native(native))
        {
            return helper.inputs.get(arg_index).map(|kind| kind.core());
        }
        // Implicit Bytes builtins lack an import signature. An LLVM i8*
        // alone would incorrectly select string retain/release for a buffer.
        if !env.source_borrow_modes.contains_key(name) && function.count_basic_blocks() == 0 {
            match (name.as_str(), arg_index) {
                ("bytes_length" | "bytes_count" | "bytes_to_hex" | "bytes_slice", 0)
                | ("bytes_concatenate", 0 | 1) => {
                    return Some(CoreType::Generic {
                        name: String::from("Bytes"),
                        type_args: Vec::new(),
                    });
                }
                ("bytes_count", 1) => return Some(CoreType::UInt8),
                _ => {}
            }
        }
    }

    let uses_sret =
        uses_aggregate_result_dispatch(function) && function.get_type().get_return_type().is_none();
    let llvm_arg_index = if uses_sret {
        arg_index.saturating_add(1)
    } else {
        arg_index
    };
    function
        .get_type()
        .get_param_types()
        .get(llvm_arg_index)
        .copied()
        .map(llvm_metadata_type_to_core_type)
}

#[doc = "Approximate core type mapping from LLVM basic value type."]
pub(super) fn llvm_basic_type_to_core_type(
    llvm_type: inkwell::types::BasicTypeEnum<'_>,
) -> CoreType {
    if llvm_type.is_int_type() {
        let int_type = llvm_type.into_int_type();
        return match int_type.get_bit_width() {
            1 => CoreType::Boolean,
            8 => CoreType::Int8,
            16 => CoreType::Int16,
            32 => CoreType::Int32,
            _ => CoreType::Int64,
        };
    }
    if llvm_type.is_float_type() {
        return CoreType::Float64;
    }
    if llvm_type.is_pointer_type() {
        return CoreType::String;
    }
    if llvm_type.is_array_type() {
        return CoreType::Array(alloc::boxed::Box::new(CoreType::Int64));
    }
    CoreType::Unit
}

pub(super) fn llvm_metadata_type_to_core_type(
    metadata_type: BasicMetadataTypeEnum<'_>,
) -> CoreType {
    match metadata_type {
        BasicMetadataTypeEnum::ArrayType(array_type) => {
            llvm_basic_type_to_core_type(array_type.as_basic_type_enum())
        }
        BasicMetadataTypeEnum::FloatType(float_type) => {
            llvm_basic_type_to_core_type(float_type.as_basic_type_enum())
        }
        BasicMetadataTypeEnum::IntType(int_type) => {
            llvm_basic_type_to_core_type(int_type.as_basic_type_enum())
        }
        BasicMetadataTypeEnum::PointerType(pointer_type) => {
            llvm_basic_type_to_core_type(pointer_type.as_basic_type_enum())
        }
        BasicMetadataTypeEnum::StructType(struct_type) => {
            llvm_basic_type_to_core_type(struct_type.as_basic_type_enum())
        }
        BasicMetadataTypeEnum::VectorType(vector_type) => {
            llvm_basic_type_to_core_type(vector_type.as_basic_type_enum())
        }
        BasicMetadataTypeEnum::ScalableVectorType(vector_type) => {
            llvm_basic_type_to_core_type(vector_type.as_basic_type_enum())
        }
        BasicMetadataTypeEnum::MetadataType(_) => CoreType::Unit,
    }
}

/// Called only on the sentinel's success edge. The failed packet does not
/// own any of these fields, including the components of inline payloads.
pub(in crate::codegen) fn guard_payload<'ctx>(
    cg: &CodegenContext<'ctx>,
    env: &mut CodegenEnv<'ctx>,
    subject: &Expr,
    packet: inkwell::values::StructValue<'ctx>,
    expected: Option<CoreType>,
) -> Result<(BasicValueEnum<'ctx>, CoreType), CodegenError> {
    let first = cg
        .builder
        .build_extract_value(packet, 0, &env.next_name("guard.ok"))?;
    let ty = expected.unwrap_or_else(|| {
        crate::codegen::statements::infer_guard_success_core_type(
            cg,
            env,
            subject,
            first.get_type(),
        )
    });
    let value = crate::codegen::error_abi::single_success(cg, packet, first, &ty)?;
    let normalized = normalize_guard_success_value_for_core_type(cg, env, value, &ty)?;
    Ok((normalized, ty))
}

#[doc = "Normalize guard expression success values to the semantic binding type."]
pub(in crate::codegen) fn normalize_guard_success_value_for_core_type<'context>(
    codegen_context: &CodegenContext<'context>,
    env: &mut CodegenEnv<'context>,
    value: BasicValueEnum<'context>,
    core_type: &CoreType,
) -> Result<BasicValueEnum<'context>, CodegenError> {
    if matches!(core_type, CoreType::Boolean) && value.is_int_value() {
        let int_value = value.into_int_value();
        if int_value.get_type().get_bit_width() != 1_u32 {
            return Ok(codegen_context
                .builder
                .build_int_compare(
                    IntPredicate::NE,
                    int_value,
                    int_value.get_type().const_zero(),
                    env.next_name("guard.expr.bool").as_str(),
                )?
                .as_basic_value_enum());
        }
    }
    Ok(value)
}
