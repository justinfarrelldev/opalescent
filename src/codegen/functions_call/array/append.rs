//! Functional append: transfer dead storage only when the caller cannot observe it.

use super::helpers::{
    allocate_array_with_capacity, compute_next_array_capacity, copy_existing_array_elements,
    resolve_array_identifier_binding, set_array_payload_length, trap_on_invalid_array_state,
    validate_array_operation_metadata,
};
use crate::ast::Expr;
use crate::codegen::binding_store::{
    Ownership, hold_managed_value, result_ownership, retain_new_binding_value_if_needed,
};
use crate::codegen::context::CodegenContext;
use crate::codegen::error::CodegenError;
use crate::codegen::expressions::{CodegenEnv, codegen_expression, current_function};
use crate::codegen::expressions_array::{
    load_array_data_ptr_for_element_type, load_array_payload_ptr_from_binding,
};
use crate::codegen::rc_emitter::RcEmitter;
use crate::codegen::reuse::take_slot;
use crate::type_system::types::CoreType;
use inkwell::IntPredicate;
use inkwell::values::{BasicValue, BasicValueEnum, IntValue, PointerValue};

/// Recognize the same append intrinsic as ordinary call lowering.
pub(in crate::codegen) fn operands<'ast>(
    env: &CodegenEnv<'_>,
    expr: &'ast Expr,
) -> Option<&'ast [Expr]> {
    let Expr::Call {
        ref callee,
        ref args,
        ..
    } = *expr
    else {
        return None;
    };
    let Expr::Identifier { ref name, .. } = **callee else {
        return None;
    };
    let intrinsic = env.imported_functions.get(name).unwrap_or(name) == "append";
    (intrinsic && !env.native_double_calls.contains_key(name)).then_some(args.as_slice())
}

/// Preserve a snapshot of the receiver across evaluation of the appended value.
pub(in crate::codegen) fn lower<'context>(
    codegen: &CodegenContext<'context>,
    env: &mut CodegenEnv<'context>,
    operands: &[Expr],
    donor: Option<PointerValue<'context>>,
) -> Result<BasicValueEnum<'context>, CodegenError> {
    let [receiver, element] = operands else {
        return Err(CodegenError::new("append expects exactly two arguments"));
    };
    let (name, binding, data, length, capacity) =
        resolve_array_identifier_binding(codegen, env, "append", receiver)?;
    let array_type = binding.core_type.clone();
    let element_type = array_type
        .array_element_type()
        .ok_or_else(|| CodegenError::new("append requires an array"))?;
    let payload = load_array_payload_ptr_from_binding(codegen, env, &name, binding)?;
    let snapshot = ArraySnapshot {
        payload,
        data,
        length,
        capacity,
    };
    validate_array_operation_metadata(codegen, env, "append", data, length, capacity)?;
    env.enter_operand_scope();
    let owner = hold_managed_value(
        codegen,
        env,
        &array_type,
        payload.as_basic_value_enum(),
        true,
    )?
    .ok_or_else(|| CodegenError::new("append receiver must have owned storage"))?;
    let value = codegen_expression(codegen, env, element, Some(element_type))?;
    let owned_element = result_ownership(codegen, env, element, element_type) == Ownership::Owned;
    let protect =
        owned_element && crate::codegen::suspension::can_unwind(current_function(codegen)?);
    if protect {
        env.enter_operand_scope();
        let _pending = hold_managed_value(codegen, env, element_type, value, false)?;
    }
    let next_length = checked_length(codegen, env, length)?;
    let result = if let Some(slot) = donor {
        choose_destination(
            codegen,
            env,
            element_type,
            snapshot,
            next_length,
            owner,
            slot,
        )?
    } else {
        copy_destination(codegen, env, element_type, snapshot, next_length)?
    };
    let result_data =
        load_array_data_ptr_for_element_type(codegen, env, result, element_type, "append.result")?;
    // SAFETY: both destination paths guarantee capacity of at least next_length.
    let destination = unsafe {
        codegen
            .builder
            .build_in_bounds_gep(result_data, &[length], "append.slot")?
    };
    if !owned_element {
        retain_new_binding_value_if_needed(codegen, element_type, value)?;
    }
    let owned = crate::codegen::binding_store::aggregate_transfer(codegen, element_type, value)?;
    codegen.builder.build_store(destination, owned)?;
    set_array_payload_length(codegen, env, result, next_length, "append")?;
    if protect {
        env.finish_construction(codegen)?;
    }
    env.exit_scope_cleanup(codegen, &[])?;
    Ok(result.as_basic_value_enum())
}

/// Payload and metadata from before the second operand may mutate a binding.
#[derive(Clone, Copy)]
struct ArraySnapshot<'context> {
    payload: PointerValue<'context>,
    data: PointerValue<'context>,
    length: IntValue<'context>,
    capacity: IntValue<'context>,
}

/// Calculate the next logical length without permitting integer wraparound.
fn checked_length<'context>(
    codegen: &CodegenContext<'context>,
    env: &mut CodegenEnv<'context>,
    length: IntValue<'context>,
) -> Result<IntValue<'context>, CodegenError> {
    let next = codegen.builder.build_int_add(
        length,
        length.get_type().const_int(1, false),
        "append.len",
    )?;
    let wrapped = codegen.builder.build_int_compare(
        IntPredicate::ULE,
        next,
        length,
        "append.len.overflow",
    )?;
    trap_on_invalid_array_state(
        codegen,
        env,
        wrapped,
        "append array length overflow",
        "append.len.overflow",
    )?;
    Ok(next)
}

/// Preserve existing children and the receiver's original logical length.
fn copy_destination<'context>(
    codegen: &CodegenContext<'context>,
    env: &mut CodegenEnv<'context>,
    element_type: &CoreType,
    snapshot: ArraySnapshot<'context>,
    next_length: IntValue<'context>,
) -> Result<PointerValue<'context>, CodegenError> {
    let capacity =
        compute_next_array_capacity(codegen, env, "append", snapshot.capacity, next_length)?;
    let (payload, data) =
        allocate_array_with_capacity(codegen, env, "append", element_type, capacity)?;
    copy_existing_array_elements(
        codegen,
        env,
        element_type,
        snapshot.data,
        (payload, data),
        snapshot.length,
    )?;
    Ok(payload)
}

/// Keep the original layout and child edges on the unique, spare-capacity path.
fn choose_destination<'context>(
    codegen: &CodegenContext<'context>,
    env: &mut CodegenEnv<'context>,
    element_type: &CoreType,
    snapshot: ArraySnapshot<'context>,
    next_length: IntValue<'context>,
    owner: PointerValue<'context>,
    donor: PointerValue<'context>,
) -> Result<PointerValue<'context>, CodegenError> {
    let emitter = RcEmitter::new(&codegen.builder, &codegen.module);
    let eligible = emitter.emit_ownership_predicate(
        snapshot.payload,
        if codegen.weak_free {
            "opal_rc_is_reuse_eligible_with_snapshot"
        } else {
            "opal_rc_can_end_lifetime_with_snapshot"
        },
    )?;
    let current = codegen
        .builder
        .build_load(donor, "append.donor.current")?
        .into_pointer_value();
    // The second operand may have changed the receiver. Only transfer the
    // slot when it still owns the value held by the snapshot.
    let same = codegen.builder.build_int_compare(
        IntPredicate::EQ,
        current,
        snapshot.payload,
        "append.donor.unchanged",
    )?;
    let eligible = codegen.builder.build_int_compare(
        IntPredicate::NE,
        eligible,
        eligible.get_type().const_zero(),
        "append.unique",
    )?;
    let fits = codegen.builder.build_int_compare(
        IntPredicate::ULE,
        next_length,
        snapshot.capacity,
        "append.fits",
    )?;
    let available = codegen
        .builder
        .build_and(same, eligible, "append.reuse.unique")?;
    let can_reuse = codegen
        .builder
        .build_and(available, fits, "append.reuse.eligible")?;
    let function = current_function(codegen)?;
    let reuse_block = codegen.context.append_basic_block(function, "append.reuse");
    let copy_block = codegen.context.append_basic_block(function, "append.copy");
    let merge = codegen.context.append_basic_block(function, "append.merge");
    codegen
        .builder
        .build_conditional_branch(can_reuse, reuse_block, copy_block)?;

    codegen.builder.position_at_end(reuse_block);
    let previous = take_slot(codegen, donor)?;
    emitter.emit_dec(previous)?;
    let _transferred = take_slot(codegen, owner)?;
    codegen.builder.build_unconditional_branch(merge)?;

    codegen.builder.position_at_end(copy_block);
    let copy = copy_destination(codegen, env, element_type, snapshot, next_length)?;
    let copy_end = codegen
        .builder
        .get_insert_block()
        .ok_or_else(|| CodegenError::new("append copy has no exit block"))?;
    codegen.builder.build_unconditional_branch(merge)?;

    codegen.builder.position_at_end(merge);
    let result = codegen
        .builder
        .build_phi(snapshot.payload.get_type(), "append.result")?;
    result.add_incoming(&[(&snapshot.payload, reuse_block), (&copy, copy_end)]);
    Ok(result.as_basic_value().into_pointer_value())
}
