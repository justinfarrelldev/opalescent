#![allow(
    clippy::all,
    clippy::similar_names,
    clippy::missing_docs_in_private_items,
    reason = "internal codegen implementation module"
)]
extern crate alloc;

use super::super::ast_type_to_core_type_for_signature;
use super::super::functions_call_helpers::{current_function, llvm_basic_type_to_core_type};
use super::super::resolve_callee_function;
use super::helpers::{
    allocate_array_with_capacity, compute_next_array_capacity, copy_existing_array_elements,
    infer_array_callback_return_core_type, infer_map_callback_return_core_type,
    rc_object_is_reuse_eligible, rc_object_is_unique, resolve_array_identifier_binding,
    retain_rc_element_if_needed, set_array_payload_length, store_array_binding,
    store_array_binding_with_mode, trap_on_invalid_array_state, validate_array_operation_metadata,
};
use crate::ast::Expr;
use crate::codegen::binding_store::{
    Ownership, StoreMode, binding_requires_rc_cleanup, hold_managed_initializer,
    hold_managed_value, release_binding_value_if_needed, result_ownership,
};
use crate::codegen::context::CodegenContext;
use crate::codegen::error::CodegenError;
use crate::codegen::expressions::{CodegenEnv, codegen_expression};
use crate::codegen::expressions_array::{
    infer_expression_core_type, load_array_payload_ptr_from_binding,
};
use crate::codegen::rc_emitter::RcEmitter;
use crate::codegen::suspension;
use crate::type_system::types::CoreType;
use alloc::format;
use alloc::string::String;
use inkwell::values::{
    BasicMetadataValueEnum, BasicValue, BasicValueEnum, FunctionValue, PointerValue,
};

/// Instrument inline source callbacks using the same capture lifting as direct invocation.
fn resolve_callback<'ctx>(
    ctx: &CodegenContext<'ctx>,
    env: &mut CodegenEnv<'ctx>,
    expr: &Expr,
) -> Result<(FunctionValue<'ctx>, Vec<String>), CodegenError> {
    if let Expr::Identifier { ref name, .. } = *expr {
        if env.native_double_calls.contains_key(name) && !env.variables.contains_key(name) {
            return Err(CodegenError::new(
                "indirect interception of a doubled source import is unsupported",
            ));
        }
    }
    let captures = if let Expr::Lambda {
        ref captured_variables,
        ..
    } = *expr
    {
        if crate::codegen::native_callable::needs_lifting(ctx) {
            let (function, _, captures) = crate::codegen::native_callable::lift(ctx, env, expr)?;
            return Ok((function, captures));
        }
        captured_variables.clone()
    } else {
        Vec::new()
    };
    Ok((resolve_callee_function(ctx, env, expr, None)?, captures))
}

/// Append the lexical values matching the lifted callback parameter order.
fn append_captures<'ctx>(
    ctx: &CodegenContext<'ctx>,
    env: &CodegenEnv<'ctx>,
    captures: &[String],
    args: &mut Vec<BasicMetadataValueEnum<'ctx>>,
) -> Result<(), CodegenError> {
    for capture in captures {
        let binding = env.variables.get(capture).ok_or_else(|| {
            CodegenError::new(format!(
                "array callback capture '{capture}' not found in scope"
            ))
        })?;
        args.push(ctx.builder.build_load(binding.alloca, capture)?.into());
    }
    Ok(())
}

/// Only the completed prefix is owned here. Never install a callback's
/// placeholder into an array or accumulator on a cancellation path.
fn invoke_callback<'ctx>(
    ctx: &CodegenContext<'ctx>,
    env: &mut CodegenEnv<'ctx>,
    function: FunctionValue<'ctx>,
    callback: &Expr,
    args: &[BasicMetadataValueEnum<'ctx>],
    name: &str,
) -> Result<BasicValueEnum<'ctx>, CodegenError> {
    suspension::loop_checkpoint(ctx, env)?;
    if ctx.native_function_outcome(function).is_some() {
        return super::super::native::lower_native_call(ctx, env, function, args, &[]);
    }
    let result = match (callback.direct_callee(), args) {
        (
            &Expr::Identifier {
                name: ref binding, ..
            },
            &[BasicMetadataValueEnum::PointerValue(text)],
        ) if suspension::scans::standard_count(env, function, binding) => {
            suspension::scans::string_length(ctx, text.into())?
        }
        _ => ctx
            .builder
            .build_call(function, args, &env.next_name(name))?
            .try_as_basic_value()
            .basic()
            .ok_or_else(|| CodegenError::new("array callback must return a value"))?,
    };
    suspension::after_helper(ctx, env)?;
    Ok(result)
}

pub(super) fn is_array_intrinsic_name(name: &str) -> bool {
    matches!(name, "append" | "array_filled" | "reserve" | "clear")
}

pub(super) fn codegen_array_intrinsic_call<'context>(
    codegen_context: &CodegenContext<'context>,
    env: &mut CodegenEnv<'context>,
    intrinsic_name: &str,
    args: &[Expr],
) -> Result<BasicValueEnum<'context>, CodegenError> {
    match intrinsic_name {
        "append" => super::append::lower(codegen_context, env, args, None),
        "array_filled" => codegen_array_filled_call(codegen_context, env, args),
        "reserve" => codegen_array_reserve_call(codegen_context, env, args),
        "clear" => codegen_array_clear_call(codegen_context, env, args),
        _ => Err(CodegenError::new(format!(
            "array intrinsic '{intrinsic_name}' is not implemented"
        ))),
    }
}

pub(super) fn codegen_array_member_call<'context>(
    codegen_context: &CodegenContext<'context>,
    env: &mut CodegenEnv<'context>,
    receiver: &Expr,
    member: &str,
    args: &[Expr],
) -> Result<BasicValueEnum<'context>, CodegenError> {
    match member {
        "push" => codegen_array_push_call(codegen_context, env, receiver, args),
        "pop" => codegen_array_pop_call(codegen_context, env, receiver, args),
        "insert" => super::editing::codegen_array_insert_call(codegen_context, env, receiver, args),
        "remove_at" => {
            super::editing::codegen_array_remove_at_call(codegen_context, env, receiver, args)
        }
        "map" => codegen_array_map_call(codegen_context, env, receiver, args),
        "filter" => codegen_array_filter_call(codegen_context, env, receiver, args),
        "reduce" => codegen_array_reduce_call(codegen_context, env, receiver, args),
        "zip" => crate::codegen::functions_call::array::zip::codegen_array_zip_call(
            codegen_context,
            env,
            receiver,
            args,
        ),
        _ => Err(CodegenError::new(format!(
            "array method '{member}' is not implemented yet"
        ))),
    }
}

#[expect(
    clippy::too_many_lines,
    reason = "array intrinsic lowering keeps loop/control-flow in one place"
)]
fn codegen_array_filled_call<'context>(
    codegen_context: &CodegenContext<'context>,
    env: &mut CodegenEnv<'context>,
    args: &[Expr],
) -> Result<BasicValueEnum<'context>, CodegenError> {
    if args.len() != 2 {
        return Err(CodegenError::new(format!(
            "array_filled expects exactly 2 arguments but received {}",
            args.len()
        )));
    }

    let length_value = codegen_expression(codegen_context, env, &args[0], Some(&CoreType::Int64))?
        .into_int_value();
    let is_negative = codegen_context.builder.build_int_compare(
        inkwell::IntPredicate::SLT,
        length_value,
        codegen_context.context.i64_type().const_zero(),
        &env.next_name("array_filled.length.negative"),
    )?;
    trap_on_invalid_array_state(
        codegen_context,
        env,
        is_negative,
        "array_filled length must be non-negative",
        "array_filled.length",
    )?;

    let element_core_type = infer_array_filled_element_core_type(codegen_context, env, &args[1]);
    let filled_value =
        codegen_expression(codegen_context, env, &args[1], Some(&element_core_type))?;

    let (result_array, result_ptr) = allocate_array_with_capacity(
        codegen_context,
        env,
        "array_filled",
        &element_core_type,
        length_value,
    )?;

    let current_function = current_function(codegen_context)?;
    let owned_seed =
        result_ownership(codegen_context, env, &args[1], &element_core_type) == Ownership::Owned;
    let protected = protect_partial_result(
        codegen_context,
        env,
        "array_filled",
        None,
        result_array,
        &element_core_type,
    )?;
    if protected && owned_seed {
        let _seed = hold_managed_value(
            codegen_context,
            env,
            &element_core_type,
            filled_value,
            false,
        )?;
    }
    let loop_block = codegen_context
        .context
        .append_basic_block(current_function, &env.next_name("array_filled.loop"));
    let body_block = codegen_context
        .context
        .append_basic_block(current_function, &env.next_name("array_filled.body"));
    let exit_block = codegen_context
        .context
        .append_basic_block(current_function, &env.next_name("array_filled.exit"));
    let index_alloca = codegen_context.builder.build_alloca(
        codegen_context.context.i64_type(),
        &env.next_name("array_filled.index"),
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
        .build_load(index_alloca, &env.next_name("array_filled.index.load"))?
        .into_int_value();
    let should_continue = codegen_context.builder.build_int_compare(
        inkwell::IntPredicate::ULT,
        index_value,
        length_value,
        &env.next_name("array_filled.cond"),
    )?;
    codegen_context
        .builder
        .build_conditional_branch(should_continue, body_block, exit_block)?;

    codegen_context.builder.position_at_end(body_block);
    checkpoint_prefix(codegen_context, env, result_array, index_value)?;
    // SAFETY: `index_value < length_value` from the loop condition, so the slot is in bounds.
    let destination_slot = unsafe {
        codegen_context.builder.build_in_bounds_gep(
            result_ptr,
            &[index_value],
            &env.next_name("array_filled.slot"),
        )?
    };
    retain_rc_element_if_needed(
        codegen_context,
        env,
        &element_core_type,
        filled_value,
        "array_filled.value",
    )?;
    let owned = crate::codegen::binding_store::aggregate_transfer(
        codegen_context,
        &element_core_type,
        filled_value,
    )?;
    codegen_context
        .builder
        .build_store(destination_slot, owned)?;
    let next_index = codegen_context.builder.build_int_add(
        index_value,
        codegen_context.context.i64_type().const_int(1, false),
        &env.next_name("array_filled.next"),
    )?;
    codegen_context
        .builder
        .build_store(index_alloca, next_index)?;
    codegen_context
        .builder
        .build_unconditional_branch(loop_block)?;

    codegen_context.builder.position_at_end(exit_block);
    set_array_payload_length(
        codegen_context,
        env,
        result_array,
        length_value,
        "array_filled",
    )?;
    if protected {
        env.finish_construction(codegen_context)?;
    }
    if owned_seed {
        release_binding_value_if_needed(
            codegen_context,
            &element_core_type,
            filled_value,
            "array_filled operand",
        )?;
    }
    Ok(result_array.as_basic_value_enum())
}

#[expect(
    clippy::too_many_lines,
    reason = "reserve lowering needs full unique/shared control-flow branch graph"
)]
fn codegen_array_reserve_call<'context>(
    codegen_context: &CodegenContext<'context>,
    env: &mut CodegenEnv<'context>,
    args: &[Expr],
) -> Result<BasicValueEnum<'context>, CodegenError> {
    if args.len() != 2 {
        return Err(CodegenError::new(format!(
            "reserve expects exactly 2 arguments but received {}",
            args.len()
        )));
    }

    // Reserve operates on the caller's slot. Capacity evaluation may replace it.
    let requested_capacity =
        codegen_expression(codegen_context, env, &args[1], Some(&CoreType::Int64))?
            .into_int_value();
    let (array_name, array_binding, base_ptr, length_value, capacity_value) =
        resolve_array_identifier_binding(codegen_context, env, "reserve", &args[0])?;
    let array_value = load_array_payload_ptr_from_binding(
        codegen_context,
        env,
        array_name.as_str(),
        array_binding.clone(),
    )?;
    let requested_negative = codegen_context.builder.build_int_compare(
        inkwell::IntPredicate::SLT,
        requested_capacity,
        codegen_context.context.i64_type().const_zero(),
        &env.next_name("reserve.capacity.negative"),
    )?;
    trap_on_invalid_array_state(
        codegen_context,
        env,
        requested_negative,
        "reserve capacity must be non-negative",
        "reserve.capacity",
    )?;

    validate_array_operation_metadata(
        codegen_context,
        env,
        "reserve",
        base_ptr,
        length_value,
        capacity_value,
    )?;

    let element_core_type = match array_binding.core_type {
        CoreType::Array(ref element_type) => element_type.as_ref().clone(),
        _ => {
            return Err(CodegenError::new(String::from(
                "reserve expects an array receiver",
            )));
        }
    };

    let requested_greater = codegen_context.builder.build_int_compare(
        inkwell::IntPredicate::UGT,
        requested_capacity,
        capacity_value,
        &env.next_name("reserve.capacity.requested_greater"),
    )?;
    let requested_not_greater = codegen_context.builder.build_not(
        requested_greater,
        &env.next_name("reserve.capacity.requested_not_greater"),
    )?;

    if let &Expr::Identifier { ref name, .. } = &args[0] {
        if array_binding.is_mutable {
            let unique_and_greater = {
                let unique = rc_predicate_is_true(
                    codegen_context,
                    env,
                    rc_object_is_unique(codegen_context, array_value)?,
                    "reserve.unique",
                )?;
                codegen_context.builder.build_and(
                    unique,
                    requested_greater,
                    &env.next_name("reserve.unique_and_greater"),
                )?
            };

            let current_function = current_function(codegen_context)?;
            let noop_block = codegen_context
                .context
                .append_basic_block(current_function, &env.next_name("reserve.noop"));
            let maybe_unique_block = codegen_context
                .context
                .append_basic_block(current_function, &env.next_name("reserve.maybe_unique"));
            let unique_block = codegen_context
                .context
                .append_basic_block(current_function, &env.next_name("reserve.unique"));
            let shared_block = codegen_context
                .context
                .append_basic_block(current_function, &env.next_name("reserve.shared"));
            let cont_block = codegen_context
                .context
                .append_basic_block(current_function, &env.next_name("reserve.cont"));
            let result_alloca = codegen_context
                .builder
                .build_alloca(array_value.get_type(), &env.next_name("reserve.result"))?;

            codegen_context.builder.build_conditional_branch(
                requested_not_greater,
                noop_block,
                maybe_unique_block,
            )?;

            codegen_context.builder.position_at_end(noop_block);
            let emitter = RcEmitter::new(&codegen_context.builder, &codegen_context.module);
            // `reserve` stays semantically noop here, but the returned value must remain an owned
            // result so later bindings can outlive the original receiver safely.
            emitter.emit_inc(array_value)?;
            codegen_context
                .builder
                .build_store(result_alloca, array_value)?;
            codegen_context
                .builder
                .build_unconditional_branch(cont_block)?;

            codegen_context.builder.position_at_end(maybe_unique_block);
            codegen_context.builder.build_conditional_branch(
                unique_and_greater,
                unique_block,
                shared_block,
            )?;

            codegen_context.builder.position_at_end(unique_block);
            let (unique_array, unique_ptr) = allocate_array_with_capacity(
                codegen_context,
                env,
                "reserve",
                &element_core_type,
                requested_capacity,
            )?;
            copy_existing_array_elements(
                codegen_context,
                env,
                &element_core_type,
                base_ptr,
                unique_ptr,
                length_value,
            )?;
            set_array_payload_length(codegen_context, env, unique_array, length_value, "reserve")?;
            store_array_binding(codegen_context, env, name.as_str(), unique_array, "reserve")?;
            codegen_context
                .builder
                .build_store(result_alloca, unique_array)?;
            codegen_context
                .builder
                .build_unconditional_branch(cont_block)?;

            codegen_context.builder.position_at_end(shared_block);
            let (shared_array, shared_ptr) = allocate_array_with_capacity(
                codegen_context,
                env,
                "reserve",
                &element_core_type,
                requested_capacity,
            )?;
            copy_existing_array_elements(
                codegen_context,
                env,
                &element_core_type,
                base_ptr,
                shared_ptr,
                length_value,
            )?;
            set_array_payload_length(codegen_context, env, shared_array, length_value, "reserve")?;
            store_array_binding(codegen_context, env, name.as_str(), shared_array, "reserve")?;
            codegen_context
                .builder
                .build_store(result_alloca, shared_array)?;
            codegen_context
                .builder
                .build_unconditional_branch(cont_block)?;

            codegen_context.builder.position_at_end(cont_block);
            return Ok(codegen_context
                .builder
                .build_load(result_alloca, &env.next_name("reserve.result.load"))?);
        }
    }

    let current_function = current_function(codegen_context)?;
    let noop_block = codegen_context
        .context
        .append_basic_block(current_function, &env.next_name("reserve.functional.noop"));
    let grow_block = codegen_context
        .context
        .append_basic_block(current_function, &env.next_name("reserve.functional.grow"));
    let cont_block = codegen_context
        .context
        .append_basic_block(current_function, &env.next_name("reserve.functional.cont"));
    let result_alloca = codegen_context.builder.build_alloca(
        array_value.get_type(),
        &env.next_name("reserve.functional.result"),
    )?;
    codegen_context.builder.build_conditional_branch(
        requested_not_greater,
        noop_block,
        grow_block,
    )?;

    codegen_context.builder.position_at_end(noop_block);
    let emitter = RcEmitter::new(&codegen_context.builder, &codegen_context.module);
    // `reserve` stays semantically noop here, but the returned value must remain an owned
    // result so later bindings can outlive the original receiver safely.
    emitter.emit_inc(array_value)?;
    codegen_context
        .builder
        .build_store(result_alloca, array_value)?;
    codegen_context
        .builder
        .build_unconditional_branch(cont_block)?;

    codegen_context.builder.position_at_end(grow_block);
    let (result_array, result_ptr) = allocate_array_with_capacity(
        codegen_context,
        env,
        "reserve",
        &element_core_type,
        requested_capacity,
    )?;
    copy_existing_array_elements(
        codegen_context,
        env,
        &element_core_type,
        base_ptr,
        result_ptr,
        length_value,
    )?;
    set_array_payload_length(codegen_context, env, result_array, length_value, "reserve")?;
    codegen_context
        .builder
        .build_store(result_alloca, result_array)?;
    codegen_context
        .builder
        .build_unconditional_branch(cont_block)?;

    codegen_context.builder.position_at_end(cont_block);
    Ok(codegen_context.builder.build_load(
        result_alloca,
        &env.next_name("reserve.functional.result.load"),
    )?)
}

#[expect(
    clippy::too_many_lines,
    reason = "clear lowering needs full unique/shared control-flow branch graph"
)]
fn codegen_array_clear_call<'context>(
    codegen_context: &CodegenContext<'context>,
    env: &mut CodegenEnv<'context>,
    args: &[Expr],
) -> Result<BasicValueEnum<'context>, CodegenError> {
    if args.len() != 1 {
        return Err(CodegenError::new(format!(
            "clear expects exactly 1 argument but received {}",
            args.len()
        )));
    }

    let (array_name, array_binding, base_ptr, length_value, capacity_value) =
        resolve_array_identifier_binding(codegen_context, env, "clear", &args[0])?;
    let array_value = load_array_payload_ptr_from_binding(
        codegen_context,
        env,
        array_name.as_str(),
        array_binding.clone(),
    )?;
    validate_array_operation_metadata(
        codegen_context,
        env,
        "clear",
        base_ptr,
        length_value,
        capacity_value,
    )?;
    let element_core_type = match array_binding.core_type {
        CoreType::Array(ref element_type) => element_type.as_ref().clone(),
        _ => {
            return Err(CodegenError::new(String::from(
                "clear expects an array receiver",
            )));
        }
    };

    if let &Expr::Identifier { ref name, .. } = &args[0] {
        if array_binding.is_mutable {
            let is_unique = rc_predicate_is_true(
                codegen_context,
                env,
                rc_object_is_unique(codegen_context, array_value)?,
                "clear.unique",
            )?;
            let current_function = current_function(codegen_context)?;
            let unique_block = codegen_context
                .context
                .append_basic_block(current_function, &env.next_name("clear.unique"));
            let shared_block = codegen_context
                .context
                .append_basic_block(current_function, &env.next_name("clear.shared"));
            let cont_block = codegen_context
                .context
                .append_basic_block(current_function, &env.next_name("clear.cont"));
            let result_alloca = codegen_context
                .builder
                .build_alloca(array_value.get_type(), &env.next_name("clear.result"))?;
            codegen_context.builder.build_conditional_branch(
                is_unique,
                unique_block,
                shared_block,
            )?;

            codegen_context.builder.position_at_end(unique_block);
            release_array_live_elements_if_needed(
                codegen_context,
                env,
                &element_core_type,
                base_ptr,
                length_value,
                "clear.unique",
            )?;
            set_array_payload_length(
                codegen_context,
                env,
                array_value,
                codegen_context.context.i64_type().const_zero(),
                "clear",
            )?;
            // The slot still owns the original allocation. Acquire the returned alias.
            RcEmitter::new(&codegen_context.builder, &codegen_context.module)
                .emit_inc(array_value)?;
            codegen_context
                .builder
                .build_store(result_alloca, array_value)?;
            codegen_context
                .builder
                .build_unconditional_branch(cont_block)?;

            codegen_context.builder.position_at_end(shared_block);
            let (result_array, _) = allocate_array_with_capacity(
                codegen_context,
                env,
                "clear",
                &element_core_type,
                capacity_value,
            )?;
            set_array_payload_length(
                codegen_context,
                env,
                result_array,
                codegen_context.context.i64_type().const_zero(),
                "clear",
            )?;
            store_array_binding(codegen_context, env, name.as_str(), result_array, "clear")?;
            codegen_context
                .builder
                .build_store(result_alloca, result_array)?;
            codegen_context
                .builder
                .build_unconditional_branch(cont_block)?;

            codegen_context.builder.position_at_end(cont_block);
            return Ok(codegen_context
                .builder
                .build_load(result_alloca, &env.next_name("clear.result.load"))?);
        }
    }

    let (result_array, _result_ptr) = allocate_array_with_capacity(
        codegen_context,
        env,
        "clear",
        &element_core_type,
        capacity_value,
    )?;
    set_array_payload_length(
        codegen_context,
        env,
        result_array,
        codegen_context.context.i64_type().const_zero(),
        "clear",
    )?;
    Ok(result_array.as_basic_value_enum())
}

fn infer_array_filled_element_core_type<'context>(
    codegen: &CodegenContext<'context>,
    env: &CodegenEnv<'context>,
    value_expr: &Expr,
) -> CoreType {
    if let Expr::Cast {
        ref target_type, ..
    } = *value_expr
    {
        if let Ok(core_type) = ast_type_to_core_type_for_signature(target_type) {
            return core_type;
        }
    }
    crate::codegen::statements::inference::infer_core_type_from_expr(codegen, env, value_expr)
}

#[expect(
    clippy::too_many_lines,
    reason = "push lowering has unique fast-path, grow-path, and shared fallback"
)]
fn codegen_array_push_call<'context>(
    codegen_context: &CodegenContext<'context>,
    env: &mut CodegenEnv<'context>,
    receiver: &Expr,
    args: &[Expr],
) -> Result<BasicValueEnum<'context>, CodegenError> {
    if args.len() != 1 {
        return Err(CodegenError::new(format!(
            "array method 'push' expects exactly 1 argument but received {}",
            args.len()
        )));
    }

    let Expr::Identifier {
        name: ref receiver_name,
        ..
    } = *receiver
    else {
        return Err(CodegenError::new(String::from(
            "array member calls currently require identifier receivers",
        )));
    };

    let element_core_type = infer_expression_core_type(env, receiver)
        .and_then(|core_type| core_type.array_element_type().cloned())
        .ok_or_else(|| CodegenError::new("push expects an array receiver"))?;
    let appended_value =
        codegen_expression(codegen_context, env, &args[0], Some(&element_core_type))?;
    // A mutable receiver denotes a slot. Read its payload only after the
    // operand has run, because a call in the operand can rebind the slot.
    let (_array_name, array_binding, base_ptr, length_value, capacity_value) =
        resolve_array_identifier_binding(codegen_context, env, "push", receiver)?;
    let array_value = load_array_payload_ptr_from_binding(
        codegen_context,
        env,
        receiver_name.as_str(),
        array_binding,
    )?;
    validate_array_operation_metadata(
        codegen_context,
        env,
        "push",
        base_ptr,
        length_value,
        capacity_value,
    )?;

    let next_length = codegen_context.builder.build_int_add(
        length_value,
        codegen_context.context.i64_type().const_int(1, false),
        &env.next_name("push.len"),
    )?;
    let next_length_overflowed = codegen_context.builder.build_int_compare(
        inkwell::IntPredicate::ULE,
        next_length,
        length_value,
        &env.next_name("push.len.overflow"),
    )?;
    trap_on_invalid_array_state(
        codegen_context,
        env,
        next_length_overflowed,
        "push array length overflow",
        "push.len.overflow",
    )?;

    let is_unique = rc_predicate_is_true(
        codegen_context,
        env,
        rc_object_is_unique(codegen_context, array_value)?,
        "push.unique",
    )?;
    let has_capacity = codegen_context.builder.build_int_compare(
        inkwell::IntPredicate::UGT,
        capacity_value,
        length_value,
        &env.next_name("push.unique.has_capacity"),
    )?;
    let unique_fast = codegen_context.builder.build_and(
        is_unique,
        has_capacity,
        &env.next_name("push.unique.fast"),
    )?;
    let no_capacity = codegen_context
        .builder
        .build_not(has_capacity, &env.next_name("push.unique.no_capacity"))?;
    let reuse_eligible = rc_predicate_is_true(
        codegen_context,
        env,
        rc_object_is_reuse_eligible(codegen_context, array_value)?,
        "push.reuse_eligible",
    )?;
    let unique_grow = codegen_context.builder.build_and(
        is_unique,
        no_capacity,
        &env.next_name("push.unique.grow.candidate"),
    )?;
    let unique_grow = codegen_context.builder.build_and(
        unique_grow,
        reuse_eligible,
        &env.next_name("push.unique.grow"),
    )?;

    let current_function = current_function(codegen_context)?;
    let unique_fast_block = codegen_context
        .context
        .append_basic_block(current_function, &env.next_name("push.unique.fast.block"));
    let decide_grow_block = codegen_context
        .context
        .append_basic_block(current_function, &env.next_name("push.decide_grow"));
    let unique_grow_block = codegen_context
        .context
        .append_basic_block(current_function, &env.next_name("push.unique.grow.block"));
    let shared_fallback_block = codegen_context.context.append_basic_block(
        current_function,
        &env.next_name("push.shared.fallback.block"),
    );
    let cont_block = codegen_context
        .context
        .append_basic_block(current_function, &env.next_name("push.cont"));
    codegen_context.builder.build_conditional_branch(
        unique_fast,
        unique_fast_block,
        decide_grow_block,
    )?;

    codegen_context.builder.position_at_end(unique_fast_block);
    // SAFETY: `length_value < capacity_value` in this branch (`has_capacity`), so write index is in bounds.
    let appended_slot = unsafe {
        codegen_context.builder.build_in_bounds_gep(
            base_ptr,
            &[length_value],
            &env.next_name("push.slot"),
        )?
    };
    retain_rc_element_if_needed(
        codegen_context,
        env,
        &element_core_type,
        appended_value,
        "push.value",
    )?;
    let owned = crate::codegen::binding_store::aggregate_transfer(
        codegen_context,
        &element_core_type,
        appended_value,
    )?;
    codegen_context.builder.build_store(appended_slot, owned)?;
    set_array_payload_length(codegen_context, env, array_value, next_length, "push")?;
    store_array_binding(
        codegen_context,
        env,
        receiver_name.as_str(),
        array_value,
        "push",
    )?;
    codegen_context
        .builder
        .build_unconditional_branch(cont_block)?;

    codegen_context.builder.position_at_end(decide_grow_block);
    codegen_context.builder.build_conditional_branch(
        unique_grow,
        unique_grow_block,
        shared_fallback_block,
    )?;

    codegen_context.builder.position_at_end(unique_grow_block);
    let grow_capacity =
        compute_next_array_capacity(codegen_context, env, "push", capacity_value, next_length)?;
    let (grown_array, grown_ptr) = allocate_array_with_capacity(
        codegen_context,
        env,
        "push",
        &element_core_type,
        grow_capacity,
    )?;
    copy_existing_array_elements(
        codegen_context,
        env,
        &element_core_type,
        base_ptr,
        grown_ptr,
        length_value,
    )?;
    // SAFETY: grown buffer is allocated for `next_length`, so `length_value` write index is valid.
    let grown_slot = unsafe {
        codegen_context.builder.build_in_bounds_gep(
            grown_ptr,
            &[length_value],
            &env.next_name("push.grow.slot"),
        )?
    };
    retain_rc_element_if_needed(
        codegen_context,
        env,
        &element_core_type,
        appended_value,
        "push.grow.value",
    )?;
    let grown_value = crate::codegen::binding_store::aggregate_transfer(
        codegen_context,
        &element_core_type,
        appended_value,
    )?;
    codegen_context
        .builder
        .build_store(grown_slot, grown_value)?;
    set_array_payload_length(codegen_context, env, grown_array, next_length, "push")?;
    // `grown_array` is freshly allocated in this branch, so the receiver binding can take over
    // that RC owner instead of retaining it again.
    store_array_binding_with_mode(
        codegen_context,
        env,
        receiver_name.as_str(),
        grown_array,
        "push",
        StoreMode::TakeOwned,
    )?;
    codegen_context
        .builder
        .build_unconditional_branch(cont_block)?;

    codegen_context
        .builder
        .position_at_end(shared_fallback_block);
    let fallback_capacity =
        compute_next_array_capacity(codegen_context, env, "push", capacity_value, next_length)?;
    let (fallback_array, fallback_ptr) = allocate_array_with_capacity(
        codegen_context,
        env,
        "push",
        &element_core_type,
        fallback_capacity,
    )?;
    copy_existing_array_elements(
        codegen_context,
        env,
        &element_core_type,
        base_ptr,
        fallback_ptr,
        length_value,
    )?;
    // SAFETY: fallback buffer is allocated for `next_length`, so `length_value` write index is valid.
    let fallback_slot = unsafe {
        codegen_context.builder.build_in_bounds_gep(
            fallback_ptr,
            &[length_value],
            &env.next_name("push.fallback.slot"),
        )?
    };
    retain_rc_element_if_needed(
        codegen_context,
        env,
        &element_core_type,
        appended_value,
        "push.fallback.value",
    )?;
    let fallback_value = crate::codegen::binding_store::aggregate_transfer(
        codegen_context,
        &element_core_type,
        appended_value,
    )?;
    codegen_context
        .builder
        .build_store(fallback_slot, fallback_value)?;
    set_array_payload_length(codegen_context, env, fallback_array, next_length, "push")?;
    // `fallback_array` is freshly allocated in this branch, so the receiver binding can take over
    // that RC owner instead of retaining it again.
    store_array_binding_with_mode(
        codegen_context,
        env,
        receiver_name.as_str(),
        fallback_array,
        "push",
        StoreMode::TakeOwned,
    )?;
    codegen_context
        .builder
        .build_unconditional_branch(cont_block)?;

    codegen_context.builder.position_at_end(cont_block);
    if result_ownership(codegen_context, env, &args[0], &element_core_type) == Ownership::Owned {
        release_binding_value_if_needed(
            codegen_context,
            &element_core_type,
            appended_value,
            "push operand",
        )?;
    }
    Ok(codegen_context
        .context
        .struct_type(&[], false)
        .const_zero()
        .as_basic_value_enum())
}

#[expect(
    clippy::too_many_lines,
    reason = "pop lowering combines empty trap, unique fast path, and shared clone path"
)]
fn codegen_array_pop_call<'context>(
    codegen_context: &CodegenContext<'context>,
    env: &mut CodegenEnv<'context>,
    receiver: &Expr,
    args: &[Expr],
) -> Result<BasicValueEnum<'context>, CodegenError> {
    if !args.is_empty() {
        return Err(CodegenError::new(format!(
            "array method 'pop' expects exactly 0 arguments but received {}",
            args.len()
        )));
    }

    let Expr::Identifier {
        name: ref receiver_name,
        ..
    } = *receiver
    else {
        return Err(CodegenError::new(String::from(
            "array member calls currently require identifier receivers",
        )));
    };

    let (_array_name, array_binding, base_ptr, length_value, capacity_value) =
        resolve_array_identifier_binding(codegen_context, env, "pop", receiver)?;
    let array_value = load_array_payload_ptr_from_binding(
        codegen_context,
        env,
        receiver_name.as_str(),
        array_binding.clone(),
    )?;
    validate_array_operation_metadata(
        codegen_context,
        env,
        "pop",
        base_ptr,
        length_value,
        capacity_value,
    )?;
    let element_core_type = array_binding
        .core_type
        .array_element_type()
        .ok_or_else(|| {
            CodegenError::new(format!(
                "pop expects an array receiver, found '{}'",
                array_binding.core_type
            ))
        })?
        .clone();

    let current_function = current_function(codegen_context)?;
    let pop_value_block = codegen_context
        .context
        .append_basic_block(current_function, &env.next_name("pop.value"));
    let pop_empty_block = codegen_context
        .context
        .append_basic_block(current_function, &env.next_name("pop.empty"));
    let is_empty = codegen_context.builder.build_int_compare(
        inkwell::IntPredicate::EQ,
        length_value,
        codegen_context.context.i64_type().const_zero(),
        &env.next_name("pop.is_empty"),
    )?;
    codegen_context
        .builder
        .build_conditional_branch(is_empty, pop_empty_block, pop_value_block)?;

    codegen_context.builder.position_at_end(pop_empty_block);
    let runtime_fn = crate::codegen::functions_stdlib::declare_stdlib_function(
        codegen_context,
        "opal_runtime_error",
    )
    .ok_or_else(|| CodegenError::new(String::from("opal_runtime_error declaration missing")))?;
    let msg = codegen_context
        .builder
        .build_global_string_ptr("pop on empty array", &env.next_name("pop.msg"))?
        .as_pointer_value();
    let _: inkwell::values::CallSiteValue = codegen_context.builder.build_call(
        runtime_fn,
        &[msg.into()],
        &env.next_name("pop.trap"),
    )?;
    let _: inkwell::values::InstructionValue = codegen_context.builder.build_unreachable()?;

    codegen_context.builder.position_at_end(pop_value_block);
    let next_length = codegen_context.builder.build_int_sub(
        length_value,
        codegen_context.context.i64_type().const_int(1, false),
        &env.next_name("pop.len"),
    )?;
    // SAFETY: `next_length = length - 1` after non-empty guard, so index is within previous live range.
    let popped_slot = unsafe {
        codegen_context.builder.build_in_bounds_gep(
            base_ptr,
            &[next_length],
            &env.next_name("pop.slot"),
        )?
    };
    let popped_value = codegen_context
        .builder
        .build_load(popped_slot, &env.next_name("pop.value.load"))?;
    let is_unique = rc_predicate_is_true(
        codegen_context,
        env,
        rc_object_is_unique(codegen_context, array_value)?,
        "pop.unique",
    )?;
    let unique_and_mutable = if array_binding.is_mutable {
        is_unique
    } else {
        codegen_context.context.bool_type().const_zero()
    };

    let unique_block = codegen_context
        .context
        .append_basic_block(current_function, &env.next_name("pop.unique"));
    let shared_block = codegen_context
        .context
        .append_basic_block(current_function, &env.next_name("pop.shared"));
    let cont_block = codegen_context
        .context
        .append_basic_block(current_function, &env.next_name("pop.cont"));
    codegen_context.builder.build_conditional_branch(
        unique_and_mutable,
        unique_block,
        shared_block,
    )?;

    codegen_context.builder.position_at_end(unique_block);
    // Shortening a unique payload transfers the removed element's existing share.
    set_array_payload_length(codegen_context, env, array_value, next_length, "pop")?;
    store_array_binding(
        codegen_context,
        env,
        receiver_name.as_str(),
        array_value,
        "pop",
    )?;
    codegen_context
        .builder
        .build_unconditional_branch(cont_block)?;

    codegen_context.builder.position_at_end(shared_block);
    retain_rc_element_if_needed(
        codegen_context,
        env,
        &element_core_type,
        popped_value,
        "pop.return.shared",
    )?;
    let (result_array, result_ptr) = allocate_array_with_capacity(
        codegen_context,
        env,
        "pop",
        &element_core_type,
        capacity_value,
    )?;
    copy_existing_array_elements(
        codegen_context,
        env,
        &element_core_type,
        base_ptr,
        result_ptr,
        next_length,
    )?;
    set_array_payload_length(codegen_context, env, result_array, next_length, "pop")?;
    store_array_binding_with_mode(
        codegen_context,
        env,
        receiver_name.as_str(),
        result_array,
        "pop",
        StoreMode::TakeOwned,
    )?;
    codegen_context
        .builder
        .build_unconditional_branch(cont_block)?;

    codegen_context.builder.position_at_end(cont_block);
    Ok(popped_value)
}

fn rc_predicate_is_true<'context>(
    codegen_context: &CodegenContext<'context>,
    env: &mut CodegenEnv<'context>,
    predicate: inkwell::values::IntValue<'context>,
    name_prefix: &str,
) -> Result<inkwell::values::IntValue<'context>, CodegenError> {
    let bit_width = predicate.get_type().get_bit_width();
    if bit_width == 1 {
        return Ok(predicate);
    }
    let normalized = codegen_context.builder.build_int_compare(
        inkwell::IntPredicate::NE,
        predicate,
        predicate.get_type().const_zero(),
        &env.next_name(format!("{name_prefix}.bool").as_str()),
    )?;
    Ok(normalized)
}

fn release_array_live_elements_if_needed<'context>(
    codegen_context: &CodegenContext<'context>,
    env: &mut CodegenEnv<'context>,
    element_core_type: &CoreType,
    base_ptr: PointerValue<'context>,
    live_length: inkwell::values::IntValue<'context>,
    operation: &str,
) -> Result<(), CodegenError> {
    if !binding_requires_rc_cleanup(codegen_context, element_core_type) {
        return Ok(());
    }

    let current_function = current_function(codegen_context)?;
    let loop_block = codegen_context.context.append_basic_block(
        current_function,
        &env.next_name(format!("{operation}.loop").as_str()),
    );
    let body_block = codegen_context.context.append_basic_block(
        current_function,
        &env.next_name(format!("{operation}.body").as_str()),
    );
    let exit_block = codegen_context.context.append_basic_block(
        current_function,
        &env.next_name(format!("{operation}.exit").as_str()),
    );
    let index_alloca = codegen_context.builder.build_alloca(
        codegen_context.context.i64_type(),
        &env.next_name(format!("{operation}.index").as_str()),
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
            &env.next_name(format!("{operation}.index.load").as_str()),
        )?
        .into_int_value();
    let should_continue = codegen_context.builder.build_int_compare(
        inkwell::IntPredicate::ULT,
        index_value,
        live_length,
        &env.next_name(format!("{operation}.cond").as_str()),
    )?;
    codegen_context
        .builder
        .build_conditional_branch(should_continue, body_block, exit_block)?;

    codegen_context.builder.position_at_end(body_block);
    // SAFETY: loop guard ensures `index_value < live_length`, so per-element slot index is in bounds.
    let slot_ptr = unsafe {
        codegen_context.builder.build_in_bounds_gep(
            base_ptr,
            &[index_value],
            &env.next_name(format!("{operation}.slot").as_str()),
        )?
    };
    let slot_value = codegen_context.builder.build_load(
        slot_ptr,
        &env.next_name(format!("{operation}.slot.load").as_str()),
    )?;
    release_binding_value_if_needed(
        codegen_context,
        element_core_type,
        slot_value,
        "array clear",
    )?;
    let next_index = codegen_context.builder.build_int_add(
        index_value,
        codegen_context.context.i64_type().const_int(1, false),
        &env.next_name(format!("{operation}.next").as_str()),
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

/// At the start of each iteration only slots below `index` are initialized.
/// Publish that length before the cancellation edge can run a child visitor.
pub(super) fn checkpoint_prefix<'ctx>(
    ctx: &CodegenContext<'ctx>,
    env: &mut CodegenEnv<'ctx>,
    array: PointerValue<'ctx>,
    index: inkwell::values::IntValue<'ctx>,
) -> Result<(), CodegenError> {
    if suspension::can_unwind(current_function(ctx)?) {
        set_array_payload_length(ctx, env, array, index, "partial")?;
        suspension::loop_checkpoint(ctx, env)?;
    }
    Ok(())
}

/// A native abort or a cooperative stop must release exactly the published
/// prefix. Non-cancellable application loops need no provisional slot.
pub(super) fn protect_partial_result<'ctx>(
    ctx: &CodegenContext<'ctx>,
    env: &mut CodegenEnv<'ctx>,
    operation: &str,
    callback: Option<FunctionValue<'ctx>>,
    array: PointerValue<'ctx>,
    element: &CoreType,
) -> Result<bool, CodegenError> {
    if callback
        .and_then(|f| ctx.native_function_outcome(f))
        .is_none()
        && !suspension::can_unwind(current_function(ctx)?)
    {
        return Ok(false);
    }
    env.enter_operand_scope();
    let name = env.next_name(&format!("{operation}.partial.owner"));
    let slot =
        crate::codegen::native_assertion_storage::entry_slot(ctx, array.get_type().into(), &name)?;
    env.variables.insert(
        name.clone(),
        crate::codegen::expressions::VariableBinding {
            alloca: slot,
            core_type: CoreType::Array(Box::new(element.clone())),
            length: None,
            capacity: None,
            is_mutable: false,
        },
    );
    env.register_provisional_owner(&name);
    crate::codegen::binding_store::initialize_binding_value(
        ctx,
        env,
        &name,
        array.into(),
        "partial array result",
        false,
    )?;
    Ok(true)
}

#[expect(
    clippy::too_many_lines,
    reason = "map lowering keeps callback invocation and output write loop together"
)]
fn codegen_array_map_call<'context>(
    codegen_context: &CodegenContext<'context>,
    env: &mut CodegenEnv<'context>,
    receiver: &Expr,
    args: &[Expr],
) -> Result<BasicValueEnum<'context>, CodegenError> {
    if args.len() != 1 {
        return Err(CodegenError::new(format!(
            "array method 'map' expects exactly 1 argument but received {}",
            args.len()
        )));
    }

    let (_array_name, array_binding, base_ptr, length_value, capacity_value) =
        resolve_array_identifier_binding(codegen_context, env, "map", receiver)?;
    validate_array_operation_metadata(
        codegen_context,
        env,
        "map",
        base_ptr,
        length_value,
        capacity_value,
    )?;
    let _input_element_core_type = array_binding
        .core_type
        .array_element_type()
        .ok_or_else(|| {
            CodegenError::new(format!(
                "map expects an array receiver, found '{}'",
                array_binding.core_type
            ))
        })?
        .clone();

    let insertion_block = codegen_context.builder.get_insert_block();
    let (callback_function, captures) = resolve_callback(codegen_context, env, &args[0])?;
    if let Some(block) = insertion_block {
        codegen_context.builder.position_at_end(block);
    }
    let output_element_core_type = infer_map_callback_return_core_type(env, &args[0])
        .or_else(|| {
            callback_function
                .get_type()
                .get_return_type()
                .map(llvm_basic_type_to_core_type)
        })
        .ok_or_else(|| {
            CodegenError::new(String::from(
                "array map callback must declare a concrete return type",
            ))
        })?;
    if matches!(output_element_core_type, CoreType::Variable(_)) {
        return Err(CodegenError::new(String::from(
            "array map callback return type remained unresolved during code generation",
        )));
    }

    let (result_array, result_data_ptr) = allocate_array_with_capacity(
        codegen_context,
        env,
        "map",
        &output_element_core_type,
        length_value,
    )?;
    let protected = protect_partial_result(
        codegen_context,
        env,
        "map",
        Some(callback_function),
        result_array,
        &output_element_core_type,
    )?;
    let current_function = current_function(codegen_context)?;
    let loop_block = codegen_context
        .context
        .append_basic_block(current_function, &env.next_name("map.loop"));
    let body_block = codegen_context
        .context
        .append_basic_block(current_function, &env.next_name("map.body"));
    let exit_block = codegen_context
        .context
        .append_basic_block(current_function, &env.next_name("map.exit"));
    let index_alloca = codegen_context.builder.build_alloca(
        codegen_context.context.i64_type(),
        &env.next_name("map.index"),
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
        .build_load(index_alloca, &env.next_name("map.index.load"))?
        .into_int_value();
    let should_continue = codegen_context.builder.build_int_compare(
        inkwell::IntPredicate::ULT,
        index_value,
        length_value,
        &env.next_name("map.cond"),
    )?;
    codegen_context
        .builder
        .build_conditional_branch(should_continue, body_block, exit_block)?;

    codegen_context.builder.position_at_end(body_block);
    // SAFETY: the loop guard ensures `index_value < length_value`.
    let source_slot = unsafe {
        codegen_context.builder.build_in_bounds_gep(
            base_ptr,
            &[index_value],
            &env.next_name("map.src"),
        )?
    };
    let source_value = codegen_context
        .builder
        .build_load(source_slot, &env.next_name("map.value"))?;
    let mut callback_args: Vec<BasicMetadataValueEnum<'context>> = vec![source_value.into()];
    append_captures(codegen_context, env, &captures, &mut callback_args)?;
    let mapped_value = invoke_callback(
        codegen_context,
        env,
        callback_function,
        &args[0],
        &callback_args,
        "map.call",
    )?;
    // SAFETY: destination buffer was allocated for `length_value` slots and the loop index is in bounds.
    let destination_slot = unsafe {
        codegen_context.builder.build_in_bounds_gep(
            result_data_ptr,
            &[index_value],
            &env.next_name("map.dst"),
        )?
    };
    let owned = crate::codegen::binding_store::aggregate_transfer(
        codegen_context,
        &output_element_core_type,
        mapped_value,
    )?;
    codegen_context
        .builder
        .build_store(destination_slot, owned)?;
    let next_index = codegen_context.builder.build_int_add(
        index_value,
        codegen_context.context.i64_type().const_int(1, false),
        &env.next_name("map.next"),
    )?;
    if protected {
        set_array_payload_length(
            codegen_context,
            env,
            result_array,
            next_index,
            "map.partial",
        )?;
    }
    codegen_context
        .builder
        .build_store(index_alloca, next_index)?;
    codegen_context
        .builder
        .build_unconditional_branch(loop_block)?;

    codegen_context.builder.position_at_end(exit_block);
    set_array_payload_length(codegen_context, env, result_array, length_value, "map")?;
    if protected {
        env.finish_construction(codegen_context)?;
    }
    Ok(result_array.as_basic_value_enum())
}

#[expect(
    clippy::too_many_lines,
    reason = "filter lowering requires nested keep/skip/write-index control flow"
)]
fn codegen_array_filter_call<'context>(
    codegen_context: &CodegenContext<'context>,
    env: &mut CodegenEnv<'context>,
    receiver: &Expr,
    args: &[Expr],
) -> Result<BasicValueEnum<'context>, CodegenError> {
    if args.len() != 1 {
        return Err(CodegenError::new(format!(
            "array method 'filter' expects exactly 1 argument but received {}",
            args.len()
        )));
    }

    let (_array_name, array_binding, base_ptr, length_value, capacity_value) =
        resolve_array_identifier_binding(codegen_context, env, "filter", receiver)?;
    validate_array_operation_metadata(
        codegen_context,
        env,
        "filter",
        base_ptr,
        length_value,
        capacity_value,
    )?;
    let input_element_core_type = array_binding
        .core_type
        .array_element_type()
        .ok_or_else(|| {
            CodegenError::new(format!(
                "filter expects an array receiver, found '{}'",
                array_binding.core_type
            ))
        })?
        .clone();

    let insertion_block = codegen_context.builder.get_insert_block();
    let (callback_function, captures) = resolve_callback(codegen_context, env, &args[0])?;
    if let Some(block) = insertion_block {
        codegen_context.builder.position_at_end(block);
    }
    let predicate_return_core_type = infer_array_callback_return_core_type(env, &args[0])
        .or_else(|| {
            callback_function
                .get_type()
                .get_return_type()
                .map(llvm_basic_type_to_core_type)
        })
        .ok_or_else(|| {
            CodegenError::new(String::from(
                "array filter predicate must declare a concrete return type",
            ))
        })?;
    if predicate_return_core_type != CoreType::Boolean {
        return Err(CodegenError::new(String::from(
            "array filter predicate must return boolean",
        )));
    }

    let index_alloca = codegen_context.builder.build_alloca(
        codegen_context.context.i64_type(),
        &env.next_name("filter.index"),
    )?;
    let write_index_alloca = codegen_context.builder.build_alloca(
        codegen_context.context.i64_type(),
        &env.next_name("filter.write_index"),
    )?;
    codegen_context.builder.build_store(
        index_alloca,
        codegen_context.context.i64_type().const_zero(),
    )?;
    codegen_context.builder.build_store(
        write_index_alloca,
        codegen_context.context.i64_type().const_zero(),
    )?;

    let current_function = current_function(codegen_context)?;
    let (result_array, result_data_ptr) = allocate_array_with_capacity(
        codegen_context,
        env,
        "filter",
        &input_element_core_type,
        length_value,
    )?;
    let protected = protect_partial_result(
        codegen_context,
        env,
        "filter",
        Some(callback_function),
        result_array,
        &input_element_core_type,
    )?;
    let loop_block = codegen_context
        .context
        .append_basic_block(current_function, &env.next_name("filter.loop"));
    let body_block = codegen_context
        .context
        .append_basic_block(current_function, &env.next_name("filter.body"));
    let keep_block = codegen_context
        .context
        .append_basic_block(current_function, &env.next_name("filter.keep"));
    let skip_block = codegen_context
        .context
        .append_basic_block(current_function, &env.next_name("filter.skip"));
    let exit_block = codegen_context
        .context
        .append_basic_block(current_function, &env.next_name("filter.exit"));
    codegen_context
        .builder
        .build_unconditional_branch(loop_block)?;

    codegen_context.builder.position_at_end(loop_block);
    let index_value = codegen_context
        .builder
        .build_load(index_alloca, &env.next_name("filter.index.load"))?
        .into_int_value();
    let should_continue = codegen_context.builder.build_int_compare(
        inkwell::IntPredicate::ULT,
        index_value,
        length_value,
        &env.next_name("filter.cond"),
    )?;
    codegen_context
        .builder
        .build_conditional_branch(should_continue, body_block, exit_block)?;

    codegen_context.builder.position_at_end(body_block);
    // SAFETY: the loop guard ensures `index_value < length_value`.
    let source_slot = unsafe {
        codegen_context.builder.build_in_bounds_gep(
            base_ptr,
            &[index_value],
            &env.next_name("filter.src"),
        )?
    };
    let source_value = codegen_context
        .builder
        .build_load(source_slot, &env.next_name("filter.value"))?;
    let mut callback_args: Vec<BasicMetadataValueEnum<'context>> = vec![source_value.into()];
    append_captures(codegen_context, env, &captures, &mut callback_args)?;
    let predicate_value = invoke_callback(
        codegen_context,
        env,
        callback_function,
        &args[0],
        &callback_args,
        "filter.call",
    )?;
    if !predicate_value.is_int_value() {
        return Err(CodegenError::new(String::from(
            "array filter predicate must lower to a boolean value",
        )));
    }
    codegen_context.builder.build_conditional_branch(
        predicate_value.into_int_value(),
        keep_block,
        skip_block,
    )?;

    codegen_context.builder.position_at_end(keep_block);
    let write_index_value = codegen_context
        .builder
        .build_load(
            write_index_alloca,
            &env.next_name("filter.write_index.load"),
        )?
        .into_int_value();
    // SAFETY: `write_index_value` counts kept elements and stays within the preallocated buffer.
    let destination_slot = unsafe {
        codegen_context.builder.build_in_bounds_gep(
            result_data_ptr,
            &[write_index_value],
            &env.next_name("filter.dst"),
        )?
    };
    retain_rc_element_if_needed(
        codegen_context,
        env,
        &input_element_core_type,
        source_value,
        "filter.kept",
    )?;
    codegen_context
        .builder
        .build_store(destination_slot, source_value)?;
    let next_write_index = codegen_context.builder.build_int_add(
        write_index_value,
        codegen_context.context.i64_type().const_int(1, false),
        &env.next_name("filter.write_index.next"),
    )?;
    if protected {
        set_array_payload_length(
            codegen_context,
            env,
            result_array,
            next_write_index,
            "filter.partial",
        )?;
    }
    codegen_context
        .builder
        .build_store(write_index_alloca, next_write_index)?;
    codegen_context
        .builder
        .build_unconditional_branch(skip_block)?;

    codegen_context.builder.position_at_end(skip_block);
    let next_index = codegen_context.builder.build_int_add(
        index_value,
        codegen_context.context.i64_type().const_int(1, false),
        &env.next_name("filter.next"),
    )?;
    codegen_context
        .builder
        .build_store(index_alloca, next_index)?;
    codegen_context
        .builder
        .build_unconditional_branch(loop_block)?;

    codegen_context.builder.position_at_end(exit_block);
    let final_length = codegen_context
        .builder
        .build_load(write_index_alloca, &env.next_name("filter.length.final"))?
        .into_int_value();
    set_array_payload_length(codegen_context, env, result_array, final_length, "filter")?;
    if protected {
        env.finish_construction(codegen_context)?;
    }
    Ok(result_array.as_basic_value_enum())
}

#[expect(
    clippy::too_many_lines,
    reason = "reduce lowering keeps accumulator loop and callback invocation localized"
)]
fn codegen_array_reduce_call<'context>(
    codegen_context: &CodegenContext<'context>,
    env: &mut CodegenEnv<'context>,
    receiver: &Expr,
    args: &[Expr],
) -> Result<BasicValueEnum<'context>, CodegenError> {
    if args.len() != 2 {
        return Err(CodegenError::new(format!(
            "array method 'reduce' expects exactly 2 arguments but received {}",
            args.len()
        )));
    }

    let (array_name, array_binding, base_ptr, length_value, capacity_value) =
        resolve_array_identifier_binding(codegen_context, env, "reduce", receiver)?;
    env.enter_operand_scope();
    if !env.is_readonly_parameter(array_binding.alloca) {
        let snapshot = load_array_payload_ptr_from_binding(
            codegen_context,
            env,
            &array_name,
            array_binding.clone(),
        )?;
        hold_managed_initializer(
            codegen_context,
            env,
            &array_binding.core_type,
            snapshot.into(),
            true,
        )?;
    }
    validate_array_operation_metadata(
        codegen_context,
        env,
        "reduce",
        base_ptr,
        length_value,
        capacity_value,
    )?;
    let _input_element_core_type = array_binding
        .core_type
        .array_element_type()
        .ok_or_else(|| {
            CodegenError::new(format!(
                "reduce expects an array receiver, found '{}'",
                array_binding.core_type
            ))
        })?
        .clone();

    let insertion_block = codegen_context.builder.get_insert_block();
    let (callback_function, captures) = resolve_callback(codegen_context, env, &args[1])?;
    if let Some(block) = insertion_block {
        codegen_context.builder.position_at_end(block);
    }
    let accumulator_core_type = infer_array_callback_return_core_type(env, &args[1])
        .or_else(|| {
            callback_function
                .get_type()
                .get_return_type()
                .map(llvm_basic_type_to_core_type)
        })
        .ok_or_else(|| {
            CodegenError::new(String::from(
                "array reduce callback must declare a concrete return type",
            ))
        })?;
    if matches!(accumulator_core_type, CoreType::Variable(_)) {
        return Err(CodegenError::new(String::from(
            "array reduce callback return type remained unresolved during code generation",
        )));
    }

    let initial_value =
        codegen_expression(codegen_context, env, &args[0], Some(&accumulator_core_type))?;
    // The accumulator owns its current value, including on callback abort.
    // Only the normal exit below transfers it to the caller.
    env.enter_operand_scope();
    let borrowed = result_ownership(codegen_context, env, &args[0], &accumulator_core_type)
        == Ownership::Borrowed;
    let accumulator_alloca = if let Some(slot) = hold_managed_value(
        codegen_context,
        env,
        &accumulator_core_type,
        initial_value,
        borrowed,
    )? {
        slot
    } else {
        let slot = codegen_context
            .builder
            .build_alloca(initial_value.get_type(), &env.next_name("reduce.acc"))?;
        codegen_context.builder.build_store(slot, initial_value)?;
        slot
    };
    let index_alloca = codegen_context.builder.build_alloca(
        codegen_context.context.i64_type(),
        &env.next_name("reduce.index"),
    )?;
    codegen_context.builder.build_store(
        index_alloca,
        codegen_context.context.i64_type().const_zero(),
    )?;

    let current_function = current_function(codegen_context)?;
    let loop_block = codegen_context
        .context
        .append_basic_block(current_function, &env.next_name("reduce.loop"));
    let body_block = codegen_context
        .context
        .append_basic_block(current_function, &env.next_name("reduce.body"));
    let exit_block = codegen_context
        .context
        .append_basic_block(current_function, &env.next_name("reduce.exit"));
    codegen_context
        .builder
        .build_unconditional_branch(loop_block)?;

    codegen_context.builder.position_at_end(loop_block);
    let index_value = codegen_context
        .builder
        .build_load(index_alloca, &env.next_name("reduce.index.load"))?
        .into_int_value();
    let should_continue = codegen_context.builder.build_int_compare(
        inkwell::IntPredicate::ULT,
        index_value,
        length_value,
        &env.next_name("reduce.cond"),
    )?;
    codegen_context
        .builder
        .build_conditional_branch(should_continue, body_block, exit_block)?;

    codegen_context.builder.position_at_end(body_block);
    let accumulator_value = codegen_context
        .builder
        .build_load(accumulator_alloca, &env.next_name("reduce.acc.load"))?;
    // SAFETY: the loop guard ensures `index_value < length_value`.
    let source_slot = unsafe {
        codegen_context.builder.build_in_bounds_gep(
            base_ptr,
            &[index_value],
            &env.next_name("reduce.src"),
        )?
    };
    let source_value = codegen_context
        .builder
        .build_load(source_slot, &env.next_name("reduce.value"))?;
    let mut callback_args: Vec<BasicMetadataValueEnum<'context>> =
        vec![accumulator_value.into(), source_value.into()];
    append_captures(codegen_context, env, &captures, &mut callback_args)?;
    let next_accumulator = invoke_callback(
        codegen_context,
        env,
        callback_function,
        &args[1],
        &callback_args,
        "reduce.call",
    )?;
    codegen_context
        .builder
        .build_store(accumulator_alloca, next_accumulator)?;
    release_binding_value_if_needed(
        codegen_context,
        &accumulator_core_type,
        accumulator_value,
        "reduce previous",
    )?;
    let next_index = codegen_context.builder.build_int_add(
        index_value,
        codegen_context.context.i64_type().const_int(1, false),
        &env.next_name("reduce.next"),
    )?;
    codegen_context
        .builder
        .build_store(index_alloca, next_index)?;
    codegen_context
        .builder
        .build_unconditional_branch(loop_block)?;

    codegen_context.builder.position_at_end(exit_block);
    let result = codegen_context
        .builder
        .build_load(accumulator_alloca, &env.next_name("reduce.result"))?;
    env.finish_construction(codegen_context)?;
    env.exit_scope_cleanup(codegen_context, &[])?;
    Ok(result)
}
