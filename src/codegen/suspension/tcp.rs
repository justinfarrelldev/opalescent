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
    let (receiver, member) = match (member.as_str(), object.direct_callee()) {
        ("read_all", &Expr::Member { ref object, .. }) => (object, "read_all"),
        _ => (object, member.as_str()),
    };
    let (symbol, payload, maximum) = match (member, args) {
        ("begin_response", &[_, _]) => ("opal_std_http_begin_response", None, None),
        ("write_bytes", &[ref data]) if env.batch_layouts.file_method(callee) => {
            ("opal_std_file_write_bytes", Some(data), None)
        }
        ("write_bytes", &[ref data]) => ("opal_std_http_write_bytes", Some(data), None),
        ("read_text", &[]) => ("opal_std_file_read_text", None, None),
        ("write_text", &[ref data]) => ("opal_std_file_write_text", Some(data), None),
        ("finish", &[]) => ("opal_std_http_finish", None, None),
        ("read_all", &[ref size]) => ("opal_std_http_read_all", None, Some(size)),
        ("respond", &[_, _, ref data]) => ("opal_std_http_respond", Some(data), None),
        ("respond", &[_, _, ref data, _, _]) => ("opal_std_http_respond_options", Some(data), None),
        ("read_bytes", &[ref size]) => ("opal_std_tcp_read_bytes", None, Some(size)),
        ("read_frame", &[ref size]) => ("opal_std_tcp_read_frame", None, Some(size)),
        ("write_all", &[ref data]) => ("opal_std_tcp_write_all", Some(data), None),
        ("write_frame", &[ref data, ref size]) => {
            ("opal_std_tcp_write_frame", Some(data), Some(size))
        }
        _ => return Err(CodegenError::new("invalid TCP arguments")),
    };
    let peer = super::channel::borrow(cg, env, receiver)?;
    let raw = cg.context.i8_type().ptr_type(AddressSpace::default());
    let mut signature = vec![raw.into()];
    let mut values = vec![peer.into()];
    // Freeze the first operand before a later maximum can suspend, replace
    // a binding, or propagate. The factory retains its own share on success.
    env.enter_operand_scope();
    if let [ref status, ref media, _, ..] | [ref status, ref media] = *args {
        if member == "begin_response" || member == "respond" {
            let code = codegen_expression(cg, env, status, Some(&CoreType::Int32))?;
            let ty = cg.context.i32_type();
            signature.push(ty.into());
            signature.push(raw.into());
            values.push(
                cg.builder
                    .build_int_cast(code.into_int_value(), ty, "http.status")?
                    .into(),
            );
            let text = binding_store::lower_initializer(cg, env, media, &CoreType::String)?;
            values.push(text.into());
        }
    }
    if let Some(data) = payload {
        let bytes = CoreType::Generic {
            name: "Bytes".to_owned(),
            type_args: Vec::new(),
        };
        let ty = if member == "write_text" {
            &CoreType::String
        } else {
            &bytes
        };
        let value = binding_store::lower_initializer(cg, env, data, ty)?;
        signature.push(value.get_type().into());
        values.push(value.into());
    }
    if let [_, _, _, ref close, ref allow] = *args {
        let flag = codegen_expression(cg, env, close, Some(&CoreType::Boolean))?;
        let ty = cg.context.i32_type();
        signature.push(ty.into());
        signature.push(raw.into());
        values.push(
            cg.builder
                .build_int_z_extend(flag.into_int_value(), ty, "http.close")?
                .into(),
        );
        let method = binding_store::lower_initializer(cg, env, allow, &CoreType::String)?;
        values.push(method.into());
    }
    if let Some(size) = maximum {
        let value = codegen_expression(cg, env, size, Some(&CoreType::Int32))?;
        let ty = cg.context.i32_type();
        signature.push(ty.into());
        values.push(
            cg.builder
                .build_int_cast(value.into_int_value(), ty, "tcp.maximum")?
                .into(),
        );
    }
    let factory = super::declare(&cg.module, symbol, raw.fn_type(&signature, false));
    let task = cg
        .builder
        .build_call(factory, &values, "tcp.operation")?
        .try_as_basic_value()
        .basic()
        .ok_or_else(|| CodegenError::new("missing TCP operation"))?;
    env.exit_scope_cleanup(cg, &[])?;
    Ok(task)
}

/// The control is a non-owning alias nested inside the registered listener
/// scope. Only the original using slot owes a release. Sealing transfers
/// neither reference; the listener must remain alive through handler join.
pub(in crate::codegen) fn shutdown<'ctx>(
    cg: &CodegenContext<'ctx>,
    env: &CodegenEnv<'ctx>,
    callee: &Expr,
    result: &crate::type_system::types::CoreType,
) -> Result<BasicValueEnum<'ctx>, CodegenError> {
    let Expr::Member { ref object, .. } = *callee.direct_callee() else {
        return Err(CodegenError::new("missing TCP shutdown receiver"));
    };
    let listener = super::channel::borrow(cg, env, object)?;
    if *result != crate::type_system::types::CoreType::Unit {
        return Ok(listener);
    }
    let raw = cg.context.i8_type().ptr_type(AddressSpace::default());
    let seal = super::declare(
        &cg.module,
        "opal_std_tcp_stop_accepting",
        raw.fn_type(&[raw.into()], false),
    );
    let failure = cg
        .builder
        .build_call(seal, &[listener.into()], "tcp.seal")?
        .try_as_basic_value()
        .basic()
        .ok_or_else(|| CodegenError::new("missing TCP seal error"))?;
    let packet = crate::codegen::error_abi::build_void_success_aggregate(cg)?;
    Ok(cg
        .builder
        .build_insert_value(packet, failure, 1, "tcp.sealed")?
        .into_struct_value()
        .into())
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
