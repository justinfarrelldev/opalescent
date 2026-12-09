//! Shared lowering for handing a dead local's ownership to an allocator.

use crate::codegen::context::CodegenContext;
use crate::codegen::error::CodegenError;
use crate::codegen::expressions::CodegenEnv;
use crate::type_system::types::CoreType;
use inkwell::values::PointerValue;

/// Pick a layout-compatible owner introduced in this lexical frame.
pub(super) fn local_slot<'context>(
    env: &CodegenEnv<'context>,
    target_type: &CoreType,
    candidates: &[&str],
) -> Option<PointerValue<'context>> {
    let scope = env.scope_stack.last()?;
    candidates.iter().find_map(|name| {
        let binding = env.variables.get(*name)?;
        (scope.iter().any(|local| local == name) && &binding.core_type == target_type)
            .then_some(binding.alloca)
    })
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
