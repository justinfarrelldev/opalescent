//! Shared lowering for handing a dead local's ownership to an allocator.

use crate::ast::Expr;
use crate::codegen::context::CodegenContext;
use crate::codegen::error::CodegenError;
use crate::codegen::expressions::CodegenEnv;
use crate::codegen::rc_emitter::RcEmitter;
use crate::type_system::types::CoreType;
use inkwell::values::{IntValue, PointerValue};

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
            .any(|scope| scope.owns(name, binding.alloca))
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
        let binding = env
            .variables
            .get(name)
            .ok_or_else(|| CodegenError::new("missing last-use owner"))?;
        if !env
            .scope_stack
            .last()
            .is_some_and(|frame| frame.owns(name, binding.alloca))
        {
            return Err(CodegenError::new("last-use slot identity changed"));
        }
        if super::binding_store::inline_fields(&binding.core_type).is_some()
            || !binding_requires_rc_cleanup(codegen, &binding.core_type)
        {
            continue;
        }
        // Retirement relinquishes one share. Donation still requires unique
        // storage even when no code in this application can observe expiration.
        let dead = if codegen.weak_free {
            take_slot(codegen, binding.alloca)?
        } else {
            take_donor(
                codegen,
                &[binding.alloca],
                super::binding_store::uses_string_registry(&binding.core_type),
                None,
            )?
        };
        release_binding_value_if_needed(codegen, &binding.core_type, dead.into(), "last use")?;
    }
    Ok(())
}

/// Resolve candidates only after operand effects. Consume at most one owner;
/// all other slots remain available for normal lexical or last-use cleanup.
pub(super) fn take_donor<'ctx>(
    codegen: &CodegenContext<'ctx>,
    slots: &[PointerValue<'ctx>],
    string_storage: bool,
    extent: Option<IntValue<'ctx>>,
) -> Result<PointerValue<'ctx>, CodegenError> {
    let emitter = RcEmitter::new(&codegen.builder, &codegen.module);
    let mut donor = None;
    for &slot in slots {
        let previous = codegen
            .builder
            .build_load(slot, "reuse.candidate")?
            .into_pointer_value();
        let null = previous.get_type().const_null();
        let eligibility = if string_storage {
            emitter.emit_ownership_predicate(previous, "opal_string_is_reuse_eligible")?
        } else if codegen.weak_free {
            emitter.emit_is_reuse_eligible(previous)?
        } else {
            emitter.emit_ownership_predicate(previous, "opal_rc_can_end_lifetime")?
        };
        let mut eligible = codegen.builder.build_int_compare(
            inkwell::IntPredicate::NE,
            eligibility,
            eligibility.get_type().const_zero(),
            "reuse.eligible",
        )?;
        if slots.len() > 1 {
            if let Some(wanted) = extent {
                let available = emitter.donor_extent(previous, string_storage)?;
                let fits = codegen.builder.build_int_compare(
                    inkwell::IntPredicate::EQ,
                    available,
                    wanted,
                    "reuse.fits",
                )?;
                eligible = codegen
                    .builder
                    .build_and(eligible, fits, "reuse.compatible")?;
            }
            if let Some(selected) = donor {
                let vacant = codegen.builder.build_is_null(selected, "reuse.vacant")?;
                eligible = codegen.builder.build_and(eligible, vacant, "reuse.first")?;
            }
        }
        let original =
            codegen
                .builder
                .build_select(eligible, null, previous, "reuse.remaining.owner")?;
        codegen.builder.build_store(slot, original)?;
        donor = Some(
            codegen
                .builder
                .build_select(eligible, previous, donor.unwrap_or(null), "reuse.donor")?
                .into_pointer_value(),
        );
    }
    donor.ok_or_else(|| CodegenError::new("missing donor slots"))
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
