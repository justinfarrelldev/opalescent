//! Lower checked socket methods without consuming the lexical close right.
use crate::ast::Expr;
use crate::codegen::{context::CodegenContext, error::CodegenError, expressions::CodegenEnv};
use inkwell::{AddressSpace, values::BasicValueEnum};

/// The cold operation takes its own share before the caller retires any
/// temporary buffer. Neither a read nor a write moves the close authority.
pub(in crate::codegen) fn operation<'ctx>(
    cg: &CodegenContext<'ctx>,
    env: &mut CodegenEnv<'ctx>,
    callee: &Expr,
    args: &[Expr],
) -> Result<BasicValueEnum<'ctx>, CodegenError> {
    use crate::codegen::{binding_store, expressions::codegen_expression};
    use crate::type_system::types::CoreType;
    let Expr::Member {
        ref object,
        ref member,
        ..
    } = *callee.direct_callee()
    else {
        return Err(CodegenError::new("missing scoped peer"));
    };
    let [ref arg] = *args else {
        return Err(CodegenError::new("missing TCP argument"));
    };
    let peer = super::channel::borrow(cg, env, object)?;
    let raw = cg.context.i8_type().ptr_type(AddressSpace::default());
    let read = member == "read_bytes";
    let (symbol, ty) = if read {
        ("opal_std_tcp_read_bytes", CoreType::Int32)
    } else {
        (
            "opal_std_tcp_write_all",
            CoreType::Generic {
                name: "Bytes".to_owned(),
                type_args: Vec::new(),
            },
        )
    };
    let value = codegen_expression(cg, env, arg, Some(&ty))?;
    let value = if read {
        cg.builder
            .build_int_cast(
                value.into_int_value(),
                cg.context.i32_type(),
                "read.maximum",
            )?
            .into()
    } else {
        value
    };
    let factory = super::declare(
        &cg.module,
        symbol,
        raw.fn_type(&[raw.into(), value.get_type().into()], false),
    );
    let task = cg
        .builder
        .build_call(factory, &[peer.into(), value.into()], "tcp.operation")?
        .try_as_basic_value()
        .basic()
        .ok_or_else(|| CodegenError::new("missing TCP operation"))?;
    if !read
        && binding_store::result_ownership(cg, env, arg, &ty) != binding_store::Ownership::Borrowed
    {
        binding_store::release_binding_value_if_needed(cg, &ty, value, "tcp.write.temporary")?;
    }
    Ok(task)
}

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
