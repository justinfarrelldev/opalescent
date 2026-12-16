#![allow(
    clippy::all,
    dead_code,
    clippy::let_underscore_untyped,
    clippy::missing_docs_in_private_items,
    clippy::needless_pass_by_value,
    clippy::pattern_type_mismatch,
    clippy::too_many_lines,
    clippy::undocumented_unsafe_blocks,
    unfulfilled_lint_expectations,
    reason = "internal codegen implementation module"
)]

extern crate alloc;

use crate::ast::Expr;
use crate::codegen::context::CodegenContext;
use crate::codegen::error::CodegenError;
use crate::codegen::error_abi::{
    build_error_aggregate, build_error_return_type, build_success_aggregate, intern_variant_name,
};
use crate::codegen::expressions::{CodegenEnv, codegen_expression, current_function};
use crate::codegen::expressions_array_string::{
    declare_or_get_array_drop_children_fn, declare_or_get_string_array_drop_children_fn,
    free_owned_raw_string_array,
};
use crate::codegen::rc_emitter::RcEmitter;
use crate::codegen::string_ownership::emit_string_adopt;
use crate::codegen::types::core_type_to_llvm;
use crate::token::Span;
use crate::type_system::heap_class::{HeapClass, classify_core_type};
use crate::type_system::types::CoreType;
use alloc::boxed::Box;
use alloc::format;
use alloc::string::String;
use inkwell::module::Linkage;
use inkwell::types::{BasicMetadataTypeEnum, BasicType};
use inkwell::values::{
    BasicMetadataValueEnum, BasicValue, BasicValueEnum, FunctionValue, IntValue, PointerValue,
};
use inkwell::{AddressSpace, IntPredicate};

/// Lower array literals into RC-backed payload allocations.
pub fn codegen_array_literal<'context>(
    codegen_context: &CodegenContext<'context>,
    env: &mut CodegenEnv<'context>,
    elements: &[Expr],
    expected_type: Option<&CoreType>,
) -> Result<BasicValueEnum<'context>, CodegenError> {
    codegen_array_literal_reusing(codegen_context, env, elements, expected_type, None)
}

/// Lower array indexing against RC-backed payload headers.
pub fn codegen_array_access<'context>(
    codegen_context: &CodegenContext<'context>,
    env: &mut CodegenEnv<'context>,
    object: &Expr,
    index: &Expr,
    expected_type: Option<&CoreType>,
) -> Result<BasicValueEnum<'context>, CodegenError> {
    let object_core_type = infer_expression_core_type(env, object).ok_or_else(|| {
        CodegenError::new(String::from(
            "array access receiver type could not be inferred",
        ))
    })?;
    let element_core_type = match object_core_type {
        CoreType::Array(element_type) => element_type.as_ref().clone(),
        other => {
            return Err(CodegenError::new(format!(
                "index access expects array receiver, found '{other}'"
            )));
        }
    };
    let (base_ptr, array_length) =
        resolve_array_access_base_and_length(codegen_context, env, object, &element_core_type)?;

    let index_value =
        codegen_expression(codegen_context, env, index, Some(&CoreType::Int64))?.into_int_value();

    emit_array_bounds_check(codegen_context, env, index_value, array_length)?;

    let element_ptr = build_array_element_ptr(codegen_context, env, base_ptr, index_value)?;
    let loaded = codegen_context
        .builder
        .build_load(element_ptr, &env.next_name("array.load"))?;
    retain_rc_value_if_needed(codegen_context, &element_core_type, loaded)?;

    env.exit_scope_cleanup(codegen_context, &[])?;
    let _: Option<&CoreType> = expected_type;
    Ok(loaded)
}

/// Lower string indexing through the runtime Unicode-scalar helper path.
pub fn codegen_string_access<'context>(
    codegen_context: &CodegenContext<'context>,
    env: &mut CodegenEnv<'context>,
    object: &Expr,
    index: &Expr,
    access_span: Span,
    expected_type: Option<&CoreType>,
) -> Result<BasicValueEnum<'context>, CodegenError> {
    let (string_value, index_value, string_length) = lower_string_receiver_index_and_length(
        codegen_context,
        env,
        object,
        index,
        "string.index",
    )?;

    emit_string_bounds_check(
        codegen_context,
        env,
        index_value,
        string_length,
        access_span,
    )?;

    let indexed_value = emit_string_index_success_call(
        codegen_context,
        env,
        string_value,
        index_value,
        "string.index.call",
    )?;

    env.exit_scope_cleanup(codegen_context, &[])?;
    let _: Option<&CoreType> = expected_type;
    Ok(indexed_value)
}

/// Lower fallible `array.at(index)` through the canonical `{T, err_ptr}` ABI.
pub fn codegen_array_at_call<'context>(
    codegen_context: &CodegenContext<'context>,
    env: &mut CodegenEnv<'context>,
    object: &Expr,
    index: &Expr,
) -> Result<BasicValueEnum<'context>, CodegenError> {
    let object_core_type = receiver_type(codegen_context, env, object)
        .ok_or_else(|| CodegenError::new("array access receiver type could not be inferred"))?;
    let element_core_type = match object_core_type {
        CoreType::Array(element_type) => element_type.as_ref().clone(),
        other => {
            return Err(CodegenError::new(format!(
                "array .at(...) expects array receiver, found '{other}'"
            )));
        }
    };
    let (base_ptr, array_length) =
        resolve_array_access_base_and_length(codegen_context, env, object, &element_core_type)?;
    let index_value =
        codegen_expression(codegen_context, env, index, Some(&CoreType::Int64))?.into_int_value();

    let zero = codegen_context.context.i64_type().const_zero();
    let is_non_negative = codegen_context.builder.build_int_compare(
        IntPredicate::SGE,
        index_value,
        zero,
        &env.next_name("array.at.non_negative"),
    )?;
    let is_below_length = codegen_context.builder.build_int_compare(
        IntPredicate::SLT,
        index_value,
        array_length,
        &env.next_name("array.at.in_bounds"),
    )?;
    let is_in_bounds = codegen_context.builder.build_and(
        is_non_negative,
        is_below_length,
        &env.next_name("array.at.valid"),
    )?;

    let result_value_type = core_type_to_llvm(codegen_context.context, &element_core_type);
    let result_type = build_error_return_type(
        codegen_context.context,
        Some(result_value_type.as_basic_type_enum()),
    );
    let result_alloca = codegen_context
        .builder
        .build_alloca(result_type, &env.next_name("array.at.result"))?;
    let current_fn = current_function(codegen_context)?;
    let success_block = codegen_context
        .context
        .append_basic_block(current_fn, &env.next_name("array.at.success"));
    let error_block = codegen_context
        .context
        .append_basic_block(current_fn, &env.next_name("array.at.error"));
    let cont_block = codegen_context
        .context
        .append_basic_block(current_fn, &env.next_name("array.at.cont"));
    codegen_context
        .builder
        .build_conditional_branch(is_in_bounds, success_block, error_block)?;

    codegen_context.builder.position_at_end(success_block);
    let element_ptr = build_array_element_ptr(codegen_context, env, base_ptr, index_value)?;
    let loaded = codegen_context
        .builder
        .build_load(element_ptr, &env.next_name("array.at.load"))?;
    retain_rc_value_if_needed(codegen_context, &element_core_type, loaded)?;
    let success_result = build_success_aggregate(codegen_context, loaded)?;
    codegen_context
        .builder
        .build_store(result_alloca, success_result)?;
    codegen_context
        .builder
        .build_unconditional_branch(cont_block)?;

    codegen_context.builder.position_at_end(error_block);
    let error_ptr = intern_variant_name(codegen_context, env, "IndexOutOfBoundsError")?;
    let error_result = build_error_aggregate(
        codegen_context,
        result_value_type.as_basic_type_enum(),
        error_ptr,
    )?;
    codegen_context
        .builder
        .build_store(result_alloca, error_result)?;
    codegen_context
        .builder
        .build_unconditional_branch(cont_block)?;

    codegen_context.builder.position_at_end(cont_block);
    env.exit_scope_cleanup(codegen_context, &[])?;
    codegen_context
        .builder
        .build_load(result_alloca, &env.next_name("array.at.result.load"))
        .map_err(Into::into)
}

/// Lower fallible `string.at(index)` through the canonical `{string, err_ptr}` ABI.
pub fn codegen_string_at_call<'context>(
    codegen_context: &CodegenContext<'context>,
    env: &mut CodegenEnv<'context>,
    object: &Expr,
    index: &Expr,
) -> Result<BasicValueEnum<'context>, CodegenError> {
    let (string_value, index_value, string_length) =
        lower_string_receiver_index_and_length(codegen_context, env, object, index, "string.at")?;

    let zero = codegen_context.context.i64_type().const_zero();
    let is_non_negative = codegen_context.builder.build_int_compare(
        IntPredicate::SGE,
        index_value,
        zero,
        &env.next_name("string.at.non_negative"),
    )?;
    let is_below_length = codegen_context.builder.build_int_compare(
        IntPredicate::SLT,
        index_value,
        string_length,
        &env.next_name("string.at.in_bounds"),
    )?;
    let is_in_bounds = codegen_context.builder.build_and(
        is_non_negative,
        is_below_length,
        &env.next_name("string.at.valid"),
    )?;

    let result_type = build_error_return_type(
        codegen_context.context,
        Some(string_value.get_type().as_basic_type_enum()),
    );
    let result_alloca = codegen_context
        .builder
        .build_alloca(result_type, &env.next_name("string.at.result"))?;
    let current_fn = current_function(codegen_context)?;
    let success_block = codegen_context
        .context
        .append_basic_block(current_fn, &env.next_name("string.at.success"));
    let error_block = codegen_context
        .context
        .append_basic_block(current_fn, &env.next_name("string.at.error"));
    let cont_block = codegen_context
        .context
        .append_basic_block(current_fn, &env.next_name("string.at.cont"));
    codegen_context
        .builder
        .build_conditional_branch(is_in_bounds, success_block, error_block)?;

    codegen_context.builder.position_at_end(success_block);
    let indexed_value = emit_string_index_success_call(
        codegen_context,
        env,
        string_value,
        index_value,
        "string.at.call",
    )?;
    let success_result = build_success_aggregate(codegen_context, indexed_value)?;
    codegen_context
        .builder
        .build_store(result_alloca, success_result)?;
    codegen_context
        .builder
        .build_unconditional_branch(cont_block)?;

    codegen_context.builder.position_at_end(error_block);
    let error_ptr = intern_variant_name(codegen_context, env, "IndexOutOfBoundsError")?;
    let error_result = build_error_aggregate(
        codegen_context,
        string_value.get_type().as_basic_type_enum(),
        error_ptr,
    )?;
    codegen_context
        .builder
        .build_store(result_alloca, error_result)?;
    codegen_context
        .builder
        .build_unconditional_branch(cont_block)?;

    codegen_context.builder.position_at_end(cont_block);
    env.exit_scope_cleanup(codegen_context, &[])?;
    codegen_context
        .builder
        .build_load(result_alloca, &env.next_name("string.at.result.load"))
        .map_err(Into::into)
}

pub fn codegen_identifier_indexed_array_assignment<'context>(
    codegen_context: &CodegenContext<'context>,
    env: &mut CodegenEnv<'context>,
    object: &Expr,
    index: &Expr,
    value: &Expr,
) -> Result<(), CodegenError> {
    if !is_identifier_backed_index_assignment_target(object) {
        return Err(CodegenError::new(String::from(
            "indexed assignment currently requires identifier array receiver",
        )));
    }

    let element_core_type = infer_expression_core_type(env, object)
        .ok_or_else(|| {
            CodegenError::new(String::from(
                "index assignment receiver type could not be inferred",
            ))
        })
        .and_then(|core_type| match core_type {
            CoreType::Array(element_type) => Ok(*element_type),
            other => Err(CodegenError::new(format!(
                "index assignment expects array receiver, found '{other}'"
            ))),
        })?;
    env.enter_operand_scope();
    let replacement_value =
        codegen_expression(codegen_context, env, value, Some(&element_core_type))?;
    let borrowed = crate::codegen::binding_store::value_expr_is_borrowed(env, value);
    crate::codegen::binding_store::hold_managed_initializer(
        codegen_context,
        env,
        &element_core_type,
        replacement_value,
        borrowed,
    )?;

    match *object {
        Expr::Identifier { ref name, .. } => {
            let offset = codegen_expression(codegen_context, env, index, Some(&CoreType::Int64))?
                .into_int_value();
            let binding = mutable_array_binding(env, name)?;
            let binding_alloca = binding.alloca;
            let array_value =
                load_array_payload_ptr_from_binding(codegen_context, env, name, binding)?;
            let _updated_array = codegen_indexed_array_assignment_for_array_value(
                codegen_context,
                env,
                array_value,
                Some(binding_alloca),
                &element_core_type,
                offset,
                replacement_value,
                true,
                None,
                "index.assign",
            )?;
            Ok(())
        }
        Expr::Index {
            object: ref outer_object,
            index: ref outer_index,
            ..
        } => codegen_nested_indexed_array_assignment(
            codegen_context,
            env,
            outer_object,
            outer_index,
            index,
            replacement_value,
            &element_core_type,
        ),
        _ => Err(CodegenError::new(String::from(
            "indexed assignment currently requires identifier array receiver",
        ))),
    }?;
    env.exit_scope_cleanup(codegen_context, &[])
}

fn lower_read_receiver<'ctx>(
    codegen: &CodegenContext<'ctx>,
    env: &mut CodegenEnv<'ctx>,
    object: &Expr,
    expected: Option<&CoreType>,
) -> Result<BasicValueEnum<'ctx>, CodegenError> {
    // Only a readonly parameter is guaranteed stable across a mutable borrow.
    if matches!(*object, Expr::Identifier { ref name, .. } if env.variables.get(name).is_some_and(|slot| env.is_readonly_parameter(slot.alloca)))
    {
        return codegen_expression(codegen, env, object, expected);
    }
    super::binding_store::lower_held_operand(codegen, env, object, expected)
}

fn lower_string_receiver_index_and_length<'context>(
    codegen_context: &CodegenContext<'context>,
    env: &mut CodegenEnv<'context>,
    object: &Expr,
    index: &Expr,
    name_prefix: &str,
) -> Result<
    (
        PointerValue<'context>,
        IntValue<'context>,
        IntValue<'context>,
    ),
    CodegenError,
> {
    let object_core_type = receiver_type(codegen_context, env, object).ok_or_else(|| {
        CodegenError::new(String::from(
            "string access receiver type could not be inferred",
        ))
    })?;
    if object_core_type != CoreType::String {
        return Err(CodegenError::new(format!(
            "index access expects string receiver, found '{object_core_type}'"
        )));
    }

    env.enter_operand_scope();
    let string_value = lower_read_receiver(codegen_context, env, object, Some(&CoreType::String))?
        .into_pointer_value();
    let index_value =
        codegen_expression(codegen_context, env, index, Some(&CoreType::Int64))?.into_int_value();
    let string_length_fn =
        crate::codegen::functions_stdlib::declare_stdlib_function(codegen_context, "string_length")
            .ok_or_else(|| CodegenError::new(String::from("string_length declaration missing")))?;
    let length_call = codegen_context.builder.build_call(
        string_length_fn,
        &[string_value.into()],
        &env.next_name(format!("{name_prefix}.length").as_str()),
    )?;
    let string_length = length_call
        .try_as_basic_value()
        .basic()
        .ok_or_else(|| CodegenError::new(String::from("string_length returned no value")))?
        .into_int_value();

    Ok((string_value, index_value, string_length))
}

fn emit_string_index_success_call<'context>(
    codegen_context: &CodegenContext<'context>,
    env: &mut CodegenEnv<'context>,
    string_value: PointerValue<'context>,
    index_value: IntValue<'context>,
    name_prefix: &str,
) -> Result<BasicValueEnum<'context>, CodegenError> {
    let string_index_fn =
        crate::codegen::functions_stdlib::declare_stdlib_function(codegen_context, "string_index")
            .ok_or_else(|| CodegenError::new(String::from("string_index declaration missing")))?;
    let index_call = codegen_context.builder.build_call(
        string_index_fn,
        &[string_value.into(), index_value.into()],
        &env.next_name(name_prefix),
    )?;
    index_call
        .try_as_basic_value()
        .basic()
        .ok_or_else(|| CodegenError::new(String::from("string_index returned no value")))
}

fn codegen_nested_indexed_array_assignment<'context>(
    codegen_context: &CodegenContext<'context>,
    env: &mut CodegenEnv<'context>,
    outer_object: &Expr,
    outer_index: &Expr,
    inner_index: &Expr,
    replacement_value: BasicValueEnum<'context>,
    element_core_type: &CoreType,
) -> Result<(), CodegenError> {
    let Expr::Identifier { ref name, .. } = *outer_object else {
        return Err(CodegenError::new(String::from(
            "indexed assignment currently requires identifier array receiver",
        )));
    };
    let outer_index_value =
        codegen_expression(codegen_context, env, outer_index, Some(&CoreType::Int64))?
            .into_int_value();
    let inner_index_value =
        codegen_expression(codegen_context, env, inner_index, Some(&CoreType::Int64))?
            .into_int_value();
    let outer_binding = mutable_array_binding(env, name)?;
    let outer_binding_alloca = outer_binding.alloca;
    let row_core_type = infer_expression_core_type(env, outer_object)
        .ok_or_else(|| {
            CodegenError::new(String::from(
                "outer array assignment receiver type could not be inferred",
            ))
        })
        .and_then(|core_type| match core_type {
            CoreType::Array(element_type) => Ok(*element_type),
            other => Err(CodegenError::new(format!(
                "index assignment expects array receiver, found '{other}'"
            ))),
        })?;

    let outer_array_value =
        load_array_payload_ptr_from_binding(codegen_context, env, name, outer_binding)?;
    let outer_length = load_array_length_from_value(
        codegen_context,
        env,
        outer_array_value,
        "index.assign.outer",
    )?;
    let outer_data_ptr = load_array_data_ptr_for_element_type(
        codegen_context,
        env,
        outer_array_value,
        &row_core_type,
        "index.assign.outer",
    )?;
    emit_array_bounds_check(codegen_context, env, outer_index_value, outer_length)?;

    let outer_slot =
        build_array_element_ptr(codegen_context, env, outer_data_ptr, outer_index_value)?;
    let loaded_row_value = codegen_context
        .builder
        .build_load(outer_slot, &env.next_name("index.assign.outer.row.load"))?;
    if !loaded_row_value.is_pointer_value() {
        return Err(CodegenError::new(String::from(
            "nested indexed assignment expected row array payload pointer",
        )));
    }
    let row_array_value = cast_array_payload_to_i8_ptr(
        codegen_context,
        env,
        loaded_row_value.into_pointer_value(),
        "index.assign.outer.row",
    )?;

    let emitter = RcEmitter::new(&codegen_context.builder, &codegen_context.module);
    let outer_unique_result = emitter.emit_is_unique(outer_array_value)?;
    let outer_is_unique = codegen_context.builder.build_int_compare(
        IntPredicate::NE,
        outer_unique_result,
        outer_unique_result.get_type().const_zero(),
        &env.next_name("index.assign.outer.unique"),
    )?;

    let updated_row = codegen_indexed_array_assignment_for_array_value(
        codegen_context,
        env,
        row_array_value,
        None,
        element_core_type,
        inner_index_value,
        replacement_value,
        true,
        Some(outer_is_unique),
        "index.assign.inner",
    )?;
    let _updated_outer = codegen_indexed_array_assignment_for_array_value(
        codegen_context,
        env,
        outer_array_value,
        Some(outer_binding_alloca),
        &row_core_type,
        outer_index_value,
        updated_row.as_basic_value_enum(),
        false,
        None,
        "index.assign.outer",
    )?;
    Ok(())
}

fn codegen_indexed_array_assignment_for_array_value<'context>(
    codegen_context: &CodegenContext<'context>,
    env: &mut CodegenEnv<'context>,
    array_value: PointerValue<'context>,
    binding_alloca: Option<PointerValue<'context>>,
    element_core_type: &CoreType,
    index_value: IntValue<'context>,
    replacement_value: BasicValueEnum<'context>,
    replacement_needs_retain: bool,
    in_place_guard: Option<IntValue<'context>>,
    name_prefix: &str,
) -> Result<PointerValue<'context>, CodegenError> {
    let array_length =
        load_array_length_from_value(codegen_context, env, array_value, name_prefix)?;
    let array_capacity =
        load_array_capacity_from_value(codegen_context, env, array_value, name_prefix)?;
    let source_data_ptr = load_array_data_ptr_for_element_type(
        codegen_context,
        env,
        array_value,
        element_core_type,
        name_prefix,
    )?;

    emit_array_bounds_check(codegen_context, env, index_value, array_length)?;

    let emitter = RcEmitter::new(&codegen_context.builder, &codegen_context.module);
    let unique_result = emitter.emit_is_unique(array_value)?;
    let mut is_unique = codegen_context.builder.build_int_compare(
        IntPredicate::NE,
        unique_result,
        unique_result.get_type().const_zero(),
        &env.next_name(format!("{name_prefix}.unique").as_str()),
    )?;
    if let Some(in_place_guard) = in_place_guard {
        is_unique = codegen_context.builder.build_and(
            is_unique,
            in_place_guard,
            &env.next_name(format!("{name_prefix}.guarded.unique").as_str()),
        )?;
    }

    let current_fn = current_function(codegen_context)?;
    let unique_block = codegen_context.context.append_basic_block(
        current_fn,
        &env.next_name(format!("{name_prefix}.unique.block").as_str()),
    );
    let shared_block = codegen_context.context.append_basic_block(
        current_fn,
        &env.next_name(format!("{name_prefix}.shared.block").as_str()),
    );
    let cont_block = codegen_context.context.append_basic_block(
        current_fn,
        &env.next_name(format!("{name_prefix}.cont").as_str()),
    );
    let result_alloca = codegen_context.builder.build_alloca(
        array_value.get_type(),
        &env.next_name(format!("{name_prefix}.result").as_str()),
    )?;
    codegen_context
        .builder
        .build_conditional_branch(is_unique, unique_block, shared_block)?;

    codegen_context.builder.position_at_end(unique_block);
    let overwrite_slot =
        build_array_element_ptr(codegen_context, env, source_data_ptr, index_value)?;
    let overwritten_value_unique = (matches!(element_core_type, CoreType::String)
        || requires_rc_runtime_hooks(codegen_context, element_core_type))
    .then(|| {
        codegen_context.builder.build_load(
            overwrite_slot,
            &env.next_name(format!("{name_prefix}.unique.old.load").as_str()),
        )
    })
    .transpose()?;
    if replacement_needs_retain {
        retain_rc_value_if_needed(codegen_context, element_core_type, replacement_value)?;
    }
    let unique_value = crate::codegen::binding_store::aggregate_transfer(
        codegen_context,
        element_core_type,
        replacement_value,
    )?;
    codegen_context
        .builder
        .build_store(overwrite_slot, unique_value)?;
    if let Some(overwritten_value) = overwritten_value_unique {
        release_rc_value_if_needed(codegen_context, element_core_type, overwritten_value)?;
    }
    if binding_alloca.is_none() {
        // An unbound result (a nested row) transfers one independent owner,
        // whether it is the original row or a newly allocated copy.
        emitter.emit_inc(array_value)?;
    }
    codegen_context
        .builder
        .build_store(result_alloca, array_value)?;
    codegen_context
        .builder
        .build_unconditional_branch(cont_block)?;

    codegen_context.builder.position_at_end(shared_block);
    let (cloned_array_value, cloned_data_ptr) = allocate_array_payload(
        codegen_context,
        env,
        element_core_type,
        array_length,
        array_capacity,
        name_prefix,
    )?;
    clone_array_elements_into_payload(
        codegen_context,
        env,
        element_core_type,
        source_data_ptr,
        cloned_data_ptr,
        array_length,
        name_prefix,
    )?;

    let shared_overwrite_slot =
        build_array_element_ptr(codegen_context, env, cloned_data_ptr, index_value)?;
    let overwritten_value_shared = (matches!(element_core_type, CoreType::String)
        || requires_rc_runtime_hooks(codegen_context, element_core_type))
    .then(|| {
        codegen_context.builder.build_load(
            shared_overwrite_slot,
            &env.next_name(format!("{name_prefix}.shared.old.load").as_str()),
        )
    })
    .transpose()?;
    if replacement_needs_retain {
        retain_rc_value_if_needed(codegen_context, element_core_type, replacement_value)?;
    }
    let shared_value = crate::codegen::binding_store::aggregate_transfer(
        codegen_context,
        element_core_type,
        replacement_value,
    )?;
    codegen_context
        .builder
        .build_store(shared_overwrite_slot, shared_value)?;
    if let Some(overwritten_value) = overwritten_value_shared {
        release_rc_value_if_needed(codegen_context, element_core_type, overwritten_value)?;
    }
    if let Some(binding_alloca) = binding_alloca {
        codegen_context
            .builder
            .build_store(binding_alloca, cloned_array_value)?;
        let rebind_emitter = RcEmitter::new(&codegen_context.builder, &codegen_context.module);
        rebind_emitter.emit_dec(array_value)?;
    }
    codegen_context
        .builder
        .build_store(result_alloca, cloned_array_value)?;
    codegen_context
        .builder
        .build_unconditional_branch(cont_block)?;

    codegen_context.builder.position_at_end(cont_block);
    Ok(codegen_context
        .builder
        .build_load(
            result_alloca,
            &env.next_name(format!("{name_prefix}.result.load").as_str()),
        )?
        .into_pointer_value())
}

fn mutable_array_binding<'context>(
    env: &CodegenEnv<'context>,
    name: &str,
) -> Result<crate::codegen::expressions::VariableBinding<'context>, CodegenError> {
    let Some(binding) = env.variables.get(name).cloned() else {
        return Err(CodegenError::new(format!(
            "assignment target '{name}' not found"
        )));
    };
    if !binding.is_mutable {
        return Err(CodegenError::new(format!(
            "cannot assign to immutable variable: {name}"
        )));
    }
    Ok(binding)
}

fn is_identifier_backed_index_assignment_target(object: &Expr) -> bool {
    match *object {
        Expr::Identifier { .. } => true,
        Expr::Index { ref object, .. } => matches!(object.as_ref(), Expr::Identifier { .. }),
        _ => false,
    }
}

/// Keep dispatch and lookup lowering on the same inference path: an awaited
/// receiver's collection type comes from its continuation signature.
pub(super) fn receiver_type<'ctx>(
    cg: &CodegenContext<'ctx>,
    env: &CodegenEnv<'ctx>,
    expr: &Expr,
) -> Option<CoreType> {
    infer_expression_core_type(env, expr).or_else(|| {
        let ty = super::statements::inference::infer_core_type_from_expr(cg, env, expr);
        matches!(ty, CoreType::Array(_) | CoreType::String).then_some(ty)
    })
}

pub fn infer_expression_core_type(env: &CodegenEnv<'_>, expr: &Expr) -> Option<CoreType> {
    match *expr {
        Expr::Parenthesized { ref expr, .. } | Expr::Propagate { call: ref expr, .. } => {
            infer_expression_core_type(env, expr)
        }
        Expr::Call { ref callee, .. } => {
            let Expr::Identifier { ref name, .. } = **callee else {
                return None;
            };
            let native = env.imported_functions.get(name)?;
            crate::standard_helpers::lookup_native(native).map(|helper| helper.result.core())
        }
        Expr::Identifier { ref name, .. } => env
            .variables
            .get(name.as_str())
            .map(|binding| binding.core_type.clone())
            .or_else(|| {
                env.value_accessors
                    .get(name.as_str())
                    .map(|binding| binding.core_type.clone())
            }),
        Expr::Array { ref elements, .. } => elements.first().map_or_else(
            || Some(CoreType::Array(Box::new(CoreType::Int64))),
            |first| {
                infer_expression_core_type(env, first)
                    .map(|element| CoreType::Array(Box::new(element)))
            },
        ),
        Expr::RecordUpdate { ref receiver, .. } => {
            infer_expression_core_type(env, receiver.as_ref())
        }
        Expr::Index { ref object, .. } => match infer_expression_core_type(env, object.as_ref()) {
            Some(CoreType::Array(element_type)) => Some(element_type.as_ref().clone()),
            Some(CoreType::String) => Some(CoreType::String),
            _ => None,
        },
        Expr::Member {
            ref object,
            ref member,
            ..
        } => match infer_expression_core_type(env, object.as_ref()) {
            Some(CoreType::Array(_) | CoreType::String) if member == "length" => {
                Some(CoreType::Int64)
            }
            Some(CoreType::Array(element_type)) => Some(element_type.as_ref().clone()),
            Some(CoreType::Generic { name, .. }) => {
                env.adt_field_layout(name.as_str())
                    .and_then(|field_layout| {
                        field_layout.iter().find_map(|(field_name, field_type)| {
                            (field_name == member).then(|| field_type.clone())
                        })
                    })
            }
            _ => None,
        },
        _ => None,
    }
}

/// Derive the literal element type from the optional expected array type.
fn array_literal_element_core_type(expected_type: Option<&CoreType>) -> &CoreType {
    expected_type.map_or(&CoreType::Int64, |core_type| match *core_type {
        CoreType::Array(ref element) => element.as_ref(),
        _ => &CoreType::Int64,
    })
}

/// Lower an array literal with an optional last-use allocation to consume.
pub(crate) fn codegen_array_literal_reusing<'context>(
    codegen_context: &CodegenContext<'context>,
    env: &mut CodegenEnv<'context>,
    elements: &[Expr],
    expected_type: Option<&CoreType>,
    reuse_slot: Option<&[PointerValue<'context>]>,
) -> Result<BasicValueEnum<'context>, CodegenError> {
    let element_core = array_literal_element_core_type(expected_type);
    let count = u32::try_from(elements.len()).map_err(|conversion_error| {
        CodegenError::new(format!("array literal is too large: {conversion_error}"))
    })?;
    // Finish the fallible part while the old slot is unchanged. If an element
    // exits, prior element references are cleaned up like ordinary locals.
    env.enter_operand_scope();
    let mut values = Vec::with_capacity(elements.len());
    for element in elements {
        let value = codegen_expression(codegen_context, env, element, Some(element_core))?;
        let borrowed = crate::codegen::binding_store::value_expr_is_borrowed(env, element);
        crate::codegen::binding_store::hold_managed_initializer(
            codegen_context,
            env,
            element_core,
            value,
            borrowed,
        )?;
        values.push(value);
    }
    let count_value = codegen_context
        .context
        .i64_type()
        .const_int(u64::from(count), false);
    let old_array = reuse_slot
        .map(|slot| {
            let previous =
                crate::codegen::reuse::take_donor(codegen_context, slot, false, Some(count_value))?;
            cast_array_payload_to_i8_ptr(codegen_context, env, previous, "array.reuse")
        })
        .transpose()?;
    let (array_value, data_ptr) = allocate_array_payload_with_reuse(
        codegen_context,
        env,
        element_core,
        count_value,
        count_value,
        "array.literal",
        old_array,
    )?;

    for (index, value) in values.into_iter().enumerate() {
        let idx = u64::try_from(index).map_err(|conversion_error| {
            CodegenError::new(format!("array index conversion failed: {conversion_error}"))
        })?;
        let index_value = codegen_context.context.i64_type().const_int(idx, false);
        let ptr = build_array_element_ptr(codegen_context, env, data_ptr, index_value)?;
        let owned = crate::codegen::binding_store::aggregate_transfer(
            codegen_context,
            element_core,
            value,
        )?;
        let _store_instruction = codegen_context.builder.build_store(ptr, owned)?;
    }
    env.finish_construction(codegen_context)?;
    Ok(array_value.as_basic_value_enum())
}

pub(crate) fn allocate_array_payload_or_null<'context>(
    codegen_context: &CodegenContext<'context>,
    env: &mut CodegenEnv<'context>,
    element_core_type: &CoreType,
    length: IntValue<'context>,
    capacity: IntValue<'context>,
    name_prefix: &str,
) -> Result<PointerValue<'context>, CodegenError> {
    allocate_array_or_reuse(
        codegen_context,
        env,
        element_core_type,
        length,
        capacity,
        name_prefix,
        None,
    )
}

fn allocate_array_or_reuse<'context>(
    codegen_context: &CodegenContext<'context>,
    env: &mut CodegenEnv<'context>,
    element_core_type: &CoreType,
    length: IntValue<'context>,
    capacity: IntValue<'context>,
    name_prefix: &str,
    old_array: Option<PointerValue<'context>>,
) -> Result<PointerValue<'context>, CodegenError> {
    let (element_size, element_align) = array_element_layout(codegen_context, element_core_type)?;
    let alloc_fn = declare_or_get_opal_array_alloc(codegen_context, old_array.is_some());
    let drop_children_fn = array_drop_children_fn_ptr(codegen_context, element_core_type)?;
    let mut arguments = Vec::with_capacity(6);
    arguments.extend(old_array.map(BasicMetadataValueEnum::from));
    arguments.extend::<[BasicMetadataValueEnum<'context>; 5]>([
        element_size.into(),
        element_align.into(),
        size_t_value(codegen_context, env, length, name_prefix)?.into(),
        size_t_value(codegen_context, env, capacity, name_prefix)?.into(),
        drop_children_fn.into(),
    ]);
    let call = codegen_context.builder.build_call(
        alloc_fn,
        &arguments,
        &env.next_name(format!("{name_prefix}.alloc").as_str()),
    )?;
    let payload = call
        .try_as_basic_value()
        .basic()
        .ok_or_else(|| CodegenError::new(String::from("opal_array_alloc returned no value")))?
        .into_pointer_value();
    if !drop_children_fn.is_null() {
        RcEmitter::new(&codegen_context.builder, &codegen_context.module).mark_visitor(payload)?;
    }
    Ok(payload)
}

pub(crate) fn allocate_array_payload<'context>(
    codegen_context: &CodegenContext<'context>,
    env: &mut CodegenEnv<'context>,
    element_core_type: &CoreType,
    length: IntValue<'context>,
    capacity: IntValue<'context>,
    name_prefix: &str,
) -> Result<(PointerValue<'context>, PointerValue<'context>), CodegenError> {
    allocate_array_payload_with_reuse(
        codegen_context,
        env,
        element_core_type,
        length,
        capacity,
        name_prefix,
        None,
    )
}

fn allocate_array_payload_with_reuse<'context>(
    codegen_context: &CodegenContext<'context>,
    env: &mut CodegenEnv<'context>,
    element_core_type: &CoreType,
    length: IntValue<'context>,
    capacity: IntValue<'context>,
    name_prefix: &str,
    old_array: Option<PointerValue<'context>>,
) -> Result<(PointerValue<'context>, PointerValue<'context>), CodegenError> {
    let array_value = allocate_array_or_reuse(
        codegen_context,
        env,
        element_core_type,
        length,
        capacity,
        name_prefix,
        old_array,
    )?;
    trap_on_null_array_allocation(codegen_context, env, array_value, name_prefix)?;
    let data_ptr = load_array_data_ptr_for_element_type(
        codegen_context,
        env,
        array_value,
        element_core_type,
        name_prefix,
    )?;
    Ok((array_value, data_ptr))
}

pub(crate) fn materialize_runtime_array_from_raw_elements<'context>(
    codegen_context: &CodegenContext<'context>,
    env: &mut CodegenEnv<'context>,
    raw_elements_ptr: PointerValue<'context>,
    length: IntValue<'context>,
    element_core_type: &CoreType,
    name_prefix: &str,
) -> Result<PointerValue<'context>, CodegenError> {
    materialize_runtime_array_from_raw_elements_with_mode(
        codegen_context,
        env,
        raw_elements_ptr,
        length,
        element_core_type,
        name_prefix,
        true,
    )
}

pub(crate) fn materialize_owned_runtime_array_from_raw_elements<'context>(
    codegen_context: &CodegenContext<'context>,
    env: &mut CodegenEnv<'context>,
    raw_elements_ptr: PointerValue<'context>,
    length: IntValue<'context>,
    element_core_type: &CoreType,
    name_prefix: &str,
) -> Result<PointerValue<'context>, CodegenError> {
    materialize_runtime_array_from_raw_elements_with_mode(
        codegen_context,
        env,
        raw_elements_ptr,
        length,
        element_core_type,
        name_prefix,
        false,
    )
}

fn materialize_runtime_array_from_raw_elements_with_mode<'context>(
    codegen_context: &CodegenContext<'context>,
    env: &mut CodegenEnv<'context>,
    raw_elements_ptr: PointerValue<'context>,
    length: IntValue<'context>,
    element_core_type: &CoreType,
    name_prefix: &str,
    retain_elements: bool,
) -> Result<PointerValue<'context>, CodegenError> {
    let source_data_ptr = codegen_context.builder.build_pointer_cast(
        raw_elements_ptr,
        core_type_to_llvm(codegen_context.context, element_core_type)
            .ptr_type(AddressSpace::default()),
        &env.next_name(format!("{name_prefix}.source.cast").as_str()),
    )?;
    let (runtime_array_payload, runtime_data_ptr) = allocate_array_payload(
        codegen_context,
        env,
        element_core_type,
        length,
        length,
        name_prefix,
    )?;

    let i64_type = codegen_context.context.i64_type();
    let index_alloca = codegen_context.builder.build_alloca(
        i64_type,
        &env.next_name(format!("{name_prefix}.copy.i").as_str()),
    )?;
    codegen_context
        .builder
        .build_store(index_alloca, i64_type.const_zero())?;

    let current_fn = current_function(codegen_context)?;
    let loop_block = codegen_context.context.append_basic_block(
        current_fn,
        &env.next_name(format!("{name_prefix}.copy.loop").as_str()),
    );
    let body_block = codegen_context.context.append_basic_block(
        current_fn,
        &env.next_name(format!("{name_prefix}.copy.body").as_str()),
    );
    let done_block = codegen_context.context.append_basic_block(
        current_fn,
        &env.next_name(format!("{name_prefix}.copy.done").as_str()),
    );
    codegen_context
        .builder
        .build_unconditional_branch(loop_block)?;

    codegen_context.builder.position_at_end(loop_block);
    let index_value = codegen_context
        .builder
        .build_load(
            index_alloca,
            &env.next_name(format!("{name_prefix}.copy.i.load").as_str()),
        )?
        .into_int_value();
    let has_next = codegen_context.builder.build_int_compare(
        IntPredicate::ULT,
        index_value,
        length,
        &env.next_name(format!("{name_prefix}.copy.has_next").as_str()),
    )?;
    codegen_context
        .builder
        .build_conditional_branch(has_next, body_block, done_block)?;

    codegen_context.builder.position_at_end(body_block);
    let source_slot = build_array_element_ptr(codegen_context, env, source_data_ptr, index_value)?;
    let source_value = codegen_context.builder.build_load(
        source_slot,
        &env.next_name(format!("{name_prefix}.copy.src").as_str()),
    )?;
    let destination_slot =
        build_array_element_ptr(codegen_context, env, runtime_data_ptr, index_value)?;
    let owned_text = *element_core_type == CoreType::String
        || crate::codegen::native_path_values::is_path(element_core_type);
    let stored_value = if retain_elements {
        retain_rc_value_if_needed(codegen_context, element_core_type, source_value)?;
        source_value
    } else if owned_text {
        emit_string_adopt(
            codegen_context,
            source_value,
            &env.next_name(format!("{name_prefix}.copy.adopt").as_str()),
        )?
    } else {
        source_value
    };
    let owned = crate::codegen::binding_store::aggregate_transfer(
        codegen_context,
        element_core_type,
        stored_value,
    )?;
    codegen_context
        .builder
        .build_store(destination_slot, owned)?;

    let next_index = codegen_context.builder.build_int_add(
        index_value,
        i64_type.const_int(1, false),
        &env.next_name(format!("{name_prefix}.copy.next").as_str()),
    )?;
    codegen_context
        .builder
        .build_store(index_alloca, next_index)?;
    codegen_context
        .builder
        .build_unconditional_branch(loop_block)?;

    codegen_context.builder.position_at_end(done_block);
    if !retain_elements && owned_text {
        free_owned_raw_string_array(codegen_context, env, raw_elements_ptr, name_prefix)?;
    }
    Ok(runtime_array_payload)
}

pub(crate) fn load_array_payload_ptr_from_binding<'context>(
    codegen_context: &CodegenContext<'context>,
    env: &mut CodegenEnv<'context>,
    binding_name: &str,
    binding: crate::codegen::expressions::VariableBinding<'context>,
) -> Result<PointerValue<'context>, CodegenError> {
    let loaded = codegen_context.builder.build_load(
        binding.alloca,
        &env.next_name(format!("{binding_name}.array.load").as_str()),
    )?;
    if !loaded.is_pointer_value() {
        return Err(CodegenError::new(format!(
            "array binding '{binding_name}' did not lower to a pointer value"
        )));
    }
    cast_array_payload_to_i8_ptr(
        codegen_context,
        env,
        loaded.into_pointer_value(),
        binding_name,
    )
}

pub(crate) fn load_array_length_from_value<'context>(
    codegen_context: &CodegenContext<'context>,
    env: &mut CodegenEnv<'context>,
    array_value: PointerValue<'context>,
    name_prefix: &str,
) -> Result<IntValue<'context>, CodegenError> {
    let len_fn = declare_or_get_opal_array_len(codegen_context);
    let array_payload =
        cast_array_payload_to_i8_ptr(codegen_context, env, array_value, name_prefix)?;
    let call = codegen_context.builder.build_call(
        len_fn,
        &[array_payload.into()],
        &env.next_name(format!("{name_prefix}.len").as_str()),
    )?;
    Ok(call
        .try_as_basic_value()
        .basic()
        .ok_or_else(|| CodegenError::new(String::from("opal_array_len returned no value")))?
        .into_int_value())
}

pub(crate) fn load_array_capacity_from_value<'context>(
    codegen_context: &CodegenContext<'context>,
    env: &mut CodegenEnv<'context>,
    array_value: PointerValue<'context>,
    name_prefix: &str,
) -> Result<IntValue<'context>, CodegenError> {
    let cap_fn = declare_or_get_opal_array_cap(codegen_context);
    let array_payload =
        cast_array_payload_to_i8_ptr(codegen_context, env, array_value, name_prefix)?;
    let call = codegen_context.builder.build_call(
        cap_fn,
        &[array_payload.into()],
        &env.next_name(format!("{name_prefix}.cap").as_str()),
    )?;
    Ok(call
        .try_as_basic_value()
        .basic()
        .ok_or_else(|| CodegenError::new(String::from("opal_array_cap returned no value")))?
        .into_int_value())
}

pub(crate) fn load_array_data_ptr_for_element_type<'context>(
    codegen_context: &CodegenContext<'context>,
    env: &mut CodegenEnv<'context>,
    array_value: PointerValue<'context>,
    element_core_type: &CoreType,
    name_prefix: &str,
) -> Result<PointerValue<'context>, CodegenError> {
    let data_fn = declare_or_get_opal_array_data(codegen_context);
    let (_, element_align) = array_element_layout(codegen_context, element_core_type)?;
    let array_payload =
        cast_array_payload_to_i8_ptr(codegen_context, env, array_value, name_prefix)?;
    let call = codegen_context.builder.build_call(
        data_fn,
        &[array_payload.into(), element_align.into()],
        &env.next_name(format!("{name_prefix}.data").as_str()),
    )?;
    let raw_data_ptr = call
        .try_as_basic_value()
        .basic()
        .ok_or_else(|| CodegenError::new(String::from("opal_array_data returned no value")))?
        .into_pointer_value();
    Ok(codegen_context.builder.build_pointer_cast(
        raw_data_ptr,
        core_type_to_llvm(codegen_context.context, element_core_type)
            .ptr_type(AddressSpace::default()),
        &env.next_name(format!("{name_prefix}.typed.data").as_str()),
    )?)
}

fn declare_or_get_opal_array_alloc<'context>(
    codegen_context: &CodegenContext<'context>,
    reuse: bool,
) -> FunctionValue<'context> {
    let name = if reuse {
        "opal_array_alloc_reusing"
    } else {
        "opal_array_alloc"
    };
    let module = &codegen_context.module;
    if let Some(function) = module.get_function(name) {
        return function;
    }
    let i64_type = codegen_context.context.i64_type();
    let i8_ptr_type = codegen_context
        .context
        .i8_type()
        .ptr_type(AddressSpace::default());
    let mut parameters = Vec::with_capacity(6);
    if reuse {
        parameters.push(i8_ptr_type.into());
    }
    parameters.extend::<[BasicMetadataTypeEnum<'context>; 5]>([
        i64_type.into(),
        i64_type.into(),
        i64_type.into(),
        i64_type.into(),
        i8_ptr_type.into(),
    ]);
    let function_type = i8_ptr_type.fn_type(&parameters, false);
    module.add_function(name, function_type, None)
}

fn declare_or_get_opal_array_len<'context>(
    codegen_context: &CodegenContext<'context>,
) -> FunctionValue<'context> {
    let module = &codegen_context.module;
    if let Some(function) = module.get_function("opal_array_len") {
        return function;
    }
    let i64_type = codegen_context.context.i64_type();
    let i8_ptr_type = codegen_context
        .context
        .i8_type()
        .ptr_type(AddressSpace::default());
    let function_type = i64_type.fn_type(&[i8_ptr_type.into()], false);
    module.add_function("opal_array_len", function_type, None)
}

fn declare_or_get_opal_array_cap<'context>(
    codegen_context: &CodegenContext<'context>,
) -> FunctionValue<'context> {
    let module = &codegen_context.module;
    if let Some(function) = module.get_function("opal_array_cap") {
        return function;
    }
    let i64_type = codegen_context.context.i64_type();
    let i8_ptr_type = codegen_context
        .context
        .i8_type()
        .ptr_type(AddressSpace::default());
    let function_type = i64_type.fn_type(&[i8_ptr_type.into()], false);
    module.add_function("opal_array_cap", function_type, None)
}

fn declare_or_get_opal_array_data<'context>(
    codegen_context: &CodegenContext<'context>,
) -> FunctionValue<'context> {
    let module = &codegen_context.module;
    if let Some(function) = module.get_function("opal_array_data") {
        return function;
    }
    let i64_type = codegen_context.context.i64_type();
    let i8_ptr_type = codegen_context
        .context
        .i8_type()
        .ptr_type(AddressSpace::default());
    let function_type = i8_ptr_type.fn_type(&[i8_ptr_type.into(), i64_type.into()], false);
    module.add_function("opal_array_data", function_type, None)
}

fn array_drop_children_fn_ptr<'context>(
    codegen_context: &CodegenContext<'context>,
    element_core_type: &CoreType,
) -> Result<PointerValue<'context>, CodegenError> {
    let i8_ptr_type = codegen_context
        .context
        .i8_type()
        .ptr_type(AddressSpace::default());
    if super::binding_store::uses_string_registry(element_core_type) {
        let callback = declare_or_get_string_array_drop_children_fn(codegen_context)?;
        return Ok(callback
            .as_global_value()
            .as_pointer_value()
            .const_cast(i8_ptr_type));
    }
    if !requires_rc_runtime_hooks(codegen_context, element_core_type) {
        return Ok(i8_ptr_type.const_null());
    }

    let callback = declare_or_get_array_drop_children_fn(codegen_context, element_core_type)?;
    Ok(callback
        .as_global_value()
        .as_pointer_value()
        .const_cast(i8_ptr_type))
}

/// Declare the work-list helper appropriate to a child pointer's representation.
pub(crate) fn declare_or_get_drop_child<'context>(
    codegen_context: &CodegenContext<'context>,
    string_child: bool,
) -> FunctionValue<'context> {
    let symbol = if string_child {
        "opal_string_drop_child"
    } else {
        "opal_rc_drop_child"
    };
    let module = &codegen_context.module;
    if let Some(function) = module.get_function(symbol) {
        return function;
    }

    let context = codegen_context.context;
    let i8_ptr_type = context.i8_type().ptr_type(AddressSpace::default());
    let i8_ptr_ptr_type = i8_ptr_type.ptr_type(AddressSpace::default());
    let i8_ptr_ptr_ptr_type = i8_ptr_ptr_type.ptr_type(AddressSpace::default());
    let size_t_ptr_type = context.i64_type().ptr_type(AddressSpace::default());
    let function_type = context.void_type().fn_type(
        &[
            i8_ptr_type.into(),
            i8_ptr_ptr_ptr_type.into(),
            size_t_ptr_type.into(),
            size_t_ptr_type.into(),
        ],
        false,
    );
    module.add_function(symbol, function_type, None)
}

pub(crate) fn array_element_layout<'context>(
    codegen_context: &CodegenContext<'context>,
    element_core_type: &CoreType,
) -> Result<(IntValue<'context>, IntValue<'context>), CodegenError> {
    let element_type = core_type_to_llvm(codegen_context.context, element_core_type);
    let element_size = element_type
        .size_of()
        .ok_or_else(|| CodegenError::new(String::from("array element type has no size")))?;
    let element_size_i64 = if element_size.get_type().get_bit_width() == 64 {
        element_size
    } else {
        codegen_context.builder.build_int_z_extend(
            element_size,
            codegen_context.context.i64_type(),
            "array.elem_size.i64",
        )?
    };
    // A struct's stride can exceed its ABI alignment (e.g. three pointers).
    let align = element_type.get_alignment();
    let align = codegen_context.builder.build_int_z_extend_or_bit_cast(
        align,
        codegen_context.context.i64_type(),
        "array.elem_align.i64",
    )?;
    Ok((element_size_i64, align))
}

pub(crate) fn cast_array_payload_to_i8_ptr<'context>(
    codegen_context: &CodegenContext<'context>,
    env: &mut CodegenEnv<'context>,
    array_value: PointerValue<'context>,
    name_prefix: &str,
) -> Result<PointerValue<'context>, CodegenError> {
    Ok(codegen_context.builder.build_pointer_cast(
        array_value,
        codegen_context
            .context
            .i8_type()
            .ptr_type(AddressSpace::default()),
        &env.next_name(format!("{name_prefix}.payload.cast").as_str()),
    )?)
}

fn size_t_value<'context>(
    codegen_context: &CodegenContext<'context>,
    env: &mut CodegenEnv<'context>,
    value: IntValue<'context>,
    name_prefix: &str,
) -> Result<IntValue<'context>, CodegenError> {
    if value.get_type().get_bit_width() == 64 {
        return Ok(value);
    }
    Ok(codegen_context.builder.build_int_z_extend(
        value,
        codegen_context.context.i64_type(),
        &env.next_name(format!("{name_prefix}.size_t").as_str()),
    )?)
}

pub(crate) fn build_array_element_ptr<'context>(
    codegen_context: &CodegenContext<'context>,
    env: &mut CodegenEnv<'context>,
    data_ptr: PointerValue<'context>,
    index_value: IntValue<'context>,
) -> Result<PointerValue<'context>, CodegenError> {
    unsafe {
        codegen_context
            .builder
            .build_in_bounds_gep(data_ptr, &[index_value], &env.next_name("array.load.ptr"))
            .map_err(Into::into)
    }
}

fn resolve_array_access_base_and_length<'context>(
    codegen_context: &CodegenContext<'context>,
    env: &mut CodegenEnv<'context>,
    object: &Expr,
    element_core_type: &CoreType,
) -> Result<(PointerValue<'context>, IntValue<'context>), CodegenError> {
    // Pin the payload (not the interior data pointer) until the selected
    // element has its own share. Index evaluation may rebind the receiver.
    env.enter_operand_scope();
    let ty = CoreType::Array(Box::new(element_core_type.clone()));
    let array_value =
        lower_read_receiver(codegen_context, env, object, Some(&ty))?.into_pointer_value();
    let array_length =
        load_array_length_from_value(codegen_context, env, array_value, "array.access")?;
    let base_ptr = load_array_data_ptr_for_element_type(
        codegen_context,
        env,
        array_value,
        element_core_type,
        "array.access",
    )?;
    Ok((base_ptr, array_length))
}

fn trap_on_null_array_allocation<'context>(
    codegen_context: &CodegenContext<'context>,
    env: &mut CodegenEnv<'context>,
    array_value: PointerValue<'context>,
    name_prefix: &str,
) -> Result<(), CodegenError> {
    let is_null = codegen_context.builder.build_is_null(
        array_value,
        &env.next_name(format!("{name_prefix}.alloc.is_null").as_str()),
    )?;
    let current_fn = current_function(codegen_context)?;
    let trap_block = codegen_context.context.append_basic_block(
        current_fn,
        &env.next_name(format!("{name_prefix}.alloc.trap").as_str()),
    );
    let cont_block = codegen_context.context.append_basic_block(
        current_fn,
        &env.next_name(format!("{name_prefix}.alloc.cont").as_str()),
    );
    codegen_context
        .builder
        .build_conditional_branch(is_null, trap_block, cont_block)?;

    codegen_context.builder.position_at_end(trap_block);
    let runtime_fn = crate::codegen::functions_stdlib::declare_stdlib_function(
        codegen_context,
        "opal_runtime_error",
    )
    .ok_or_else(|| CodegenError::new(String::from("opal_runtime_error declaration missing")))?;
    let msg = codegen_context
        .builder
        .build_global_string_ptr(
            format!("{name_prefix} array allocation failed").as_str(),
            &env.next_name(format!("{name_prefix}.alloc.msg").as_str()),
        )?
        .as_pointer_value();
    let _: inkwell::values::CallSiteValue = codegen_context.builder.build_call(
        runtime_fn,
        &[msg.into()],
        &env.next_name(format!("{name_prefix}.alloc.call").as_str()),
    )?;
    let _: inkwell::values::InstructionValue = codegen_context.builder.build_unreachable()?;

    codegen_context.builder.position_at_end(cont_block);
    Ok(())
}

fn clone_array_elements_into_payload<'context>(
    codegen_context: &CodegenContext<'context>,
    env: &mut CodegenEnv<'context>,
    element_core_type: &CoreType,
    source_ptr: PointerValue<'context>,
    destination_ptr: PointerValue<'context>,
    length: IntValue<'context>,
    name_prefix: &str,
) -> Result<(), CodegenError> {
    let current_fn = current_function(codegen_context)?;
    let loop_block = codegen_context.context.append_basic_block(
        current_fn,
        &env.next_name(format!("{name_prefix}.copy.loop").as_str()),
    );
    let body_block = codegen_context.context.append_basic_block(
        current_fn,
        &env.next_name(format!("{name_prefix}.copy.body").as_str()),
    );
    let exit_block = codegen_context.context.append_basic_block(
        current_fn,
        &env.next_name(format!("{name_prefix}.copy.exit").as_str()),
    );

    let index_alloca = codegen_context.builder.build_alloca(
        codegen_context.context.i64_type(),
        &env.next_name(format!("{name_prefix}.copy.index").as_str()),
    )?;
    codegen_context.builder.build_store(
        index_alloca,
        codegen_context.context.i64_type().const_zero(),
    )?;
    codegen_context
        .builder
        .build_unconditional_branch(loop_block)?;

    codegen_context.builder.position_at_end(loop_block);
    let index_value = codegen_context
        .builder
        .build_load(
            index_alloca,
            &env.next_name(format!("{name_prefix}.copy.index.load").as_str()),
        )?
        .into_int_value();
    let should_continue = codegen_context.builder.build_int_compare(
        IntPredicate::ULT,
        index_value,
        length,
        &env.next_name(format!("{name_prefix}.copy.cond").as_str()),
    )?;
    codegen_context
        .builder
        .build_conditional_branch(should_continue, body_block, exit_block)?;

    codegen_context.builder.position_at_end(body_block);
    let source_slot = build_array_element_ptr(codegen_context, env, source_ptr, index_value)?;
    let destination_slot =
        build_array_element_ptr(codegen_context, env, destination_ptr, index_value)?;
    let copied_value = codegen_context.builder.build_load(
        source_slot,
        &env.next_name(format!("{name_prefix}.copy.value").as_str()),
    )?;
    retain_rc_value_if_needed(codegen_context, element_core_type, copied_value)?;
    codegen_context
        .builder
        .build_store(destination_slot, copied_value)?;
    let next_index = codegen_context.builder.build_int_add(
        index_value,
        codegen_context.context.i64_type().const_int(1, false),
        &env.next_name(format!("{name_prefix}.copy.next").as_str()),
    )?;
    codegen_context
        .builder
        .build_store(index_alloca, next_index)?;
    codegen_context
        .builder
        .build_unconditional_branch(loop_block)?;

    codegen_context.builder.position_at_end(exit_block);
    Ok(())
}

fn retain_rc_value_if_needed<'context>(
    codegen_context: &CodegenContext<'context>,
    element_core_type: &CoreType,
    value: BasicValueEnum<'context>,
) -> Result<(), CodegenError> {
    super::binding_store::retain_new_binding_value_if_needed(
        codegen_context,
        element_core_type,
        value,
    )
}

fn release_rc_value_if_needed<'context>(
    codegen_context: &CodegenContext<'context>,
    element_core_type: &CoreType,
    value: BasicValueEnum<'context>,
) -> Result<(), CodegenError> {
    super::binding_store::release_binding_value_if_needed(
        codegen_context,
        element_core_type,
        value,
        "array element",
    )
}

fn array_element_heap_class(element_core_type: &CoreType) -> HeapClass {
    match classify_core_type(element_core_type) {
        HeapClass::InlineValue if matches!(element_core_type, CoreType::Generic { .. }) => {
            HeapClass::ReferenceCounted
        }
        heap_class => heap_class,
    }
}

pub(crate) fn is_rc_bearing_element_type(element_core_type: &CoreType) -> bool {
    array_element_heap_class(element_core_type).is_heap_allocated()
}

/// Whether the ordinary payload hooks can operate on this value.
pub(crate) fn requires_rc_runtime_hooks(
    codegen: &CodegenContext<'_>,
    core_type: &CoreType,
) -> bool {
    // String-specific hooks must check for static literals before reading the header.
    *core_type != CoreType::String
        && crate::codegen::binding_store::binding_requires_rc_cleanup(codegen, core_type)
}

#[cfg(test)]
mod tests {
    extern crate alloc;

    use self::alloc::boxed::Box;
    use super::{HeapClass, classify_core_type, is_rc_bearing_element_type};
    use crate::type_system::types::CoreType;

    #[test]
    fn heap_class_array_children_preserves_string_representation_semantics() {
        assert_eq!(
            classify_core_type(&CoreType::String),
            HeapClass::ReferenceCounted
        );
        assert!(is_rc_bearing_element_type(&CoreType::String));
        assert!(is_rc_bearing_element_type(&CoreType::Array(Box::new(
            CoreType::String
        ))));
    }
}

fn emit_array_bounds_check<'context>(
    codegen_context: &CodegenContext<'context>,
    env: &mut CodegenEnv<'context>,
    index_value: IntValue<'context>,
    length_value: IntValue<'context>,
) -> Result<(), CodegenError> {
    let is_out_of_bounds = codegen_context.builder.build_int_compare(
        IntPredicate::UGE,
        index_value,
        length_value,
        &env.next_name("array.bounds.check"),
    )?;
    let current_fn = current_function(codegen_context)?;
    let trap_block = codegen_context
        .context
        .append_basic_block(current_fn, &env.next_name("array.trap"));
    let cont_block = codegen_context
        .context
        .append_basic_block(current_fn, &env.next_name("array.cont"));
    let _branch = codegen_context.builder.build_conditional_branch(
        is_out_of_bounds,
        trap_block,
        cont_block,
    )?;

    codegen_context.builder.position_at_end(trap_block);
    emit_bounds_error_trap(
        codegen_context,
        env,
        index_value,
        length_value,
        "array.bounds.index.i64",
        "array.bounds.length.i64",
        "array.trap.call",
    )?;

    codegen_context.builder.position_at_end(cont_block);
    Ok(())
}

fn emit_string_bounds_check<'context>(
    codegen_context: &CodegenContext<'context>,
    env: &mut CodegenEnv<'context>,
    index_value: IntValue<'context>,
    length_value: IntValue<'context>,
    access_span: Span,
) -> Result<(), CodegenError> {
    let zero = index_value.get_type().const_zero();
    let is_negative = codegen_context.builder.build_int_compare(
        IntPredicate::SLT,
        index_value,
        zero,
        &env.next_name("string.bounds.negative"),
    )?;
    let current_fn = current_function(codegen_context)?;
    let negative_block = codegen_context
        .context
        .append_basic_block(current_fn, &env.next_name("string.negative.trap"));
    let bounds_check_block = codegen_context
        .context
        .append_basic_block(current_fn, &env.next_name("string.bounds.check"));
    let _negative_branch = codegen_context.builder.build_conditional_branch(
        is_negative,
        negative_block,
        bounds_check_block,
    )?;

    codegen_context.builder.position_at_end(negative_block);
    record_string_bounds_span(codegen_context, env, access_span)?;
    emit_bounds_error_trap(
        codegen_context,
        env,
        codegen_context.context.i64_type().const_zero(),
        length_value,
        "string.bounds.negative.index.i64",
        "string.bounds.length.i64",
        "string.negative.trap.call",
    )?;

    codegen_context.builder.position_at_end(bounds_check_block);
    let is_out_of_bounds = codegen_context.builder.build_int_compare(
        IntPredicate::SGE,
        index_value,
        length_value,
        &env.next_name("string.bounds.oob"),
    )?;
    let oob_block = codegen_context
        .context
        .append_basic_block(current_fn, &env.next_name("string.oob.trap"));
    let cont_block = codegen_context
        .context
        .append_basic_block(current_fn, &env.next_name("string.cont"));
    let _bounds_branch = codegen_context.builder.build_conditional_branch(
        is_out_of_bounds,
        oob_block,
        cont_block,
    )?;

    codegen_context.builder.position_at_end(oob_block);
    record_string_bounds_span(codegen_context, env, access_span)?;
    emit_bounds_error_trap(
        codegen_context,
        env,
        index_value,
        length_value,
        "string.bounds.index.i64",
        "string.bounds.length.i64",
        "string.oob.trap.call",
    )?;

    codegen_context.builder.position_at_end(cont_block);
    Ok(())
}

fn record_string_bounds_span<'context>(
    codegen_context: &CodegenContext<'context>,
    env: &mut CodegenEnv<'context>,
    access_span: Span,
) -> Result<(), CodegenError> {
    let span_start = u64::try_from(access_span.start.offset).map_err(|conversion_error| {
        CodegenError::with_span(
            format!(
                "string index span start offset exceeds runtime metadata width: {conversion_error}"
            ),
            crate::error::LexError::span_from_span(access_span),
        )
    })?;
    let span_len = u64::try_from(access_span.len()).map_err(|conversion_error| {
        CodegenError::with_span(
            format!("string index span length exceeds runtime metadata width: {conversion_error}"),
            crate::error::LexError::span_from_span(access_span),
        )
    })?;
    let start_global =
        declare_or_get_runtime_span_global(codegen_context, "opal_runtime_string_index_span_start");
    let len_global =
        declare_or_get_runtime_span_global(codegen_context, "opal_runtime_string_index_span_len");
    let source_path_global = declare_or_get_runtime_string_global(
        codegen_context,
        "opal_runtime_string_index_source_path",
    );
    let source_text_global = declare_or_get_runtime_string_global(
        codegen_context,
        "opal_runtime_string_index_source_text",
    );
    let start_value = codegen_context
        .context
        .i64_type()
        .const_int(span_start, false);
    let len_value = codegen_context
        .context
        .i64_type()
        .const_int(span_len, false);
    let source_path_name = env.next_name("string.index.source.path");
    let source_text_name = env.next_name("string.index.source.text");
    let source_path = env.current_source_path.clone();
    let source_text = env.current_source_text.clone();
    let source_path_value = codegen_context
        .builder
        .build_global_string_ptr(source_path.as_str(), source_path_name.as_str())?
        .as_pointer_value();
    let source_text_value = codegen_context
        .builder
        .build_global_string_ptr(source_text.as_str(), source_text_name.as_str())?
        .as_pointer_value();
    let _start_store = codegen_context
        .builder
        .build_store(start_global.as_pointer_value(), start_value)?;
    let _len_store = codegen_context
        .builder
        .build_store(len_global.as_pointer_value(), len_value)?;
    let _source_path_store = codegen_context
        .builder
        .build_store(source_path_global.as_pointer_value(), source_path_value)?;
    let _source_text_store = codegen_context
        .builder
        .build_store(source_text_global.as_pointer_value(), source_text_value)?;
    Ok(())
}

fn declare_or_get_runtime_span_global<'context>(
    codegen_context: &CodegenContext<'context>,
    name: &str,
) -> inkwell::values::GlobalValue<'context> {
    codegen_context.module.get_global(name).unwrap_or_else(|| {
        let global =
            codegen_context
                .module
                .add_global(codegen_context.context.i64_type(), None, name);
        global.set_linkage(Linkage::External);
        global
    })
}

fn declare_or_get_runtime_string_global<'context>(
    codegen_context: &CodegenContext<'context>,
    name: &str,
) -> inkwell::values::GlobalValue<'context> {
    codegen_context.module.get_global(name).unwrap_or_else(|| {
        let global = codegen_context.module.add_global(
            codegen_context
                .context
                .i8_type()
                .ptr_type(AddressSpace::default()),
            None,
            name,
        );
        global.set_linkage(Linkage::External);
        global
    })
}

fn emit_bounds_error_trap<'context>(
    codegen_context: &CodegenContext<'context>,
    env: &mut CodegenEnv<'context>,
    index_value: IntValue<'context>,
    length_value: IntValue<'context>,
    index_name: &str,
    length_name: &str,
    call_name: &str,
) -> Result<(), CodegenError> {
    let runtime_fn = crate::codegen::functions_stdlib::declare_stdlib_function(
        codegen_context,
        "opal_array_bounds_error",
    )
    .ok_or_else(|| {
        CodegenError::new(String::from("opal_array_bounds_error declaration missing"))
    })?;
    let index_arg = if index_value.get_type().get_bit_width() == 64 {
        index_value
    } else {
        codegen_context.builder.build_int_z_extend(
            index_value,
            codegen_context.context.i64_type(),
            &env.next_name(index_name),
        )?
    };
    let length_arg = if length_value.get_type().get_bit_width() == 64 {
        length_value
    } else {
        codegen_context.builder.build_int_z_extend(
            length_value,
            codegen_context.context.i64_type(),
            &env.next_name(length_name),
        )?
    };
    let trap_args: [BasicMetadataValueEnum<'context>; 2] = [index_arg.into(), length_arg.into()];
    let _call =
        codegen_context
            .builder
            .build_call(runtime_fn, &trap_args, &env.next_name(call_name))?;
    let _unreachable = codegen_context.builder.build_unreachable()?;
    Ok(())
}
