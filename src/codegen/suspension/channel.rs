//! Channel factories use an explicit pair result pointer on every ABI.
use super::{CodegenContext, CodegenEnv, CodegenError, Expr, declare};
use crate::type_system::async_types::{Consumer, channels::PAYLOAD};
use crate::type_system::types::CoreType;
use inkwell::values::BasicValueEnum;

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
    let signature = cg.context.void_type().fn_type(
        &[storage.get_type().into(), word.into(), word.into()],
        false,
    );
    let open = declare(&cg.module, "opal_std_channel_create", signature);
    cg.builder.build_call(
        open,
        &[
            storage.into(),
            capacity.into(),
            word.const_int(u64::from(reply), false).into(),
        ],
        "",
    )?;
    Ok(cg.builder.build_load(storage, "channel.result")?)
}
