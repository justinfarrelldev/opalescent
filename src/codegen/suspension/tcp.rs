//! Lower checked socket methods without consuming the lexical close right.
use crate::ast::Expr;
use crate::codegen::{context::CodegenContext, error::CodegenError, expressions::CodegenEnv};
use inkwell::{AddressSpace, values::BasicValueEnum};

/// The runtime transfers one managed string share independent of listener close.
pub(in crate::codegen) fn address<'ctx>(
    cg: &CodegenContext<'ctx>,
    env: &CodegenEnv<'ctx>,
    callee: &Expr,
) -> Result<BasicValueEnum<'ctx>, CodegenError> {
    let Expr::Member { ref object, .. } = *callee.direct_callee() else {
        return Err(CodegenError::new("missing TCP listener"));
    };
    let listener = super::channel::borrow(cg, env, object)?;
    let raw = cg.context.i8_type().ptr_type(AddressSpace::default());
    let getter = super::declare(
        &cg.module,
        "opal_std_tcp_bound_address",
        raw.fn_type(&[raw.into()], false),
    );
    cg.builder
        .build_call(getter, &[listener.into()], "tcp.address")?
        .try_as_basic_value()
        .basic()
        .ok_or_else(|| CodegenError::new("missing TCP address"))
}
