//! Shared lowering for handing a dead local's ownership to an allocator.

use crate::ast::Expr;
use crate::codegen::context::CodegenContext;
use crate::codegen::error::CodegenError;
use crate::codegen::expressions::CodegenEnv;
use crate::codegen::rc_emitter::RcEmitter;
use crate::type_system::types::CoreType;
use inkwell::values::PointerValue;

/// Parentheses do not allocate or change ownership of their result.
pub(super) fn allocation_root(mut expr: &Expr) -> &Expr {
    while let Expr::Parenthesized {
        expr: ref inner, ..
    } = *expr
    {
        expr = inner;
    }
    expr
}

/// Pick a layout-compatible owner from the analysis's live lexical frames.
pub(super) fn local_slot<'context>(
    env: &CodegenEnv<'context>,
    target_type: &CoreType,
    candidates: &[&str],
) -> Option<PointerValue<'context>> {
    candidates.iter().find_map(|name| {
        let binding = env.variables.get(*name)?;
        (env.scope_stack
            .iter()
            .rev()
            .any(|scope| scope.contains(name))
            && &binding.core_type == target_type)
            .then_some(binding.alloca)
    })
}

/// Only local slots from this exact frame can be retired. Edge donors from
/// ancestors remain the responsibility of the enclosing merge. Reuse and
/// ordinary cleanup both leave a null tombstone after consuming an owner.
pub(super) fn release_dead_locals<'ctx>(
    codegen: &CodegenContext<'ctx>,
    env: &CodegenEnv<'ctx>,
    names: &[&str],
) -> Result<(), CodegenError> {
    use super::binding_store::{binding_requires_rc_cleanup, release_binding_value_if_needed};
    for &name in names {
        if !env
            .scope_stack
            .last()
            .is_some_and(|frame| frame.contains(name))
        {
            continue;
        }
        let Some(binding) = env.variables.get(name) else {
            continue;
        };
        if super::binding_store::inline_fields(&binding.core_type).is_some()
            || !binding_requires_rc_cleanup(codegen, &binding.core_type)
        {
            continue;
        }
        let dead = take_eligible_slot(
            codegen,
            binding.alloca,
            super::binding_store::uses_string_registry(&binding.core_type),
        )?;
        release_binding_value_if_needed(codegen, &binding.core_type, dead.into(), "last use")?;
    }
    Ok(())
}

/// Leave shared or weak-observed storage owned by its original slot. The
/// fallback must not shorten a lifetime that later user code can observe.
pub(super) fn take_eligible_slot<'context>(
    codegen: &CodegenContext<'context>,
    slot: PointerValue<'context>,
    string_storage: bool,
) -> Result<PointerValue<'context>, CodegenError> {
    let previous = codegen
        .builder
        .build_load(slot, "reuse.candidate")?
        .into_pointer_value();
    let null = previous.get_type().const_null();
    let emitter = RcEmitter::new(&codegen.builder, &codegen.module);
    let eligibility = if string_storage {
        emitter.emit_ownership_predicate(previous, "opal_string_is_reuse_eligible")?
    } else {
        emitter.emit_is_reuse_eligible(previous)?
    };
    let eligible = codegen.builder.build_int_compare(
        inkwell::IntPredicate::NE,
        eligibility,
        eligibility.get_type().const_zero(),
        "reuse.eligible",
    )?;
    let original =
        codegen
            .builder
            .build_select(eligible, null, previous, "reuse.remaining.owner")?;
    codegen.builder.build_store(slot, original)?;
    codegen
        .builder
        .build_select(eligible, previous, null, "reuse.donor")
        .map(inkwell::values::BasicValueEnum::into_pointer_value)
        .map_err(CodegenError::from)
}

/// Consume a slot only after its initializer operands have finished evaluating.
/// Nulling storage makes the normal scope cleanup safe on every later exit.
pub(super) fn take_slot<'context>(
    codegen: &CodegenContext<'context>,
    slot: PointerValue<'context>,
) -> Result<PointerValue<'context>, CodegenError> {
    let previous = codegen
        .builder
        .build_load(slot, "reuse.load")?
        .into_pointer_value();
    codegen
        .builder
        .build_store(slot, previous.get_type().const_null())?;
    Ok(previous)
}
