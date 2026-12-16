#![allow(
    clippy::all,
    clippy::missing_docs_in_private_items,
    clippy::pattern_type_mismatch,
    clippy::similar_names,
    clippy::too_many_lines,
    reason = "internal codegen implementation module"
)]
extern crate alloc;

use crate::ast::{Expr, Stmt, Type};
use crate::codegen::context::CodegenContext;
use crate::codegen::error::CodegenError;
use crate::codegen::expressions::{CodegenEnv, VariableBinding, codegen_expression};
use crate::codegen::expressions_array::{
    codegen_array_at_call, codegen_string_at_call,
    materialize_owned_runtime_array_from_raw_elements, receiver_type,
};
use crate::codegen::monomorphization::ensure_monomorphized_function_declaration;
use crate::codegen::string_ownership::adopt_runtime_result;
use crate::codegen::types::core_type_to_llvm;
use crate::type_system::types::CoreType;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use inkwell::IntPredicate;
use inkwell::types::BasicMetadataTypeEnum;
use inkwell::values::{BasicMetadataValueEnum, BasicValue, BasicValueEnum, FunctionValue};

#[path = "functions_call/array.rs"]
pub(super) mod array;
#[path = "functions_call/call_arg_cleanup.rs"]
mod call_arg_cleanup;
#[path = "functions_call/error_propagation.rs"]
#[doc = "Error propagation helpers for call lowering internals."]
mod error_propagation;
#[path = "functions_call_helpers.rs"]
#[doc = "Helper utilities for call-expression lowering internals."]
mod functions_call_helpers;
#[path = "functions_call/native.rs"]
pub(super) mod native;
#[path = "functions_call/string_array_calls.rs"]
mod string_array_calls;
#[path = "functions_call/tail.rs"]
mod tail;
#[path = "functions_call/using_cleanup.rs"]
mod using_cleanup;
use self::array::{
    codegen_array_intrinsic_call, codegen_array_member_call, is_array_intrinsic_name,
};
use self::call_arg_cleanup::{cleanup_call_argument_temporaries, lower_call_argument};
use self::error_propagation::{
    attach_requested_error_cause, is_direct_error_value_expression, lower_error_pointer_expression,
    propagate_error_value_return,
};
pub(super) use self::functions_call_helpers::normalize_guard_success_value_for_core_type;
use self::functions_call_helpers::{
    caller_returns_error_aggregate, current_function, expected_argument_core_type,
    lower_array_argument, uses_aggregate_result_dispatch,
};
use self::string_array_calls::maybe_lower_specialized_string_array_call;
pub(crate) use self::tail::declare_external_imported_function;
pub(crate) use self::using_cleanup::emit_cleanup_aware_error_return;
use self::using_cleanup::{
    build_error_variant_match, consume_using_cleanup_obligation_after_success,
    mark_using_cleanup_success, mark_using_cleanup_transfer, prepare_using_cleanup_success_flag,
    using_cleanup_close_transfer,
};

#[expect(
    clippy::pub_use,
    reason = "Preserve the public function lowering API without forwarding wrappers"
)]
pub use self::tail::{build_function_type, emit_default_return};

pub fn ast_type_to_core_type_for_signature(ast_type: &Type) -> Result<CoreType, CodegenError> {
    tail::ast_type_to_core_type_for_signature(ast_type)
}

pub fn emit_c_main_wrapper<'context>(
    codegen_context: &CodegenContext<'context>,
    entry_function: FunctionValue<'context>,
) -> Result<(), CodegenError> {
    tail::emit_c_main_wrapper(codegen_context, entry_function)
}

/// Existing `print` selects signed helpers by storage width except for
/// uint8. Preserve that observable behavior for both console paths. Explicit
/// `print_uint*` exports remain distinct and always format unsigned values.
pub(super) fn integer_print(width: u32, ty: Option<&CoreType>) -> (&'static str, &'static str) {
    match width {
        8 if ty == Some(&CoreType::UInt8) => ("print_uint8", "u8"),
        8 => ("print_int8", "i8"),
        16 => ("print_int16", "i16"),
        32 => ("print_int32", "i32"),
        _ => ("print_int64", "i64"),
    }
}

#[doc = "Lower a function call expression."]
#[expect(
    clippy::too_many_lines,
    reason = "Function call requires complex argument binding"
)]
pub fn codegen_call_expression<'context>(
    codegen_context: &CodegenContext<'context>,
    env: &mut CodegenEnv<'context>,
    callee: &Expr,
    generic_args: Option<&[Type]>,
    args: &[Expr],
    expected_type: Option<&CoreType>,
) -> Result<BasicValueEnum<'context>, CodegenError> {
    if let Some(result) = native::redirect(
        codegen_context,
        env,
        callee,
        generic_args,
        args,
        expected_type,
    )? {
        return Ok(result);
    }
    if let Expr::Identifier { ref name, .. } = *callee {
        let imported_name = env.imported_functions.get(name).cloned();
        if imported_name.as_deref() == Some("weak_ref") {
            return super::weak_references::create(codegen_context, env, args, expected_type);
        }
        if imported_name.as_deref() == Some("attach_text") && !env.variables.contains_key(name) {
            return super::native_attachments::lower(codegen_context, env, args);
        }
        let intrinsic_name = imported_name.as_deref().unwrap_or(name);
        if is_array_intrinsic_name(intrinsic_name) {
            return codegen_array_intrinsic_call(codegen_context, env, intrinsic_name, args);
        }
    }
    if let Expr::Member {
        ref object,
        ref member,
        ..
    } = *callee
    {
        if member == "at" && args.len() == 1 {
            match receiver_type(codegen_context, env, object.as_ref()) {
                Some(CoreType::String) => {
                    return codegen_string_at_call(codegen_context, env, object.as_ref(), &args[0]);
                }
                Some(CoreType::Array(_)) => {
                    return codegen_array_at_call(codegen_context, env, object.as_ref(), &args[0]);
                }
                _ => {}
            }
        }

        if matches!(member.as_str(), "insert" | "remove_at") {
            return codegen_array_member_call(
                codegen_context,
                env,
                object.as_ref(),
                member.as_str(),
                args,
            );
        }

        if let Expr::Identifier { ref name, .. } = *object.as_ref() {
            if env
                .variables
                .get(name.as_str())
                .is_some_and(|binding| matches!(binding.core_type, CoreType::Array(_)))
            {
                return codegen_array_member_call(
                    codegen_context,
                    env,
                    object.as_ref(),
                    member.as_str(),
                    args,
                );
            }
        }
    }

    let function = resolve_callee_function(codegen_context, env, callee, generic_args)?;
    let call_temp_scope_depth = env.current_scope_depth();
    env.enter_operand_scope();
    let mut cleanup_records = Vec::new();

    let call_result = (|| -> Result<BasicValueEnum<'context>, CodegenError> {
        let mut lowered_args: Vec<BasicMetadataValueEnum<'context>> = Vec::new();
        let mut first_lowered_arg: Option<BasicValueEnum<'context>> = None;
        let specialized = maybe_lower_specialized_string_array_call(
            codegen_context,
            env,
            callee,
            args,
            &mut lowered_args,
            &mut cleanup_records,
        )?;
        if !specialized {
            // New standard helpers borrow the managed array, not a raw data/length
            // pair. Keep them on the ordinary temporary-rooting path below.
            let managed_arrays = function
                .get_name()
                .to_str()
                .ok()
                .and_then(crate::standard_helpers::lookup_native)
                .is_some();
            for (index, arg) in args.iter().enumerate() {
                let expected_arg_type = expected_argument_core_type(env, callee, function, index);
                let source_mode = if let Expr::Identifier { ref name, .. } = *callee {
                    env.source_borrow_modes
                        .get(name)
                        .and_then(|modes| modes.get(index))
                        .copied()
                } else {
                    None
                };
                if source_mode.is_some()
                    || codegen_context.native_function_outcome(function).is_some()
                {
                    let lowered = native::lower_native_argument(
                        codegen_context,
                        env,
                        callee,
                        index,
                        arg,
                        expected_arg_type.as_ref(),
                        &mut cleanup_records,
                    )?;
                    if index == 0 {
                        first_lowered_arg = Some(lowered);
                    }
                    lowered_args.push(lowered.into());
                    continue;
                }
                if let Some(&CoreType::Array(ref element_core_type)) =
                    expected_arg_type.as_ref().filter(|_| !managed_arrays)
                {
                    let (array_ptr, array_length) = lower_array_argument(
                        codegen_context,
                        env,
                        arg,
                        element_core_type.as_ref(),
                    )?;
                    if index == 0 {
                        first_lowered_arg = Some(array_ptr.as_basic_value_enum());
                    }
                    lowered_args.push(array_ptr.into());
                    lowered_args.push(array_length.into());
                    continue;
                }

                let lowered = lower_call_argument(
                    codegen_context,
                    env,
                    callee,
                    index,
                    arg,
                    expected_arg_type.as_ref(),
                    &mut cleanup_records,
                )?;
                if index == 0 {
                    first_lowered_arg = Some(lowered);
                }
                lowered_args.push(lowered.into());
            }
        }

        if let Expr::Lambda {
            ref captured_variables,
            ..
        } = *callee
        {
            for capture in captured_variables {
                if let Some(binding) = env.variables.get(capture.as_str()) {
                    let loaded = codegen_context
                        .builder
                        .build_load(binding.alloca, capture.as_str())?;
                    lowered_args.push(loaded.into());
                } else {
                    let runtime_fn = crate::codegen::functions_stdlib::declare_stdlib_function(
                        codegen_context,
                        "opal_runtime_error",
                    )
                    .ok_or_else(|| {
                        CodegenError::new(String::from("opal_runtime_error declaration missing"))
                    })?;
                    let error_message = format!("captured variable '{capture}' not found in scope");
                    let msg = codegen_context
                        .builder
                        .build_global_string_ptr(error_message.as_str(), &env.next_name("cap.msg"))?
                        .as_pointer_value();
                    let _: inkwell::values::CallSiteValue = codegen_context.builder.build_call(
                        runtime_fn,
                        &[msg.into()],
                        &env.next_name("cap.call"),
                    )?;
                    let _: inkwell::values::InstructionValue =
                        codegen_context.builder.build_unreachable()?;
                    let continuation = codegen_context
                        .context
                        .append_basic_block(current_function(codegen_context)?, "capture.cont");
                    codegen_context.builder.position_at_end(continuation);
                    lowered_args.push(codegen_context.context.i64_type().get_undef().into());
                }
            }
        }

        if let Expr::Identifier { ref name, .. } = *callee {
            if env.imported_functions.get(name).unwrap_or(name) == "print" {
                if let Some(print_value) = first_lowered_arg {
                    let void_value = codegen_context
                        .context
                        .struct_type(&[], false)
                        .const_zero()
                        .as_basic_value_enum();
                    if print_value.is_int_value() {
                        let int_value = print_value.into_int_value();
                        let bit_width = int_value.get_type().get_bit_width();
                        if bit_width == 1_u32 {
                            let bool_to_string_fn =
                                crate::codegen::functions_stdlib::declare_stdlib_function(
                                    codegen_context,
                                    "bool_to_string",
                                )
                                .ok_or_else(|| {
                                    CodegenError::new(String::from(
                                        "bool_to_string declaration missing",
                                    ))
                                })?;
                            let puts_fn =
                                codegen_context.module.get_function("puts").ok_or_else(|| {
                                    CodegenError::new(String::from("puts declaration missing"))
                                })?;
                            let bool_as_i8 = codegen_context.builder.build_int_z_extend(
                                int_value,
                                codegen_context.context.i8_type(),
                                &env.next_name("print.bool.i8"),
                            )?;
                            let bool_string_ptr = codegen_context
                                .builder
                                .build_call(
                                    bool_to_string_fn,
                                    &[bool_as_i8.as_basic_value_enum().into()],
                                    &env.next_name("print.bool.str"),
                                )?
                                .try_as_basic_value()
                                .basic()
                                .ok_or_else(|| {
                                    CodegenError::new(String::from(
                                        "bool_to_string should return pointer value",
                                    ))
                                })?
                                .into_pointer_value();
                            let _: inkwell::values::CallSiteValue =
                                codegen_context.builder.build_call(
                                    puts_fn,
                                    &[bool_string_ptr.into()],
                                    &env.next_name("print.bool.puts"),
                                )?;
                            let release_fn = crate::codegen::string_ownership::declare_or_get_opal_string_release(codegen_context);
                            let _: inkwell::values::CallSiteValue =
                                codegen_context.builder.build_call(
                                    release_fn,
                                    &[bool_string_ptr.into()],
                                    &env.next_name("print.bool.release"),
                                )?;
                            return Ok(void_value);
                        }

                        let ty = args.first().map(|arg| {
                            crate::codegen::statements::inference::infer_core_type_from_expr(
                                codegen_context,
                                env,
                                arg,
                            )
                        });
                        let (print_fn_name, _) = integer_print(bit_width, ty.as_ref());
                        let print_fn = crate::codegen::functions_stdlib::declare_stdlib_function(
                            codegen_context,
                            print_fn_name,
                        )
                        .ok_or_else(|| {
                            CodegenError::new(format!("{print_fn_name} declaration missing"))
                        })?;
                        let _: inkwell::values::CallSiteValue =
                            codegen_context.builder.build_call(
                                print_fn,
                                &[int_value.into()],
                                &env.next_name("print.int"),
                            )?;
                        return Ok(void_value);
                    }

                    if print_value.is_float_value() {
                        let float_value = print_value.into_float_value();
                        let bit_width = float_value.get_type().get_bit_width();
                        let print_fn_name = match bit_width {
                            32 => "print_float32",
                            _ => "print_float64",
                        };
                        let print_fn = crate::codegen::functions_stdlib::declare_stdlib_function(
                            codegen_context,
                            print_fn_name,
                        )
                        .ok_or_else(|| {
                            CodegenError::new(format!("{print_fn_name} declaration missing"))
                        })?;
                        let _: inkwell::values::CallSiteValue =
                            codegen_context.builder.build_call(
                                print_fn,
                                &[float_value.into()],
                                &env.next_name("print.float"),
                            )?;
                        return Ok(void_value);
                    }
                }
            }
        }

        if codegen_context.native_function_outcome(function).is_none()
            && uses_aggregate_result_dispatch(function)
        {
            if let Some(return_type) = function.get_type().get_return_type() {
                if return_type.is_struct_type() {
                    let result_struct_type = return_type.into_struct_type();
                    if result_struct_type.count_fields() >= 2 {
                        let result_alloca = codegen_context.builder.build_alloca(
                            result_struct_type,
                            env.next_name("call.result").as_str(),
                        )?;
                        let call = codegen_context.builder.build_call(
                            function,
                            lowered_args.as_slice(),
                            env.next_name("call").as_str(),
                        )?;
                        if let Some(result_value) = call.try_as_basic_value().basic() {
                            codegen_context
                                .builder
                                .build_store(result_alloca, result_value)?;
                        } else {
                            return Err(CodegenError::new(String::from(
                                "aggregate error-abi call should return struct result",
                            )));
                        }
                        return codegen_context
                            .builder
                            .build_load(result_alloca, env.next_name("call.result.load").as_str())
                            .map_err(CodegenError::from);
                    }
                }
            }

            let result_param = function
                .get_type()
                .get_param_types()
                .first()
                .copied()
                .ok_or_else(|| {
                    CodegenError::new(String::from(
                        "aggregate runtime call missing result storage parameter",
                    ))
                })?;
            let result_struct_type = result_param
                .into_pointer_type()
                .get_element_type()
                .into_struct_type();
            let result_alloca = codegen_context
                .builder
                .build_alloca(result_struct_type, env.next_name("call.result").as_str())?;
            let mut call_args = Vec::with_capacity(lowered_args.len().saturating_add(1));
            call_args.push(result_alloca.into());
            call_args.extend(lowered_args);
            let _call = codegen_context.builder.build_call(
                function,
                call_args.as_slice(),
                env.next_name("call").as_str(),
            )?;
            return codegen_context
                .builder
                .build_load(result_alloca, env.next_name("call.result.load").as_str())
                .map_err(CodegenError::from);
        }

        let diagnostic = function.get_name().to_bytes() == b"opal_async_diagnostic";
        let function = if diagnostic || function.get_name().to_bytes() == b"opal_async_print_async"
        {
            let ([arg], Some(value)) = (args, first_lowered_arg) else {
                return Err(CodegenError::new("print_async requires one argument"));
            };
            super::suspension::print_factory(codegen_context, env, arg, value, diagnostic)?
        } else {
            function
        };
        let call_args = lowered_args;

        let call_result = if codegen_context.native_function_outcome(function).is_some() {
            native::lower_native_call(
                codegen_context,
                env,
                function,
                call_args.as_slice(),
                &cleanup_records,
            )?
        } else {
            let call = codegen_context.builder.build_call(
                function,
                call_args.as_slice(),
                env.next_name("call").as_str(),
            )?;
            call.try_as_basic_value().basic().unwrap_or_else(|| {
                codegen_context
                    .context
                    .struct_type(&[], false)
                    .const_zero()
                    .as_basic_value_enum()
            })
        };

        if let Expr::Identifier { ref name, .. } = *callee {
            let runtime_name = env
                .imported_functions
                .get(name.as_str())
                .cloned()
                .unwrap_or_else(|| name.clone());
            let direct_runtime_boolean = matches!(
                runtime_name.as_str(),
                "environment_variable_exists"
                    | "string_is_blank"
                    | "error_attachment_truncation_cause_depth"
                    | "error_attachment_truncation_suppressed_count"
                    | "error_attachment_truncation_bytes"
            );
            if direct_runtime_boolean && call_result.is_int_value() {
                let int_value = call_result.into_int_value();
                if int_value.get_type().get_bit_width() == 8_u32 {
                    let coerced = codegen_context.builder.build_int_compare(
                        IntPredicate::NE,
                        int_value,
                        codegen_context.context.i8_type().const_zero(),
                        env.next_name("call.bool.i1").as_str(),
                    )?;
                    return Ok(coerced.as_basic_value_enum());
                }
            }
        }

        Ok(call_result)
    })();

    // Direct, aggregate and sret dispatch all cross the same C boundary.
    let call_result =
        call_result.and_then(|value| adopt_runtime_result(codegen_context, env, value, function));
    let cleanup_result = cleanup_call_argument_temporaries(
        codegen_context,
        env,
        call_temp_scope_depth,
        cleanup_records.as_slice(),
    );
    match call_result {
        Ok(value) => {
            cleanup_result?;
            Ok(value)
        }
        Err(error) => Err(error),
    }
}

#[doc = "Lower propagate expression control flow."]
pub fn codegen_propagate_expression<'context>(
    codegen_context: &CodegenContext<'context>,
    env: &mut CodegenEnv<'context>,
    call_expr: &Expr,
    cause_expr: Option<&Expr>,
    expected_type: Option<&CoreType>,
) -> Result<BasicValueEnum<'context>, CodegenError> {
    let requested_cause = cause_expr
        .map(|cause| lower_error_pointer_expression(codegen_context, env, cause, "propagate cause"))
        .transpose()?;
    let explicit_close_transfer = if let Expr::Call { callee, args, .. } = call_expr {
        using_cleanup_close_transfer(env, callee.as_ref(), args.as_slice())
    } else {
        None
    };

    if is_direct_error_value_expression(call_expr) {
        return propagate_error_value_return(codegen_context, env, call_expr, requested_cause);
    }

    let value = if let Expr::Call {
        ref callee,
        ref args,
        ..
    } = *call_expr
    {
        codegen_call_expression(
            codegen_context,
            env,
            callee.as_ref(),
            None,
            args.as_slice(),
            expected_type,
        )?
    } else {
        codegen_expression(codegen_context, env, call_expr, expected_type)?
    };
    if value.is_struct_value() {
        let struct_value = value.into_struct_value();
        let field_count = struct_value.get_type().count_fields();
        if field_count >= 2 {
            let error_field_index = crate::codegen::error_abi::error_field_index(field_count);
            let error_field = codegen_context.builder.build_extract_value(
                struct_value,
                error_field_index,
                env.next_name("propagate.err").as_str(),
            )?;
            let current_fn = current_function(codegen_context)?;
            let forward_error = error_field
                .is_pointer_value()
                .then(|| error_field.into_pointer_value())
                .filter(|_| caller_returns_error_aggregate(codegen_context, current_fn));
            let early_return = codegen_context
                .context
                .append_basic_block(current_fn, env.next_name("propagate.ret").as_str());
            let continue_block = codegen_context
                .context
                .append_basic_block(current_fn, env.next_name("propagate.cont").as_str());
            if error_field.is_pointer_value() {
                let is_error = codegen_context.builder.build_is_not_null(
                    error_field.into_pointer_value(),
                    env.next_name("propagate.is_err").as_str(),
                )?;
                let _branch = codegen_context.builder.build_conditional_branch(
                    is_error,
                    early_return,
                    continue_block,
                )?;
            } else {
                let flag = error_field.into_int_value();
                let _branch = codegen_context.builder.build_conditional_branch(
                    flag,
                    early_return,
                    continue_block,
                )?;
            }
            codegen_context.builder.position_at_end(early_return);
            super::suspension::supervision::record(codegen_context, env, call_expr, false)?;
            let forward_error = forward_error
                .map(|primary| {
                    attach_requested_error_cause(codegen_context, env, primary, requested_cause)
                })
                .transpose()?;
            if let (Some(body_error), Some((binding_name, transfer_variant))) =
                (forward_error, explicit_close_transfer)
            {
                let transfer_cleanup = codegen_context.context.append_basic_block(
                    current_fn,
                    env.next_name("using.transfer.cleanup").as_str(),
                );
                let ordinary_cleanup = codegen_context.context.append_basic_block(
                    current_fn,
                    env.next_name("using.ordinary.cleanup").as_str(),
                );
                let is_transfer = build_error_variant_match(
                    codegen_context,
                    env,
                    body_error,
                    transfer_variant.as_str(),
                )?;
                let _branch = codegen_context.builder.build_conditional_branch(
                    is_transfer,
                    transfer_cleanup,
                    ordinary_cleanup,
                )?;
                codegen_context.builder.position_at_end(transfer_cleanup);
                emit_cleanup_aware_error_return(
                    codegen_context,
                    env,
                    current_fn,
                    Some(body_error),
                    &[binding_name],
                )?;
                codegen_context.builder.position_at_end(ordinary_cleanup);
                emit_cleanup_aware_error_return(
                    codegen_context,
                    env,
                    current_fn,
                    Some(body_error),
                    &[],
                )?;
            } else {
                emit_cleanup_aware_error_return(
                    codegen_context,
                    env,
                    current_fn,
                    forward_error,
                    &[],
                )?;
            }
            codegen_context.builder.position_at_end(continue_block);
            if let Expr::Call {
                ref callee,
                ref args,
                ..
            } = *call_expr
            {
                consume_using_cleanup_obligation_after_success(
                    env,
                    callee.as_ref(),
                    args.as_slice(),
                );
            }
            let success_field_count = crate::codegen::error_abi::error_field_index(field_count);
            if success_field_count == 0 {
                return Ok(value);
            }
            let first_success_value = codegen_context
                .builder
                .build_extract_value(struct_value, 0, env.next_name("propagate.ok").as_str())
                .map_err(CodegenError::from)?;
            if let Some(&CoreType::Array(ref element_core_type)) = expected_type {
                if success_field_count == 2 && first_success_value.is_pointer_value() {
                    let length_value = codegen_context
                        .builder
                        .build_extract_value(
                            struct_value,
                            1,
                            env.next_name("propagate.len").as_str(),
                        )
                        .map_err(CodegenError::from)?
                        .into_int_value();
                    let runtime_array = materialize_owned_runtime_array_from_raw_elements(
                        codegen_context,
                        env,
                        first_success_value.into_pointer_value(),
                        length_value,
                        element_core_type.as_ref(),
                        "propagate.array",
                    )?;
                    return Ok(runtime_array.as_basic_value_enum());
                }
            }
            if success_field_count == 1 {
                return Ok(first_success_value);
            }
            let mut success_fields = Vec::new();
            success_fields.push(first_success_value);
            for index in 1..success_field_count {
                success_fields.push(
                    codegen_context
                        .builder
                        .build_extract_value(
                            struct_value,
                            index,
                            env.next_name("propagate.ok.more").as_str(),
                        )
                        .map_err(CodegenError::from)?
                        .as_basic_value_enum(),
                );
            }
            let success_aggregate_type = codegen_context.context.struct_type(
                success_fields
                    .iter()
                    .map(BasicValueEnum::get_type)
                    .collect::<Vec<_>>()
                    .as_slice(),
                false,
            );
            let mut success_aggregate = success_aggregate_type.get_undef();
            for (index, field) in success_fields.iter().enumerate() {
                success_aggregate = codegen_context
                    .builder
                    .build_insert_value(
                        success_aggregate,
                        *field,
                        u32::try_from(index).map_err(|conversion_error| {
                            CodegenError::new(format!("{conversion_error}"))
                        })?,
                        env.next_name("propagate.ok.insert").as_str(),
                    )?
                    .into_struct_value();
            }
            return Ok(success_aggregate.as_basic_value_enum());
        }
    }
    Ok(value)
}

#[doc = "Lower guard expression binding logic."]
pub fn codegen_guard_expression<'context>(
    codegen_context: &CodegenContext<'context>,
    env: &mut CodegenEnv<'context>,
    guarded_expr: &Expr,
    binding_name: &str,
    else_branch: &Stmt,
    expected_type: Option<&CoreType>,
) -> Result<BasicValueEnum<'context>, CodegenError> {
    let (value, upgraded_type) =
        super::weak_references::guard_subject(codegen_context, env, guarded_expr, expected_type)?;
    if value.is_struct_value() {
        let struct_value = value.into_struct_value();
        let field_count = struct_value.get_type().count_fields();
        if field_count >= 2 {
            let success_value = codegen_context.builder.build_extract_value(
                struct_value,
                0,
                env.next_name("guard.ok").as_str(),
            )?;
            let error_field_index = crate::codegen::error_abi::error_field_index(field_count);
            let error_value = codegen_context.builder.build_extract_value(
                struct_value,
                error_field_index,
                env.next_name("guard.err").as_str(),
            )?;
            if error_value.is_pointer_value() {
                let Stmt::Expression { ref expr, .. } = *else_branch else {
                    return Err(CodegenError::new(String::from(
                        "guard expression else branch must yield a value",
                    )));
                };

                let binding_core_type = upgraded_type
                    .or_else(|| expected_type.cloned())
                    .unwrap_or_else(|| {
                        super::statements::infer_guard_success_core_type(
                            codegen_context,
                            env,
                            guarded_expr,
                            success_value.get_type(),
                        )
                    });
                let success_value = super::error_abi::single_success(
                    codegen_context,
                    struct_value,
                    success_value,
                    &binding_core_type,
                )?;
                let normalized_success_value = normalize_guard_success_value_for_core_type(
                    codegen_context,
                    env,
                    success_value,
                    &binding_core_type,
                )?;
                let current_fn = current_function(codegen_context)?;
                let success_block = codegen_context
                    .context
                    .append_basic_block(current_fn, env.next_name("guard.expr.success").as_str());
                let else_block = codegen_context
                    .context
                    .append_basic_block(current_fn, env.next_name("guard.expr.else").as_str());
                let merge_block = codegen_context
                    .context
                    .append_basic_block(current_fn, env.next_name("guard.expr.merge").as_str());
                let error_ptr = error_value.into_pointer_value();
                let using_cleanup_transfer = if let Expr::Call { callee, args, .. } = guarded_expr {
                    using_cleanup_close_transfer(env, callee.as_ref(), args.as_slice())
                        .map(|(_, variant)| variant)
                } else {
                    None
                };
                let using_cleanup_success_flag = if let Expr::Call {
                    ref callee,
                    ref args,
                    ..
                } = *guarded_expr
                {
                    prepare_using_cleanup_success_flag(
                        codegen_context,
                        env,
                        callee.as_ref(),
                        args.as_slice(),
                    )?
                } else {
                    None
                };
                let is_success = codegen_context
                    .builder
                    .build_is_null(error_ptr, env.next_name("guard.expr.is_success").as_str())?;
                codegen_context.builder.build_conditional_branch(
                    is_success,
                    success_block,
                    else_block,
                )?;

                codegen_context.builder.position_at_end(success_block);
                if let Some(flag) = using_cleanup_success_flag {
                    mark_using_cleanup_success(codegen_context, flag)?;
                }
                let success_end = codegen_context.builder.get_insert_block().ok_or_else(|| {
                    CodegenError::new(String::from("guard expression success block missing"))
                })?;
                codegen_context
                    .builder
                    .build_unconditional_branch(merge_block)?;

                codegen_context.builder.position_at_end(else_block);
                if let (Some(flag), Some(transfer_variant)) = (
                    using_cleanup_success_flag.as_ref().copied(),
                    using_cleanup_transfer.as_ref(),
                ) {
                    mark_using_cleanup_transfer(
                        codegen_context,
                        env,
                        error_ptr,
                        flag,
                        transfer_variant.as_str(),
                    )?;
                }
                super::string_ownership::emit_string_release_pointer(
                    codegen_context,
                    error_ptr,
                    "guard.error.drop",
                )?;
                // Nested fallback declarations exist only on this edge.
                let _fallback = env.enter_scope();
                let raw_else_value = codegen_expression(codegen_context, env, expr, expected_type)?;
                let else_value = normalize_guard_success_value_for_core_type(
                    codegen_context,
                    env,
                    raw_else_value,
                    &binding_core_type,
                )?;
                if super::binding_store::value_expr_is_borrowed(env, expr) {
                    super::binding_store::retain_new_binding_value_if_needed(
                        codegen_context,
                        &binding_core_type,
                        else_value,
                    )?;
                }
                env.exit_scope_cleanup(codegen_context, &[])?;
                let else_end = codegen_context.builder.get_insert_block().ok_or_else(|| {
                    CodegenError::new(String::from("guard expression else block missing"))
                })?;
                codegen_context
                    .builder
                    .build_unconditional_branch(merge_block)?;

                codegen_context.builder.position_at_end(merge_block);
                let phi = codegen_context.builder.build_phi(
                    normalized_success_value.get_type(),
                    env.next_name("guard.expr.phi").as_str(),
                )?;
                phi.add_incoming(&[
                    (&normalized_success_value, success_end),
                    (&else_value, else_end),
                ]);
                let result = phi.as_basic_value();
                if binding_name != "_" {
                    // The name is visible after the expression, so it owns
                    // the selected value on both the success and fallback
                    // edges. Do not hide a prior name before evaluating else.
                    env.publish_guard_binding(
                        codegen_context,
                        binding_name,
                        binding_core_type,
                        result,
                    )?;
                }
                return Ok(result);
            }
        }
    }
    Ok(value)
}

#[doc = "Resolve the called function value for identifier or lambda callees."]
#[expect(
    clippy::too_many_lines,
    clippy::pattern_type_mismatch,
    reason = "Lambda body codegen requires complex parameter/capture binding and body generation"
)]
fn resolve_callee_function<'context>(
    codegen_context: &CodegenContext<'context>,
    env: &mut CodegenEnv<'context>,
    callee: &Expr,
    generic_args: Option<&[Type]>,
) -> Result<FunctionValue<'context>, CodegenError> {
    match *callee {
        Expr::Identifier { ref name, .. } => {
            let is_stdlib_name =
                crate::codegen::functions_stdlib::is_stdlib_runtime_name(name.as_str())
                    || is_array_intrinsic_name(name.as_str());
            let base_function = if let Some(imported_runtime_name) =
                env.imported_functions.get(name)
            {
                if is_array_intrinsic_name(imported_runtime_name.as_str()) {
                    return Err(CodegenError::new(format!(
                        "{imported_runtime_name} is compiler-lowered and does not resolve to a standalone runtime symbol",
                    )));
                }
                if let Some(error) =
                    crate::codegen::functions_stdlib::terminal_proposal_runtime_gate_error(
                        imported_runtime_name.as_str(),
                    )
                {
                    return Err(error);
                }
                codegen_context
                    .module
                    .get_function(imported_runtime_name.as_str())
                    .or_else(|| {
                        crate::codegen::functions_stdlib::declare_stdlib_function(
                            codegen_context,
                            imported_runtime_name.as_str(),
                        )
                    })
                    .ok_or_else(|| {
                        CodegenError::new(format!(
                            "missing runtime function for imported symbol '{name}'"
                        ))
                    })?
            } else if let Some(existing) = codegen_context.module.get_function(name.as_str()) {
                existing
            } else if let Some(imported_signature) = env.imported_signatures.get(name).cloned() {
                declare_external_imported_function(
                    codegen_context,
                    name.as_str(),
                    &imported_signature,
                )?
            } else if let Some(stdlib_function) =
                crate::codegen::functions_stdlib::declare_stdlib_function(codegen_context, name)
            {
                stdlib_function
            } else {
                return Err(CodegenError::new(format!("unknown function: {name}")));
            };
            if let Some(explicit_generic_args) = generic_args {
                let concrete_types = explicit_generic_args
                    .iter()
                    .map(ast_type_to_core_type_for_signature)
                    .collect::<Result<Vec<_>, _>>()?;
                if !concrete_types.is_empty() && !is_stdlib_name {
                    return Ok(ensure_monomorphized_function_declaration(
                        codegen_context,
                        env,
                        base_function,
                        name,
                        concrete_types.as_slice(),
                    ));
                }
            }
            Ok(base_function)
        }
        Expr::Lambda {
            ref params,
            ref return_types,
            ref error_types,
            ref captured_variables,
            ref body,
            ..
        } => {
            let mut parameter_types = params
                .iter()
                .map(|param| ast_type_to_core_type_for_signature(&param.param_type))
                .collect::<Result<Vec<_>, _>>()?;
            for capture in captured_variables {
                if let Some(binding) = env.variables.get(capture) {
                    parameter_types.push(binding.core_type.clone());
                } else {
                    parameter_types.push(CoreType::Int64);
                }
            }
            let return_core_types = return_types
                .iter()
                .map(ast_type_to_core_type_for_signature)
                .collect::<Result<Vec<_>, _>>()?;
            let metadata_params = parameter_types
                .iter()
                .map(|core_type| core_type_to_llvm(codegen_context.context, core_type).into())
                .collect::<Vec<BasicMetadataTypeEnum<'context>>>();
            let error_core_types = error_types
                .iter()
                .map(|error_type| CoreType::Generic {
                    name: error_type.clone(),
                    type_args: Vec::new(),
                })
                .collect::<Vec<_>>();
            let function_type = build_function_type(
                codegen_context,
                &metadata_params,
                &return_core_types,
                &error_core_types,
            )?;
            let lambda_name = env.next_name("lambda");
            let function =
                codegen_context
                    .module
                    .add_function(lambda_name.as_str(), function_type, None);
            let entry = codegen_context
                .context
                .append_basic_block(function, "entry");
            codegen_context.builder.position_at_end(entry);

            // Captures follow explicit parameters in the callback ABI. Both
            // are borrowed for this invocation and restore any hidden slot.
            let names = params
                .iter()
                .map(|param| &param.name)
                .chain(captured_variables);
            let mut shadowed_bindings = Vec::new();
            for ((name, core_type), value) in names.zip(parameter_types).zip(function.get_params())
            {
                let alloca = codegen_context
                    .builder
                    .build_alloca(value.get_type(), name)?;
                codegen_context.builder.build_store(alloca, value)?;
                let previous = env.variables.insert(
                    name.clone(),
                    VariableBinding {
                        alloca,
                        core_type,
                        length: None,
                        capacity: None,
                        is_mutable: false,
                    },
                );
                shadowed_bindings.push((name.clone(), previous));
            }

            // A block return must not unwind the caller's frames.
            let outer_frames = core::mem::take(&mut env.scope_stack);
            env.enter_function_frame(!error_types.is_empty());
            env.current_function_return_types
                .push(return_core_types.clone());
            let codegen_result: Result<(), CodegenError> =
                env.with_loop_isolated(|env| match body {
                    crate::ast::LambdaBody::Expression(expr) => {
                        let result = crate::codegen::expressions::codegen_expression(
                            codegen_context,
                            env,
                            expr,
                            return_core_types.first(),
                        )?;
                        if let Some(ty) = return_core_types.first() {
                            use super::binding_store::{
                                Ownership, result_ownership, retain_new_binding_value_if_needed,
                            };
                            if result_ownership(codegen_context, env, expr, ty)
                                == Ownership::Borrowed
                            {
                                retain_new_binding_value_if_needed(codegen_context, ty, result)?;
                            }
                        }
                        env.exit_scope_cleanup(codegen_context, &[])?;
                        codegen_context.emit_application_return(Some(result))?;
                        Ok(())
                    }
                    crate::ast::LambdaBody::Block(stmts) => {
                        for stmt in stmts {
                            crate::codegen::statements::codegen_statement(
                                codegen_context,
                                env,
                                stmt,
                            )?;
                        }
                        // If no explicit return, emit default
                        if codegen_context.builder.get_insert_block().is_some() {
                            emit_default_return(codegen_context, env, &return_core_types)?;
                        }
                        Ok(())
                    }
                });

            env.scope_stack = outer_frames;
            env.current_function_return_types.pop();
            for (binding_name, previous_binding) in shadowed_bindings.into_iter().rev() {
                if let Some(binding) = previous_binding {
                    env.variables.insert(binding_name, binding);
                } else {
                    env.variables.remove(binding_name.as_str());
                }
            }

            codegen_result?;

            Ok(function)
        }
        _ => Err(CodegenError::new(String::from(
            "unsupported call callee expression",
        ))),
    }
}
