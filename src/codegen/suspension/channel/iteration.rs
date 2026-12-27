//! A receiver is owned outside the loop; only a successful pull initializes
//! an item. Neither the parked child nor the EOF edge owns an item binding.
extern crate alloc;
use super::{CodegenContext, CodegenEnv, CodegenError, CoreType, Expr, declare};
use crate::ast::{AstNode, Stmt};
use crate::codegen::{binding_store, control_flow, expressions, statements, suspension, types};
use inkwell::{AddressSpace, IntPredicate, types::BasicType, values::BasicValueEnum};

/// Only body pulls carry a first-pull bit. It lives in the loop frame,
/// never in a child or the shared exchange, so re-entry cannot resume a
/// previous consumer's abandoned decoder.
struct Source<'ctx> {
    /// Lexically live receiver, listener or scoped exchange.
    owner: BasicValueEnum<'ctx>,
    /// Downloads transfer a separate single-use iterator lease to the loop.
    download: bool,
    /// Initialized on loop entry and cleared before the first wait.
    first: Option<inkwell::values::PointerValue<'ctx>>,
}

/// Pull exactly once per iteration. The ordinary wait marker preserves the
/// same frame ownership checks and cancellation edge as an explicit await.
fn pull<'ctx>(
    cg: &CodegenContext<'ctx>,
    env: &mut CodegenEnv<'ctx>,
    source: &Expr,
    input: &Source<'ctx>,
    slot: inkwell::values::PointerValue<'ctx>,
    item: &CoreType,
    failure: Option<inkwell::values::PointerValue<'ctx>>,
) -> Result<inkwell::values::IntValue<'ctx>, CodegenError> {
    let b = &cg.builder;
    let ctx = cg.context;
    let raw = ctx.i8_type().ptr_type(AddressSpace::default());
    let peer = is_peer(item);
    let mut operands = vec![input.owner.into()];
    let mut types = vec![raw.into()];
    let factory = if input.download {
        "opal_std_download_pull"
    } else if let Some(first) = input.first {
        types.push(ctx.i32_type().into());
        operands.push(b.build_load(first, "body.first")?.into());
        b.build_store(first, ctx.i32_type().const_zero())?;
        "opal_std_http_pull"
    } else if peer {
        "opal_std_tcp_accept"
    } else {
        "opal_std_channel_pull"
    };
    let next = declare(&cg.module, factory, raw.fn_type(&types, false));
    let task = b
        .build_call(next, &operands, "pull")?
        .try_as_basic_value()
        .basic()
        .ok_or_else(|| CodegenError::new("missing channel pull"))?;
    let wait = declare(
        &cg.module,
        suspension::cold::WAIT,
        ctx.void_type().fn_type(&[raw.into()], false),
    );
    let ready = ctx.append_basic_block(expressions::current_function(cg)?, "pull.ready");
    suspension::supervision::record(cg, env, source, true)?;
    b.build_call(wait, &[task.into()], "")?;
    b.build_unconditional_branch(ready)?;
    b.position_at_end(ready);
    suspension::unwind::checkpoint(cg, env, Some(task))?;
    let bytes = types::core_type_to_llvm(ctx, item)
        .size_of()
        .ok_or_else(|| CodegenError::new("unsized channel item"))?;
    let destination = b.build_pointer_cast(slot, raw, "pull.destination")?;
    let word = ctx.i32_type();
    let mut parameters = vec![raw.into(), raw.into(), bytes.get_type().into()];
    let mut arguments = vec![task.into(), destination.into(), bytes.into()];
    let symbol = failure.map_or("opal_std_channel_take_item", |error| {
        parameters.push(error.get_type().into());
        arguments.push(error.into());
        if input.download {
            "opal_std_download_take"
        } else if input.first.is_some() {
            "opal_std_http_take_chunk"
        } else if peer {
            "opal_std_tcp_take_peer"
        } else {
            "opal_std_stream_take_item"
        }
    });
    let take = declare(&cg.module, symbol, word.fn_type(&parameters, false));
    // The adapter releases the child. Save its reporting context first,
    // but never carry it into the next item, EOF cleanup or propagation.
    let reporting = failure
        .map(|error| suspension::completed::reporting_enter(cg, task).map(|prior| (error, prior)))
        .transpose()?;
    let present = b
        .build_call(take, &arguments, "pull.present")?
        .try_as_basic_value()
        .basic()
        .ok_or_else(|| CodegenError::new("missing pull status"))?
        .into_int_value();
    if let Some((error, prior)) = reporting {
        let function = expressions::current_function(cg)?;
        let propagate = ctx.append_basic_block(function, "pull.propagate");
        let success = ctx.append_basic_block(function, "pull.success");
        let value = b.build_load(error, "pull.error")?.into_pointer_value();
        b.build_conditional_branch(b.build_is_null(value, "pull.ok")?, success, propagate)?;
        b.position_at_end(propagate);
        suspension::unwind::failed_pull(cg, env, value, prior)?;
        crate::codegen::functions_call::emit_cleanup_aware_error_return(
            cg,
            env,
            function,
            Some(value),
            &[],
        )?;
        b.position_at_end(success);
        suspension::completed::reporting_leave(cg, prior)?;
    }
    Ok(b.build_int_compare(IntPredicate::NE, present, word.const_zero(), "has.item")?)
}

/// Register the lease in the outer loop scope, not the item scope. It must
/// survive continue, but drain before break, return, propagation or stop.
fn begin_iterator<'ctx>(
    cg: &CodegenContext<'ctx>,
    env: &mut CodegenEnv<'ctx>,
    response: BasicValueEnum<'ctx>,
    ty: &CoreType,
    download: bool,
) -> Result<BasicValueEnum<'ctx>, CodegenError> {
    let (factory, operation) = if download {
        ("opal_std_download_begin", "download_end")
    } else {
        ("opal_std_stream_begin", "stream_end")
    };
    let raw = cg.context.i8_type().ptr_type(AddressSpace::default());
    let begin = declare(&cg.module, factory, raw.fn_type(&[raw.into()], false));
    let lease = cg
        .builder
        .build_call(begin, &[response.into()], "body.lease")?
        .try_as_basic_value()
        .basic()
        .ok_or_else(|| CodegenError::new("missing iterator lease"))?;
    let local = env.next_name(if download {
        "download.iterator"
    } else {
        "stream.iterator"
    });
    bind(cg, env, &local, ty, lease, false)?;
    let binding = env
        .variables
        .get(&local)
        .ok_or_else(|| CodegenError::new("missing iterator slot"))?;
    suspension::ownership::register(cg, binding, operation)?;
    env.register_using_cleanup_obligation(&local, operation, &[], None);
    Ok(lease)
}

/// Only a successful empty pull reaches this edge. A break targets the
/// shared exit directly and must still stop a live producer before joining.
fn branch_on_item<'ctx>(
    cg: &CodegenContext<'ctx>,
    producer: Option<BasicValueEnum<'ctx>>,
    present: inkwell::values::IntValue<'ctx>,
    iteration: inkwell::basic_block::BasicBlock<'ctx>,
    exit: inkwell::basic_block::BasicBlock<'ctx>,
) -> Result<(), CodegenError> {
    let b = &cg.builder;
    let ctx = cg.context;
    if let Some(task) = producer {
        let eof = ctx.append_basic_block(expressions::current_function(cg)?, "stream.exhausted");
        b.build_conditional_branch(present, iteration, eof)?;
        b.position_at_end(eof);
        let mark = declare(
            &cg.module,
            "opal_std_stream_exhausted",
            ctx.void_type().fn_type(&[task.get_type().into()], false),
        );
        b.build_call(mark, &[task.into()], "")?;
        b.build_unconditional_branch(exit)?;
    } else {
        b.build_conditional_branch(present, iteration, exit)?;
    }
    Ok(())
}

/// The receiver close is registered before parking. Break, return, stopped
/// pulls, and native assertions all use ordinary lexical cleanup ordering.
pub(in crate::codegen) fn iterate<'ctx>(
    cg: &CodegenContext<'ctx>,
    env: &mut CodegenEnv<'ctx>,
    name: &str,
    source: &Expr,
    body: &Stmt,
    receiver: &CoreType,
    item: &CoreType,
) -> Result<(), CodegenError> {
    let _scope = env.enter_scope();
    let streaming = crate::type_system::async_types::channels::is_request_body(receiver);
    let download = crate::type_system::async_types::channels::is_download(receiver);
    let mut producer = None;
    let owner = if is_peer(item) || streaming || download {
        let Expr::Member { ref object, .. } = *source.direct_callee() else {
            return Err(CodegenError::new("missing scoped stream owner"));
        };
        let resource = super::borrow(cg, env, object)?;
        if download {
            begin_iterator(cg, env, resource, receiver, true)?
        } else {
            resource
        }
    } else {
        let value = expressions::codegen_expression(cg, env, source, Some(receiver))?;
        let retain = binding_store::result_ownership(cg, env, source, receiver)
            == binding_store::Ownership::Borrowed;
        let local = env.next_name("channel.iterator");
        bind(cg, env, &local, receiver, value, retain)?;
        env.defer_receiver_close(Expr::Identifier {
            name: local,
            span: source.span(),
            id: source.node_id(),
        })?;
        if matches!(*receiver, CoreType::Generic { name: ref kind, .. } if kind == "AsyncStream") {
            let lease = CoreType::Generic {
                name: "$StreamLease".to_owned(),
                type_args: Vec::new(),
            };
            producer = Some(begin_iterator(cg, env, value, &lease, false)?);
        }
        value
    };
    let b = &cg.builder;
    let ctx = cg.context;
    let first = if streaming {
        let bit = b.build_alloca(ctx.i32_type(), "body.initial")?;
        b.build_store(bit, ctx.i32_type().const_int(1, false))?;
        Some(bit)
    } else {
        None
    };
    let input = Source {
        owner,
        download,
        first,
    };
    let function = expressions::current_function(cg)?;
    let header = ctx.append_basic_block(function, "channel.header");
    let iteration = ctx.append_basic_block(function, "channel.item");
    let exit = ctx.append_basic_block(function, "channel.exit");
    let slot = b.build_alloca(types::core_type_to_llvm(ctx, item), "pull.transfer")?;
    let failure = crate::type_system::async_types::channels::pull(receiver)
        .is_some_and(|(_, errors)| !errors.is_empty())
        .then(|| {
            b.build_alloca(
                ctx.i8_type().ptr_type(AddressSpace::default()),
                "pull.failure",
            )
        })
        .transpose()?;
    b.build_unconditional_branch(header)?;
    b.position_at_end(header);
    suspension::loop_checkpoint(cg, env)?;
    let present = pull(cg, env, source, &input, slot, item, failure)?;
    branch_on_item(cg, producer, present, iteration, exit)?;
    b.position_at_end(iteration);
    let depth = env.current_scope_depth();
    let _iteration_scope = env.enter_scope();
    let value = suspension::captures::take(cg, slot, "pull.value")?;
    bind(cg, env, name, item, value, false)?;
    if is_peer(item) {
        let binding = env
            .variables
            .get(name)
            .ok_or_else(|| CodegenError::new("missing accepted peer"))?;
        suspension::ownership::register(cg, binding, "tcp_close")?;
        env.register_using_cleanup_obligation(name, "tcp_close", &["TcpCloseError"], None);
    }
    suspension::loop_checkpoint(cg, env)?;
    control_flow::emit_loop_body_with_targets(cg, env, body, header, exit, depth, &[], &[])?;
    if b.get_insert_block()
        .is_some_and(|block| block.get_terminator().is_none())
    {
        env.exit_scope_cleanup(cg, &[])?;
        b.build_unconditional_branch(header)?;
    } else {
        statements::unwind_scope_without_cleanup(env);
    }
    b.position_at_end(exit);
    env.exit_scope_cleanup(cg, &[])?;
    suspension::loop_checkpoint(cg, env)
}

/// Only the runtime-owned connection layout has a per-item close obligation.
fn is_peer(item: &CoreType) -> bool {
    matches!(*item, CoreType::Generic { ref name, .. } if name == crate::type_system::async_types::TCP_CONNECTION)
}

/// Publish the slot only on the path that acquired the share.
fn bind<'ctx>(
    cg: &CodegenContext<'ctx>,
    env: &mut CodegenEnv<'ctx>,
    name: &str,
    ty: &CoreType,
    value: BasicValueEnum<'ctx>,
    retain: bool,
) -> Result<(), CodegenError> {
    env.prepare_binding_shadow(name);
    env.variables.insert(
        name.to_owned(),
        expressions::VariableBinding {
            alloca: cg.builder.build_alloca(value.get_type(), name)?,
            core_type: ty.clone(),
            length: None,
            capacity: None,
            is_mutable: false,
        },
    );
    env.register_scope_binding(name);
    binding_store::initialize_binding_value(cg, env, name, value, "channel.init", retain)
}
