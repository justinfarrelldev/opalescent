//! Channel factories use an explicit pair result pointer on every ABI.
use super::{CodegenContext, CodegenEnv, CodegenError, Expr, declare};
use crate::type_system::async_types::{Consumer, channels::PAYLOAD};
use crate::type_system::types::CoreType;
use inkwell::values::BasicValueEnum;
pub(in crate::codegen) mod iteration;
mod product;
pub(in crate::codegen) mod reply;

/// Only a still-live local receiver can prove a dependency on its holder.
/// Inspect the slot after operand evaluation: `take` leaves a null witness
/// on predecessors that moved it, including into the awaited operation.
pub(super) fn record_wait_owners<'ctx>(
    cg: &CodegenContext<'ctx>,
    env: &CodegenEnv<'ctx>,
) -> Result<(), CodegenError> {
    mark_receivers(cg, env, "opal_std_channel_wait_owner")
}

/// Only direct snapshots observe the caller's currently initialized receivers.
pub(in crate::codegen) fn record_snapshot_owners<'ctx>(
    cg: &CodegenContext<'ctx>,
    env: &CodegenEnv<'ctx>,
) -> Result<(), CodegenError> {
    mark_receivers(cg, env, "opal_std_channel_snapshot_owner")
}

/// Borrow the same physical slots for two independent observations.
fn mark_receivers<'ctx>(
    cg: &CodegenContext<'ctx>,
    env: &CodegenEnv<'ctx>,
    symbol: &str,
) -> Result<(), CodegenError> {
    for binding in env.receiver_owners() {
        let owner = cg.builder.build_load(binding.alloca, "wait.receiver")?;
        let action = cg
            .context
            .void_type()
            .fn_type(&[owner.get_type().into()], false);
        let mark = declare(&cg.module, symbol, action);
        cg.builder.build_call(mark, &[owner.into()], "")?;
    }
    Ok(())
}

/// A sender method borrows the lexical owner. Only `clone_sender` adds a
/// producer, while `send` moves its message into a cold frame.
pub(in crate::codegen) fn sender_method<'ctx>(
    cg: &CodegenContext<'ctx>,
    env: &mut CodegenEnv<'ctx>,
    callee: &Expr,
    args: &[Expr],
) -> Result<Option<BasicValueEnum<'ctx>>, CodegenError> {
    use crate::codegen::statements::inference;
    let Expr::Member {
        ref object,
        ref member,
        ..
    } = *callee
    else {
        return Ok(None);
    };
    if member == "clone_sender" {
        let ty = inference::infer_core_type_from_expr(cg, env, object);
        if crate::type_system::async_types::channels::clone_sender(&ty, member).is_some() {
            return clone_sender(cg, borrow(cg, env, object)?).map(Some);
        }
    }
    let Some(ty) = inference::batch_operand(env, callee) else {
        return Ok(None);
    };
    let Some(payload) = crate::type_system::async_types::channels::message(&ty, member) else {
        return Ok(None);
    };
    let arg = args
        .first()
        .ok_or_else(|| CodegenError::new("missing channel message"))?;
    let owner = borrow(cg, env, object)?;
    deliver(cg, env, owner, arg, payload, false).map(Some)
}

/// Move one owned message share into either a buffered send or a reply.
fn deliver<'ctx>(
    cg: &CodegenContext<'ctx>,
    env: &mut CodegenEnv<'ctx>,
    owner: BasicValueEnum<'ctx>,
    arg: &Expr,
    payload: &CoreType,
    reply: bool,
) -> Result<BasicValueEnum<'ctx>, CodegenError> {
    use crate::codegen::{binding_store, expressions::codegen_expression};
    let value = codegen_expression(cg, env, arg, Some(payload))?;
    if binding_store::result_ownership(cg, env, arg, payload) == binding_store::Ownership::Borrowed
    {
        binding_store::retain_new_binding_value_if_needed(cg, payload, value)?;
    }
    let request =
        !reply && matches!(*payload, CoreType::Generic { ref name, .. } if name == "ReplySender");
    if matches!(*payload, CoreType::Array(_))
        || matches!(*payload, CoreType::Generic { ref name, .. } if matches!(name.as_str(), "Pair" | "Bytes") || cg.is_managed_nominal(name))
    {
        let outcome = product::emit(cg, env, owner, value, payload)?;
        // A stopped charge walk retired the transferred share and returned
        // no cold task. Unwind before the caller can publish that placeholder.
        super::after_helper(cg, env)?;
        return Ok(outcome);
    }
    if !request && *payload != CoreType::String {
        return offer_scalar(cg, owner, value, payload, reply);
    }
    let raw = cg
        .context
        .i8_type()
        .ptr_type(inkwell::AddressSpace::default());
    let signature = raw.fn_type(&[raw.into(), raw.into()], false);
    let symbol = if request {
        "opal_std_channel_offer_request"
    } else if reply {
        "opal_std_channel_answer_string"
    } else {
        "opal_std_channel_offer_string"
    };
    let offer = declare(&cg.module, symbol, signature);
    let task = cg
        .builder
        .build_call(offer, &[owner.into(), value.into()], "channel.send")?
        .try_as_basic_value()
        .basic()
        .ok_or_else(|| CodegenError::new("missing cold send frame"))?;
    Ok(task)
}

/// The runtime initializes the out slot on both paths. Reassemble the
/// language's checked result without a platform-specific C aggregate ABI.
fn clone_sender<'ctx>(
    cg: &CodegenContext<'ctx>,
    owner: BasicValueEnum<'ctx>,
) -> Result<BasicValueEnum<'ctx>, CodegenError> {
    let b = &cg.builder;
    let raw = cg
        .context
        .i8_type()
        .ptr_type(inkwell::AddressSpace::default());
    let slot = b.build_alloca(raw, "sender.clone")?;
    let signature = raw.fn_type(&[raw.into(), slot.get_type().into()], false);
    let clone = declare(&cg.module, "opal_std_channel_copy_sender", signature);
    let error = b
        .build_call(clone, &[owner.into(), slot.into()], "clone.error")?
        .try_as_basic_value()
        .basic()
        .ok_or_else(|| CodegenError::new("missing clone result"))?;
    let packet = cg
        .context
        .struct_type(&[raw.into(), raw.into()], false)
        .const_zero();
    let result =
        b.build_insert_value(packet, b.build_load(slot, "sender.new")?, 0, "clone.value")?;
    Ok(b.build_insert_value(result, error, 1, "clone.checked")?
        .into_struct_value()
        .into())
}

/// A scalar has no indirect storage and no drop visitor. Use the target
/// layout (including i1 storage and zero-byte unit), not the literal's
/// inferred default width. Only checked literals may change integer width.
fn offer_scalar<'ctx>(
    cg: &CodegenContext<'ctx>,
    owner: BasicValueEnum<'ctx>,
    value: BasicValueEnum<'ctx>,
    payload: &CoreType,
    reply: bool,
) -> Result<BasicValueEnum<'ctx>, CodegenError> {
    use inkwell::types::BasicType;
    let ty = crate::codegen::types::core_type_to_llvm(cg.context, payload);
    if !ty.is_int_type() && !ty.is_float_type() && *payload != CoreType::Unit {
        return Err(CodegenError::new(format!(
            "missing channel payload adapter for {payload:?}"
        )));
    }
    let b = &cg.builder;
    let stored = if ty == value.get_type() {
        value
    } else if ty.is_int_type() && value.is_int_value() {
        b.build_int_cast_sign_flag(
            value.into_int_value(),
            ty.into_int_type(),
            crate::codegen::types::is_signed_core_type(payload),
            "message.width",
        )?
        .into()
    } else {
        return Err(CodegenError::new("inconsistent scalar message type"));
    };
    let slot = b.build_alloca(ty, "message.slot")?;
    b.build_store(slot, stored)?;
    let raw = cg
        .context
        .i8_type()
        .ptr_type(inkwell::AddressSpace::default());
    let source = b.build_pointer_cast(slot, raw, "message.source")?;
    let size = ty
        .size_of()
        .ok_or_else(|| CodegenError::new("unsized message"))?;
    let word = size.get_type();
    let visitor = cg
        .context
        .void_type()
        .fn_type(&[raw.into()], false)
        .ptr_type(inkwell::AddressSpace::default());
    if reply {
        let signature = raw.fn_type(
            &[raw.into(), raw.into(), word.into(), visitor.into()],
            false,
        );
        let answer = declare(&cg.module, "opal_std_channel_answer", signature);
        return b
            .build_call(
                answer,
                &[
                    owner.into(),
                    source.into(),
                    size.into(),
                    visitor.const_null().into(),
                ],
                "reply.error",
            )?
            .try_as_basic_value()
            .basic()
            .ok_or_else(|| CodegenError::new("missing delivery result"));
    }
    let signature = raw.fn_type(
        &[
            raw.into(),
            raw.into(),
            word.into(),
            word.into(),
            visitor.into(),
        ],
        false,
    );
    let offer = declare(&cg.module, "opal_std_channel_offer", signature);
    b.build_call(
        offer,
        &[
            owner.into(),
            source.into(),
            size.into(),
            size.into(),
            visitor.const_null().into(),
        ],
        "channel.send",
    )?
    .try_as_basic_value()
    .basic()
    .ok_or_else(|| CodegenError::new("missing scalar send frame"))
}

/// Methods are the sole non-consuming reads of a lexical endpoint.
pub(in crate::codegen) fn borrow<'ctx>(
    cg: &CodegenContext<'ctx>,
    env: &CodegenEnv<'ctx>,
    receiver: &Expr,
) -> Result<BasicValueEnum<'ctx>, CodegenError> {
    let Expr::Identifier { ref name, .. } = *receiver.direct_callee() else {
        return Err(CodegenError::new("expected a bound endpoint"));
    };
    let binding = env
        .variables
        .get(name)
        .ok_or_else(|| CodegenError::new("missing endpoint owner"))?;
    Ok(cg.builder.build_load(binding.alloca, "channel.borrow")?)
}

/// Match a checked owner by storage type, never by method spelling alone.
pub(in crate::codegen) fn closes(env: &CodegenEnv<'_>, callee: &Expr) -> bool {
    let Expr::Member {
        ref object,
        ref member,
        ..
    } = *callee
    else {
        return false;
    };
    let Expr::Identifier { ref name, .. } = *object.direct_callee() else {
        return false;
    };
    env.variables.get(name).is_some_and(|binding| {
        // Iteration registers a synthetic close even for stream types
        // whose public interface does not expose a close method.
        crate::type_system::async_types::channels::close(&binding.core_type, member)
            || crate::type_system::async_types::channels::seal(&binding.core_type, member)
            || (member == "close"
                && crate::type_system::async_types::channels::pull(&binding.core_type).is_some())
    })
}

/// Borrow the lexical share, including a deferred registration's snapshot.
pub(in crate::codegen) fn finish<'ctx>(
    cg: &CodegenContext<'ctx>,
    env: &CodegenEnv<'ctx>,
    callee: &Expr,
) -> Result<BasicValueEnum<'ctx>, CodegenError> {
    let Expr::Member {
        ref object,
        ref member,
        ..
    } = *callee
    else {
        return Err(CodegenError::new("missing close receiver"));
    };
    let owner = borrow(cg, env, object)?;
    let signature = cg
        .context
        .void_type()
        .fn_type(&[owner.get_type().into()], false);
    let symbol = if member == "seal_admission" {
        "opal_std_channel_seal_admission"
    } else {
        "opal_std_channel_finish"
    };
    let close = declare(&cg.module, symbol, signature);
    cg.builder.build_call(close, &[owner.into()], "")?;
    Ok(cg.context.struct_type(&[], false).const_zero().into())
}

/// Resolve the private factory binder, not a name shared with user code.
pub(in crate::codegen) fn factory(env: &CodegenEnv<'_>, callee: &Expr) -> Option<bool> {
    let key = Consumer::lexical_key(callee)?;
    if env.shadows_import(&key) {
        return None;
    }
    let CoreType::Function {
        ref generic_params,
        ref parameters,
        ..
    } = *env.imported_signatures.get(&key)?
    else {
        return None;
    };
    generic_params
        .first()
        .is_some_and(|param| param.name == PAYLOAD)
        .then_some(parameters.is_empty())
}

/// Evaluate capacity before creating either capability. Both owners are
/// initialized before any later poll, or both are null on the failure edge.
pub(in crate::codegen) fn create<'ctx>(
    cg: &CodegenContext<'ctx>,
    env: &mut CodegenEnv<'ctx>,
    args: &[Expr],
    reply: bool,
) -> Result<BasicValueEnum<'ctx>, CodegenError> {
    let word = cg.context.i32_type();
    let capacity = if reply {
        word.const_int(1, false)
    } else {
        let arg = args
            .first()
            .ok_or_else(|| CodegenError::new("missing channel capacity"))?;
        let value =
            crate::codegen::expressions::codegen_expression(cg, env, arg, Some(&CoreType::Int32))?;
        cg.builder.build_int_cast_sign_flag(
            value.into_int_value(),
            word,
            true,
            "channel.capacity",
        )?
    };
    let raw = cg
        .context
        .i8_type()
        .ptr_type(inkwell::AddressSpace::default());
    let packet = cg
        .context
        .struct_type(&[raw.into(), raw.into(), raw.into()], false);
    let storage = cg.builder.build_alloca(packet, "channel.pair")?;
    let mut parameters = vec![storage.get_type().into(), word.into(), word.into()];
    let mut values = vec![
        storage.into(),
        capacity.into(),
        word.const_int(u64::from(reply), false).into(),
    ];
    let symbol = if let Some(arg) = args.get(1) {
        let bytes =
            crate::codegen::expressions::codegen_expression(cg, env, arg, Some(&CoreType::Int32))?;
        let budget = cg.builder.build_int_cast_sign_flag(
            bytes.into_int_value(),
            word,
            true,
            "channel.bytes",
        )?;
        parameters.push(word.into());
        values.push(budget.into());
        "opal_std_channel_create_bounded"
    } else {
        "opal_std_channel_create"
    };
    let signature = cg.context.void_type().fn_type(&parameters, false);
    let open = declare(&cg.module, symbol, signature);
    cg.builder.build_call(open, &values, "")?;
    Ok(cg.builder.build_load(storage, "channel.result")?)
}
