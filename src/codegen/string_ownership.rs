//! Helpers for compiler-owned string value semantics.
//!
//! Opalescent strings lower to `i8*` for C ABI compatibility, but source-level
//! `string` values are owned values. Runtime helpers retain/release managed heap
//! strings and no-op for static string literals.

extern crate alloc;

use crate::ast::Expr;
use crate::codegen::context::CodegenContext;
use crate::codegen::error::CodegenError;
use crate::codegen::expressions::CodegenEnv;
use alloc::string::String;
use inkwell::AddressSpace;
use inkwell::values::{BasicValueEnum, FunctionValue, PointerValue};

/// Declare or return the runtime helper that retains managed strings.
pub(crate) fn declare_or_get_opal_string_retain<'context>(
    codegen_context: &CodegenContext<'context>,
) -> FunctionValue<'context> {
    let module = &codegen_context.module;
    if let Some(function) = module.get_function("opal_string_retain") {
        return function;
    }
    let i8_ptr_type = codegen_context
        .context
        .i8_type()
        .ptr_type(AddressSpace::default());
    let function_type = i8_ptr_type.fn_type(&[i8_ptr_type.into()], false);
    module.add_function("opal_string_retain", function_type, None)
}

/// Declare or return the runtime helper that adopts freshly allocated strings.
pub(crate) fn declare_or_get_opal_string_adopt<'context>(
    codegen_context: &CodegenContext<'context>,
) -> FunctionValue<'context> {
    let module = &codegen_context.module;
    if let Some(function) = module.get_function("opal_string_adopt") {
        return function;
    }
    let i8_ptr_type = codegen_context
        .context
        .i8_type()
        .ptr_type(AddressSpace::default());
    let function_type = i8_ptr_type.fn_type(&[i8_ptr_type.into()], false);
    module.add_function("opal_string_adopt", function_type, None)
}

/// Declare or return the runtime helper that releases managed strings.
pub(crate) fn declare_or_get_opal_string_release<'context>(
    codegen_context: &CodegenContext<'context>,
) -> FunctionValue<'context> {
    let module = &codegen_context.module;
    if let Some(function) = module.get_function("opal_string_release") {
        return function;
    }
    let i8_ptr_type = codegen_context
        .context
        .i8_type()
        .ptr_type(AddressSpace::default());
    let function_type = codegen_context
        .context
        .void_type()
        .fn_type(&[i8_ptr_type.into()], false);
    module.add_function("opal_string_release", function_type, None)
}

/// Declare or return the runtime helper that allocates managed strings.
pub(crate) fn declare_or_get_opal_string_alloc<'context>(
    codegen_context: &CodegenContext<'context>,
) -> FunctionValue<'context> {
    let module = &codegen_context.module;
    if let Some(function) = module.get_function("opal_string_alloc") {
        return function;
    }
    let i8_ptr_type = codegen_context
        .context
        .i8_type()
        .ptr_type(AddressSpace::default());
    let function_type = i8_ptr_type.fn_type(&[codegen_context.context.i64_type().into()], false);
    module.add_function("opal_string_alloc", function_type, None)
}

/// Emit a call that adopts a raw string pointer and returns the managed pointer.
pub(crate) fn emit_string_adopt<'context>(
    codegen_context: &CodegenContext<'context>,
    value: BasicValueEnum<'context>,
    name: &str,
) -> Result<BasicValueEnum<'context>, CodegenError> {
    if !value.is_pointer_value() {
        return Err(CodegenError::new(String::from(
            "string adopt expected pointer value",
        )));
    }
    let adopt_fn = declare_or_get_opal_string_adopt(codegen_context);
    let call =
        codegen_context
            .builder
            .build_call(adopt_fn, &[value.into_pointer_value().into()], name)?;
    call.try_as_basic_value().basic().ok_or_else(|| {
        CodegenError::new(String::from(
            "opal_string_adopt should return pointer value",
        ))
    })
}

/// Emit a retain for a basic value known to contain a string pointer.
pub(crate) fn emit_string_retain<'context>(
    codegen_context: &CodegenContext<'context>,
    value: BasicValueEnum<'context>,
    name: &str,
) -> Result<(), CodegenError> {
    if !value.is_pointer_value() {
        return Err(CodegenError::new(String::from(
            "string retain expected pointer value",
        )));
    }
    emit_string_retain_pointer(codegen_context, value.into_pointer_value(), name)
}

/// Emit a retain for a raw string pointer value.
pub(crate) fn emit_string_retain_pointer<'context>(
    codegen_context: &CodegenContext<'context>,
    value: PointerValue<'context>,
    name: &str,
) -> Result<(), CodegenError> {
    let retain_fn = declare_or_get_opal_string_retain(codegen_context);
    let _call = codegen_context
        .builder
        .build_call(retain_fn, &[value.into()], name)?;
    Ok(())
}

/// Emit a release for a basic value known to contain a string pointer.
pub(crate) fn emit_string_release<'context>(
    codegen_context: &CodegenContext<'context>,
    value: BasicValueEnum<'context>,
    name: &str,
) -> Result<(), CodegenError> {
    if !value.is_pointer_value() {
        return Err(CodegenError::new(String::from(
            "string release expected pointer value",
        )));
    }
    emit_string_release_pointer(codegen_context, value.into_pointer_value(), name)
}

/// Emit a release for a raw string pointer value.
pub(crate) fn emit_string_release_pointer<'context>(
    codegen_context: &CodegenContext<'context>,
    value: PointerValue<'context>,
    name: &str,
) -> Result<(), CodegenError> {
    let release_fn = declare_or_get_opal_string_release(codegen_context);
    let _call = codegen_context
        .builder
        .build_call(release_fn, &[value.into()], name)?;
    Ok(())
}

/// Retain a string result when crossing an ownership boundary if the expression is borrowed.
pub(crate) fn retain_string_for_expr_boundary<'context>(
    codegen_context: &CodegenContext<'context>,
    env: &mut CodegenEnv<'context>,
    expr: &Expr,
    value: BasicValueEnum<'context>,
) -> Result<(), CodegenError> {
    if crate::codegen::binding_store::value_expr_is_borrowed(env, expr) {
        emit_string_retain(
            codegen_context,
            value,
            env.next_name("string.boundary.retain").as_str(),
        )?;
    }
    Ok(())
}

/// The Fs*Result ABI owns a raw error in its final field. Other C results
/// can contain literal errors and must not be passed to this adapter.
fn adopt_filesystem_error<'ctx>(
    codegen: &CodegenContext<'ctx>,
    name: &str,
    value: BasicValueEnum<'ctx>,
) -> Result<BasicValueEnum<'ctx>, CodegenError> {
    if !matches!(
        name,
        "absolute_path_sync"
            | "current_working_directory_sync"
            | "current_executable_path_sync"
            | "current_executable_directory_sync"
            | "set_current_working_directory_sync"
            | "get_environment_variable"
            | "get_environment_variable_or"
            | "environment_variable_exists"
            | "read_contents_sync"
            | "read_text_sync"
            | "read_first_line_sync"
            | "read_lines_sync"
            | "read_bytes_at_offset_sync"
            | "write_contents_sync"
            | "write_text_sync"
            | "write_contents_atomic_sync"
            | "write_text_atomic_sync"
            | "append_contents_sync"
            | "append_text_sync"
            | "write_bytes_at_offset_sync"
            | "create_file_sync"
            | "delete_file_sync"
            | "copy_file_sync"
            | "move_path_sync"
            | "path_exists_sync"
            | "read_metadata_sync"
            | "read_metadata_nofollow_sync"
            | "create_directory_sync"
            | "create_directory_recursive_sync"
            | "delete_directory_sync"
            | "delete_directory_recursive_sync"
            | "list_directory_sync"
            | "is_file_sync"
            | "is_file_nofollow_sync"
            | "is_directory_sync"
            | "is_directory_nofollow_sync"
    ) || !value.is_struct_value()
    {
        return Ok(value);
    }
    let result = value.into_struct_value();
    let index = super::error_abi::error_field_index(result.get_type().count_fields());
    let raw = codegen
        .builder
        .build_extract_value(result, index, "fs.error.raw")?;
    let adapter = codegen
        .module
        .get_function("opal_adopt_fs_error")
        .unwrap_or_else(|| {
            let ptr = codegen.context.i8_type().ptr_type(AddressSpace::default());
            codegen.module.add_function(
                "opal_adopt_fs_error",
                ptr.fn_type(&[ptr.into()], false),
                None,
            )
        });
    let error = codegen
        .builder
        .build_call(adapter, &[raw.into()], "fs.error")?
        .try_as_basic_value()
        .basic()
        .ok_or_else(|| CodegenError::new("missing adopted filesystem error"))?;
    Ok(codegen
        .builder
        .build_insert_value(result, error, index, "fs.result")?
        .into_struct_value()
        .into())
}

/// Normalize C ownership before any guard or propagation. The raw payload
/// and count are undefined on failure, so only inspect them on success.
pub(crate) fn adopt_runtime_result<'context>(
    codegen_context: &CodegenContext<'context>,
    env: &mut CodegenEnv<'context>,
    call_result: BasicValueEnum<'context>,
    callee: FunctionValue<'context>,
) -> Result<BasicValueEnum<'context>, CodegenError> {
    if callee.count_basic_blocks() != 0 || codegen_context.native_function_outcome(callee).is_some()
    {
        return Ok(call_result);
    }
    let name = callee.get_name().to_str().unwrap_or_default();
    let call_result = adopt_filesystem_error(codegen_context, name, call_result)?;
    let symbol = match name {
        "read_lines_sync" | "list_directory_sync" | "string_split_lines" => "array",
        "read_contents_sync" | "read_bytes_at_offset_sync" => "opal_adopt_file_bytes",
        "read_metadata_sync" | "read_metadata_nofollow_sync" => "opal_adopt_file_metadata",
        "path_from"
        | "join_path_components"
        | "path_parent_directory"
        | "normalize_path"
        | "absolute_path_sync"
        | "current_working_directory_sync"
        | "current_executable_path_sync"
        | "current_executable_directory_sync" => "opal_string_adopt",
        name if crate::codegen::scope_tracker::runtime_returns_owned_string(name) => {
            "opal_string_adopt"
        }
        _ => return Ok(call_result),
    };
    normalize_result(codegen_context, env, call_result, name, symbol)
}

/// Convert a raw pointer or the success arm of a fallible result.
fn normalize_result<'context>(
    codegen_context: &CodegenContext<'context>,
    env: &mut CodegenEnv<'context>,
    call_result: BasicValueEnum<'context>,
    name: &str,
    symbol: &str,
) -> Result<BasicValueEnum<'context>, CodegenError> {
    let adopt = |value: BasicValueEnum<'context>| {
        let module = &codegen_context.module;
        let function = module.get_function(symbol).unwrap_or_else(|| {
            let pointer = codegen_context
                .context
                .i8_type()
                .ptr_type(AddressSpace::default());
            module.add_function(symbol, pointer.fn_type(&[pointer.into()], false), None)
        });
        codegen_context
            .builder
            .build_call(function, &[value.into()], "call.adopt")?
            .try_as_basic_value()
            .basic()
            .ok_or_else(|| CodegenError::new("missing adopted result"))
    };
    if call_result.is_pointer_value() {
        return adopt(call_result);
    }
    if call_result.is_struct_value() {
        let struct_value = call_result.into_struct_value();
        let builder = &codegen_context.builder;
        let parent = super::expressions::current_function(codegen_context)?;
        let success = codegen_context
            .context
            .append_basic_block(parent, "adopt.success");
        let failed = codegen_context
            .context
            .append_basic_block(parent, "adopt.error");
        let done = codegen_context
            .context
            .append_basic_block(parent, "adopt.done");
        let index = super::error_abi::error_field_index(struct_value.get_type().count_fields());
        let error = builder
            .build_extract_value(struct_value, index, "adopt.sentinel")?
            .into_pointer_value();
        let ok = builder.build_is_null(error, "adopt.ok")?;
        builder.build_conditional_branch(ok, success, failed)?;
        builder.position_at_end(success);
        let raw = builder.build_extract_value(struct_value, 0, "adopt.raw")?;
        let managed = if symbol == "array" {
            let count = builder
                .build_extract_value(struct_value, 1, "adopt.len")?
                .into_int_value();
            let element = if name == "list_directory_sync" {
                crate::type_system::types::CoreType::Generic {
                    name: String::from("FilesystemPath"),
                    type_args: alloc::vec::Vec::new(),
                }
            } else {
                crate::type_system::types::CoreType::String
            };
            super::expressions_array::materialize_owned_runtime_array_from_raw_elements(
                codegen_context,
                env,
                raw.into_pointer_value(),
                count,
                &element,
                "adopt.array",
            )?
            .into()
        } else {
            adopt(raw)?
        };
        // Only raw lists collapse (data, length) into one managed value.
        // Other APIs may have additional results, e.g. the terminal cell count.
        let ready = if symbol == "array" {
            super::error_abi::build_success_aggregate(codegen_context, managed)?
        } else {
            builder
                .build_insert_value(struct_value, managed, 0, "adopt.payload")?
                .into_struct_value()
        };
        let success_end = builder
            .get_insert_block()
            .ok_or_else(|| CodegenError::new("missing adoption block"))?;
        builder.build_unconditional_branch(done)?;
        builder.position_at_end(failed);
        let failure = if symbol == "array" {
            super::error_abi::build_error_aggregate(codegen_context, managed.get_type(), error)?
        } else {
            struct_value
        };
        builder.build_unconditional_branch(done)?;
        builder.position_at_end(done);
        let result = builder.build_phi(ready.get_type(), "adopt.result")?;
        result.add_incoming(&[(&ready, success_end), (&failure, failed)]);
        return Ok(result.as_basic_value());
    }
    Ok(call_result)
}
