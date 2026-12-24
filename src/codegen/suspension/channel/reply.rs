//! Synchronous one-shot delivery and cold checked receipt use the same
//! owner transfer regardless of local import spelling or specialization.
use super::{CodegenContext, CodegenEnv, CodegenError, Consumer, CoreType, Expr, declare};
use crate::codegen::{
    binding_store, error_abi, expressions, statements::inference, suspension, types,
};
use crate::type_system::async_types::{self, channels};
use inkwell::{AddressSpace, types::BasicType, values::BasicValueEnum};

/// Distinguish a direct delivery from the unique cold observation.
#[derive(Clone, Copy)]
pub(in crate::codegen) enum Operation {
    /// Consumes the sender even if delivery fails.
    Answer,
    /// The receiver moves into the returned cold operation.
    Receive,
}

/// Resolve the compiler-owned response binder. A local shadow is ordinary code.
pub(in crate::codegen) fn operation(env: &CodegenEnv<'_>, callee: &Expr) -> Option<Operation> {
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
    if generic_params.first()?.name != channels::RESPONSE {
        return None;
    }
    Some(if parameters.len() == 2 {
        Operation::Answer
    } else {
        Operation::Receive
    })
}

/// Never use the erased declaration variable as a packet type.
pub(in crate::codegen) fn endpoint<'ctx>(
    cg: &CodegenContext<'ctx>,
    env: &CodegenEnv<'ctx>,
    args: &[Expr],
) -> Option<(CoreType, CoreType)> {
    let ty = inference::infer_core_type_from_expr(cg, env, args.first()?);
    let CoreType::Generic { ref type_args, .. } = ty else {
        return None;
    };
    let item = type_args.first()?.clone();
    Some((ty, item))
}

/// Specialize the response before constructing its start or await visitor.
pub(in crate::codegen) fn result<'ctx>(
    cg: &CodegenContext<'ctx>,
    env: &CodegenEnv<'ctx>,
    args: &[Expr],
    operation: Operation,
) -> Option<CoreType> {
    match operation {
        Operation::Answer => Some(CoreType::Unit),
        Operation::Receive => Some(channels::receive_result(endpoint(cg, env, args)?.1)),
    }
}

/// The first operand remains a provisional owner if the response expression
/// suspends or propagates. The runtime empties its wrapper before cleanup.
pub(in crate::codegen) fn emit<'ctx>(
    cg: &CodegenContext<'ctx>,
    env: &mut CodegenEnv<'ctx>,
    args: &[Expr],
    operation: Operation,
) -> Result<BasicValueEnum<'ctx>, CodegenError> {
    let (ty, item) =
        endpoint(cg, env, args).ok_or_else(|| CodegenError::new("missing reply endpoint type"))?;
    let Some((source, rest)) = args.split_first() else {
        return Err(CodegenError::new("missing reply endpoint"));
    };
    env.enter_operand_scope();
    let owner = expressions::codegen_expression(cg, env, source, Some(&ty))?;
    binding_store::hold_managed_initializer(cg, env, &ty, owner, false)?;
    let output = match operation {
        Operation::Answer => {
            let arg = rest
                .first()
                .ok_or_else(|| CodegenError::new("missing reply value"))?;
            let error = super::deliver(cg, env, owner, arg, &item, true)?;
            error_abi::build_void_error_aggregate(cg, error.into_pointer_value())?.into()
        }
        Operation::Receive => receive(cg, owner, &item)?,
    };
    env.exit_scope_cleanup(cg, &[])?;
    Ok(output)
}

/// Use the target machine's error offset even for narrow scalar responses.
fn receive<'ctx>(
    cg: &CodegenContext<'ctx>,
    owner: BasicValueEnum<'ctx>,
    item: &CoreType,
) -> Result<BasicValueEnum<'ctx>, CodegenError> {
    let promise = channels::receive_result(item.clone());
    let (success, errors) =
        async_types::outcome(&promise).ok_or_else(|| CodegenError::new("missing reply outcome"))?;
    let offset = suspension::supervision::error_offset(cg, success, errors)?;
    let size = types::core_type_to_llvm(cg.context, item)
        .size_of()
        .ok_or_else(|| CodegenError::new("unsized reply"))?;
    let raw = cg.context.i8_type().ptr_type(AddressSpace::default());
    let word = cg.context.i64_type();
    let signature = raw.fn_type(&[raw.into(), size.get_type().into(), word.into()], false);
    let response = declare(&cg.module, "opal_std_channel_response", signature);
    cg.builder
        .build_call(
            response,
            &[
                owner.into(),
                size.into(),
                word.const_int(offset, false).into(),
            ],
            "response",
        )?
        .try_as_basic_value()
        .basic()
        .ok_or_else(|| CodegenError::new("missing cold response"))
}
