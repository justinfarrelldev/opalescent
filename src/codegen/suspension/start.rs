//! A start moves the cold frame into the runtime's ordered ownership list.
//! Lexical handles are single-use observation rights, not RC references.
use super::{CodegenContext, CodegenEnv, CodegenError, cold, completed, declare};
use crate::ast::{Expr, StartPolicy};
use crate::codegen::{expressions, functions_call, statements::inference};
use crate::type_system::{async_types, types::CoreType};
use inkwell::{
    AddressSpace,
    module::Linkage,
    types::BasicType,
    values::{BasicValueEnum, PointerValue},
};

/// Attach typed cleanup before the child can run. Never infer ownership
/// from the pointer ABI: string literals, managed arrays and cold results
/// require different destructors despite their identical LLVM types.
pub(super) fn visitor<'ctx>(
    cg: &CodegenContext<'ctx>,
    success: &[CoreType],
    fallible: &[CoreType],
) -> Result<PointerValue<'ctx>, CodegenError> {
    let ctx = cg.context;
    let b = &cg.builder;
    let caller = b
        .get_insert_block()
        .ok_or_else(|| CodegenError::new("missing admission block"))?;
    let raw = ctx.i8_type().ptr_type(AddressSpace::default());
    let ty = ctx.void_type().fn_type(&[raw.into()], false);
    let drop = cg
        .module
        .add_function("__opal.discard.packet", ty, Some(Linkage::Internal));
    b.position_at_end(ctx.append_basic_block(drop, "entry"));
    if let Some(output) =
        functions_call::build_function_type(cg, &[], success, fallible)?.get_return_type()
    {
        let bytes = drop
            .get_first_param()
            .ok_or_else(|| CodegenError::new("missing packet address"))?
            .into_pointer_value();
        let ptr = b.build_pointer_cast(
            bytes,
            output.ptr_type(AddressSpace::default()),
            "result.slot",
        )?;
        let packet = b.build_load(ptr, "result.packet")?;
        completed::dispose_packet(cg, packet, success, !fallible.is_empty(), None)?;
    }
    b.build_return(None)?;
    b.position_at_end(caller);
    Ok(drop.as_global_value().as_pointer_value())
}

/// Choice wrappers normalize short infallible successes to the union ABI.
/// The physical sentinel always comes from the target, not the host.
fn make_batch<'ctx>(
    cg: &CodegenContext<'ctx>,
    mode: async_types::BatchMode,
    ty: &CoreType,
    count: inkwell::values::IntValue<'ctx>,
) -> Result<BasicValueEnum<'ctx>, CodegenError> {
    let ctx = cg.context;
    let ptr = ctx.i8_type().ptr_type(AddressSpace::default());
    let size = ctx.i64_type();
    let flag = ctx.i32_type();
    let call = if mode == async_types::BatchMode::Settle {
        let make = declare(
            &cg.module,
            "opal_async_all_settled",
            ptr.fn_type(&[size.into()], false),
        );
        cg.builder.build_call(make, &[count.into()], "batch")?
    } else {
        let (success, errors) =
            async_types::outcome(ty).ok_or_else(|| CodegenError::new("missing batch layout"))?;
        let machine = cg
            .target_machine
            .as_ref()
            .ok_or_else(|| CodegenError::new("missing batch target"))?;
        let bytes = functions_call::build_function_type(cg, &[], success, &[])?
            .get_return_type()
            .map_or(0, |layout| {
                machine.get_target_data().get_store_size(&layout)
            });
        let offset = if errors.is_empty() {
            bytes
        } else {
            super::supervision::error_offset(cg, success, errors)?
        };
        let nested = matches!(*success, [ref field] if async_types::settlement(field) == Some(async_types::Settlement::Collection));
        let make = declare(
            &cg.module,
            "opal_std_async_choose",
            ptr.fn_type(
                &[
                    size.into(),
                    flag.into(),
                    size.into(),
                    size.into(),
                    flag.into(),
                    flag.into(),
                ],
                false,
            ),
        );
        cg.builder.build_call(
            make,
            &[
                count.into(),
                flag.const_int(
                    match mode {
                        async_types::BatchMode::Settle => 0,
                        async_types::BatchMode::All => 1,
                        async_types::BatchMode::Race => 2,
                        async_types::BatchMode::FirstSuccess => 3,
                    },
                    false,
                )
                .into(),
                size.const_int(bytes, false).into(),
                size.const_int(offset, false).into(),
                flag.const_int(u64::from(!errors.is_empty()), false).into(),
                flag.const_int(u64::from(nested), false).into(),
            ],
            "choice",
        )?
    };
    call.try_as_basic_value()
        .basic()
        .ok_or_else(|| CodegenError::new("missing batch handle"))
}

/// Apply the same move as an array literal, including text nested in inline
/// products. Pointer-backed aggregates already own their own descendants.
fn element_transfer<'ctx>(
    cg: &CodegenContext<'ctx>,
    element: &CoreType,
) -> Result<PointerValue<'ctx>, CodegenError> {
    use crate::codegen::{binding_store, types::core_type_to_llvm};
    fn needs_transfer(ty: &CoreType) -> bool {
        binding_store::uses_string_registry(ty)
            || binding_store::inline_fields(ty)
                .is_some_and(|fields| fields.iter().any(needs_transfer))
    }
    let ctx = cg.context;
    let address = AddressSpace::default();
    let raw = ctx.i8_type().ptr_type(address);
    let signature = ctx.void_type().fn_type(&[raw.into()], false);
    if !needs_transfer(element) {
        return Ok(signature.ptr_type(address).const_null());
    }
    let b = &cg.builder;
    let caller = b
        .get_insert_block()
        .ok_or_else(|| CodegenError::new("missing all construction block"))?;
    let transfer =
        cg.module
            .add_function("__opal.all.own_element", signature, Some(Linkage::Internal));
    b.position_at_end(ctx.append_basic_block(transfer, "entry"));
    let bytes = transfer
        .get_first_param()
        .ok_or_else(|| CodegenError::new("missing element slot"))?
        .into_pointer_value();
    let layout = core_type_to_llvm(ctx, element);
    let slot = b.build_pointer_cast(bytes, layout.ptr_type(address), "element.slot")?;
    let value = b.build_load(slot, "element.value")?;
    let owned = binding_store::aggregate_transfer(cg, element, value)?;
    b.build_store(slot, owned)?;
    b.build_return(None)?;
    b.position_at_end(caller);
    Ok(transfer.as_global_value().as_pointer_value())
}

/// The result packet contains a single array pointer, but each member
/// has the element ABI and potentially a different trailing error offset.
fn configure_all<'ctx>(
    cg: &CodegenContext<'ctx>,
    group: BasicValueEnum<'ctx>,
    ty: &CoreType,
) -> Result<(), CodegenError> {
    use crate::codegen::expressions_array::{array_drop_children_fn_ptr, array_element_layout};
    let (fields, errors) =
        async_types::outcome(ty).ok_or_else(|| CodegenError::new("missing all outcome"))?;
    let [CoreType::Array(ref element)] = *fields else {
        return Ok(());
    };
    let (size, align) = array_element_layout(cg, element)?;
    let drop = array_drop_children_fn_ptr(cg, element)?;
    let transfer = element_transfer(cg, element)?;
    let offset = if errors.is_empty() {
        0
    } else {
        super::supervision::error_offset(cg, core::slice::from_ref(element.as_ref()), errors)?
    };
    let ctx = cg.context;
    let word = ctx.i64_type();
    let signature = ctx.void_type().fn_type(
        &[
            group.get_type().into(),
            size.get_type().into(),
            align.get_type().into(),
            word.into(),
            drop.get_type().into(),
            transfer.get_type().into(),
        ],
        false,
    );
    let configure = declare(&cg.module, "opal_std_async_all_layout", signature);
    cg.builder.build_call(
        configure,
        &[
            group.into(),
            size.into(),
            align.into(),
            word.const_int(offset, false).into(),
            drop.into(),
            transfer.into(),
        ],
        "",
    )?;
    Ok(())
}

/// A single provisional cold owner protects every completed member while
/// later arguments evaluate. A push cannot suspend or fail recoverably.
pub(in crate::codegen) fn batch<'ctx>(
    cg: &CodegenContext<'ctx>,
    env: &mut CodegenEnv<'ctx>,
    args: &[Expr],
    mode: async_types::BatchMode,
) -> Result<BasicValueEnum<'ctx>, CodegenError> {
    let input = args
        .first()
        .and_then(async_types::batches::Input::parse)
        .ok_or_else(|| CodegenError::new("expected batch literal"))?;
    let members = inference::batch_members(env, input)
        .ok_or_else(|| CodegenError::new("missing checked batch member signature"))?;
    let ty = input
        .signature(&members, mode)
        .ok_or_else(|| CodegenError::new("invalid cold member signature"))?;
    let size = |items: &[Expr]| {
        u64::try_from(items.len())
            .map(|len| cg.context.i64_type().const_int(len, false))
            .map_err(|error| {
                CodegenError::new(format!("batch length exceeds runtime capacity: {error}"))
            })
    };
    let first = input.first.members;
    let mut count = size(first)?;
    let selection = if let Some((condition, other)) = input.alternative {
        let value = expressions::codegen_expression(cg, env, condition, Some(&CoreType::Boolean))?;
        let test = crate::codegen::control_flow::coerce_condition_to_i1(cg, env, value)?;
        count = cg
            .builder
            .build_select(test, count, size(other.members)?, "batch.length")?
            .into_int_value();
        Some((test, other.members))
    } else {
        None
    };
    let group = make_batch(cg, mode, &ty, count)?;
    if mode == async_types::BatchMode::All {
        configure_all(cg, group, &ty)?;
    }
    env.enter_operand_scope();
    crate::codegen::binding_store::hold_managed_initializer(cg, env, &ty, group, false)?;
    if let Some((test, other)) = selection {
        let function = expressions::current_function(cg)?;
        let yes = cg.context.append_basic_block(function, "batch.true");
        let no = cg.context.append_basic_block(function, "batch.false");
        let ready = cg.context.append_basic_block(function, "batch.ready");
        let (left, right) = members.split_at(first.len());
        cg.builder.build_conditional_branch(test, yes, no)?;
        for (block, items, types) in [(yes, first, left), (no, other, right)] {
            cg.builder.position_at_end(block);
            // Guard bindings belong to the selected lexical arm, not the
            // provisional group owner which survives the merge.
            let _arm = env.enter_scope();
            push_members(cg, env, group, items, types)?;
            env.exit_scope_cleanup(cg, &[])?;
            cg.builder.build_unconditional_branch(ready)?;
        }
        cg.builder.position_at_end(ready);
    } else {
        push_members(cg, env, group, first, &members)?;
    }
    env.finish_construction(cg)?;
    Ok(group)
}

/// Only the selected prefix belongs to the provisional group at a stop.
fn push_members<'ctx>(
    cg: &CodegenContext<'ctx>,
    env: &mut CodegenEnv<'ctx>,
    group: BasicValueEnum<'ctx>,
    elements: &[Expr],
    members: &[CoreType],
) -> Result<(), CodegenError> {
    let ctx = cg.context;
    let ptr = ctx.i8_type().ptr_type(AddressSpace::default());
    for (item, member) in elements.iter().zip(members) {
        let (success, errors) = async_types::outcome(member)
            .ok_or_else(|| CodegenError::new("missing batch member outcome"))?;
        let dispose = visitor(cg, success, errors)?;
        let child = expressions::codegen_expression(cg, env, item, Some(member))?;
        let signature = ctx.void_type().fn_type(
            &[
                ptr.into(),
                ptr.into(),
                dispose.get_type().into(),
                ctx.i32_type().into(),
            ],
            false,
        );
        let push = declare(&cg.module, "opal_async_batch_push", signature);
        let fallible = ctx
            .i32_type()
            .const_int(u64::from(!errors.is_empty()), false);
        cg.builder.build_call(
            push,
            &[group.into(), child.into(), dispose.into(), fallible.into()],
            "",
        )?;
    }
    Ok(())
}

/// Preserve explicit integer widths during evaluation, then narrow the
/// checker's proven constant or accept a dynamic int32 unchanged.
pub(super) fn milliseconds<'ctx>(
    cg: &CodegenContext<'ctx>,
    env: &mut CodegenEnv<'ctx>,
    duration: &Expr,
) -> Result<inkwell::values::IntValue<'ctx>, CodegenError> {
    let word = cg.context.i32_type();
    if let Some(value) =
        async_types::limits::constant_limit(duration).and_then(|n| i32::try_from(n).ok())
    {
        let magnitude = word.const_int(u64::from(value.unsigned_abs()), false);
        return Ok(if value < 0 {
            magnitude.const_neg()
        } else {
            magnitude
        });
    }
    let value = expressions::codegen_expression(cg, env, duration, Some(&CoreType::Int32))?;
    match value {
        BasicValueEnum::IntValue(ms) if ms.get_type() == word => Ok(ms),
        _ => Err(CodegenError::new("missing checked int32 duration")),
    }
}

/// Construct an unarmed deadline. Keep the transferred child in a real
/// provisional owner while evaluating the duration, which can itself wait
/// or propagate. Its packet visitor remains pinned until observation.
pub(in crate::codegen) fn timeout<'ctx>(
    cg: &CodegenContext<'ctx>,
    env: &mut CodegenEnv<'ctx>,
    args: &[Expr],
) -> Result<BasicValueEnum<'ctx>, CodegenError> {
    let [ref job, ref duration] = *args else {
        return Err(CodegenError::new(
            "timeout requires an operation and duration",
        ));
    };
    let ty = inference::infer_core_type_from_expr(cg, env, job);
    let (success, errors) = async_types::outcome(&ty)
        .ok_or_else(|| CodegenError::new("timeout needs a cold promise"))?;
    let wrapped = async_types::deadline(ty.clone())
        .ok_or_else(|| CodegenError::new("invalid deadline operation"))?;
    let (_, leaves) = async_types::outcome(&wrapped)
        .ok_or_else(|| CodegenError::new("invalid deadline outcome"))?;
    let offset = super::supervision::error_offset(cg, success, leaves)?;
    let machine = cg
        .target_machine
        .as_ref()
        .ok_or_else(|| CodegenError::new("timeout missing target layout"))?;
    let bytes = functions_call::build_function_type(cg, &[], success, &[])?
        .get_return_type()
        .map_or(0, |layout| {
            machine.get_target_data().get_store_size(&layout)
        });
    let dispose = visitor(cg, success, errors)?;
    env.enter_operand_scope();
    let task = expressions::codegen_expression(cg, env, job, Some(&ty))?;
    crate::codegen::binding_store::hold_managed_initializer(cg, env, &ty, task, false)?;
    let ms = milliseconds(cg, env, duration)?;
    let ctx = cg.context;
    let ptr = ctx.i8_type().ptr_type(AddressSpace::default());
    let signature = ptr.fn_type(
        &[
            ptr.into(),
            ctx.i32_type().into(),
            ctx.i64_type().into(),
            ctx.i64_type().into(),
            ctx.i32_type().into(),
            dispose.get_type().into(),
        ],
        false,
    );
    let make = declare(&cg.module, "opal_async_timeout", signature);
    let deadline_task = cg
        .builder
        .build_call(
            make,
            &[
                task.into(),
                ms.into(),
                ctx.i64_type().const_int(bytes, false).into(),
                ctx.i64_type().const_int(offset, false).into(),
                ctx.i32_type()
                    .const_int(u64::from(!errors.is_empty()), false)
                    .into(),
                dispose.into(),
            ],
            "deadline",
        )?
        .try_as_basic_value()
        .basic()
        .ok_or_else(|| CodegenError::new("missing deadline handle"))?;
    env.finish_construction(cg)?;
    Ok(deadline_task)
}

/// Argument evaluation and capture happen before admission. No scheduler
/// checkpoint or child poll may occur between admission and publication.
pub(in crate::codegen) fn emit<'ctx>(
    cg: &CodegenContext<'ctx>,
    env: &mut CodegenEnv<'ctx>,
    operand: &Expr,
    policy: StartPolicy,
) -> Result<BasicValueEnum<'ctx>, CodegenError> {
    let ty = inference::infer_core_type_from_expr(cg, env, operand);
    let (success, errors) = async_types::outcome(&ty)
        .ok_or_else(|| CodegenError::new("start requires a cold operation"))?;
    let task = expressions::codegen_expression(cg, env, operand, Some(&ty))?;
    if policy == StartPolicy::Propagate && !errors.is_empty() {
        super::supervision::attach(cg, env, operand, task, success, errors)?;
    }
    // Admission sites serve ordinary on-demand snapshots as well as native
    // leak reports. The parent pins the label until its child detaches.
    {
        let label = super::supervision::site(cg, env, operand, "start")?;
        let label_abi = cg
            .context
            .void_type()
            .fn_type(&[task.get_type().into(), label.get_type().into()], false);
        let mark = declare(&cg.module, "opal_std_async_creation_site", label_abi);
        cg.builder
            .build_call(mark, &[task.into(), label.into()], "")?;
    }
    let dispose = visitor(cg, success, errors)?;
    let signature = cg
        .context
        .void_type()
        .fn_type(&[task.get_type().into(), dispose.get_type().into()], false);
    let start = declare(&cg.module, "opal_async_start_owned", signature);
    cg.builder
        .build_call(start, &[task.into(), dispose.into()], "")?;
    Ok(task)
}

/// Run before lexical cleanup on a function exit. Empty membership (every
/// normal exit) takes the null edge without yielding. On unwind, disarm all
/// children before joining any; the runtime retains the packet visitor and
/// its provider until disposal. Do not re-enter ordinary cancellation checks
/// during this loop: cancellation has already selected the exit.
pub(in crate::codegen) fn drain(cg: &CodegenContext<'_>) -> Result<(), CodegenError> {
    let ctx = cg.context;
    let b = &cg.builder;
    let raw = ctx.i8_type().ptr_type(AddressSpace::default());
    let action = ctx.void_type().fn_type(&[raw.into()], false);
    let next = declare(&cg.module, "opal_async_join_next", raw.fn_type(&[], false));
    let wait = declare(&cg.module, cold::WAIT, action);
    let dispose = declare(&cg.module, "opal_async_dispose", action);
    let function = expressions::current_function(cg)?;
    let header = ctx.append_basic_block(function, "scope.drain");
    let park = ctx.append_basic_block(function, "scope.join");
    let ready = ctx.append_basic_block(function, "scope.joined");
    let done = ctx.append_basic_block(function, "scope.drained");
    b.build_unconditional_branch(header)?;
    b.position_at_end(header);
    let child = b
        .build_call(next, &[], "scope.child")?
        .try_as_basic_value()
        .basic()
        .ok_or_else(|| CodegenError::new("missing ownership head"))?
        .into_pointer_value();
    b.build_conditional_branch(b.build_is_null(child, "drained")?, done, park)?;
    b.position_at_end(park);
    b.build_call(wait, &[child.into()], "")?;
    b.build_unconditional_branch(ready)?;
    b.position_at_end(ready);
    b.build_call(dispose, &[child.into()], "")?;
    b.build_unconditional_branch(header)?;
    b.position_at_end(done);
    Ok(())
}

/// Preserve child and settlement failure order ahead of the first lexical
/// cleanup failure. Replace the share in place, not the slot registration.
pub(in crate::codegen) fn commit_notes<'ctx>(
    cg: &CodegenContext<'ctx>,
    primary: Option<PointerValue<'ctx>>,
) -> Result<(), CodegenError> {
    let b = &cg.builder;
    if let Some(slot) = primary {
        // An inner exit can have pending siblings even without children.
        // Only an async frame owns the admission list and its reports.
        if !super::needs_frame(expressions::current_function(cg)?) {
            return Ok(());
        }
        let error = b.build_load(slot, "body.error")?.into_pointer_value();
        let owned = super::supervision::attach_joined(cg, error)?;
        b.build_store(slot, owned)?;
    }
    Ok(())
}
