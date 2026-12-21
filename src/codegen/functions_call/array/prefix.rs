//! Own a partial array across generated cancellation and assertion exits.
use super::helpers::set_array_payload_length;
use crate::codegen::{
    binding_store::initialize_binding_value,
    context::CodegenContext,
    error::CodegenError,
    expressions::{CodegenEnv, VariableBinding, current_function},
    native_assertion_storage::entry_slot,
    suspension,
};
use crate::type_system::types::CoreType;
use inkwell::values::{FunctionValue, IntValue, PointerValue};

/// At the start of each iteration only slots below `index` are initialized.
/// Publish that length before the cancellation edge can run a child visitor.
pub(super) fn checkpoint_prefix<'ctx>(
    ctx: &CodegenContext<'ctx>,
    env: &mut CodegenEnv<'ctx>,
    array: PointerValue<'ctx>,
    index: IntValue<'ctx>,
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
    let slot = entry_slot(ctx, array.get_type().into(), &name)?;
    env.variables.insert(
        name.clone(),
        VariableBinding {
            alloca: slot,
            core_type: CoreType::Array(Box::new(element.clone())),
            length: None,
            capacity: None,
            is_mutable: false,
        },
    );
    env.register_provisional_owner(&name);
    initialize_binding_value(ctx, env, &name, array.into(), "partial array result", false)?;
    Ok(true)
}
