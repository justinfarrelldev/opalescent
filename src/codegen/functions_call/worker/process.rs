//! The parent and child share a linker's allowlist, never function addresses
//! in IPC. Each call site contributes one aligned pointer to a typed descriptor.
use super::{
    AddressSpace, BasicValueEnum, CodegenContext, CodegenError, CoreType, Linkage, PointerValue,
    declare, ordinal, word,
};
use inkwell::values::{BasicValue, IntValue};

/// An async target returns a cold task, not an application packet. Drive it
/// in the child, testing cancellation before touching the result storage.
/// Move the result and clear the published slot before releasing its frame.
pub(super) fn drive<'ctx>(
    cg: &CodegenContext<'ctx>,
    thunk: inkwell::values::FunctionValue<'ctx>,
    value: Option<BasicValueEnum<'ctx>>,
    result: &CoreType,
    errors: &[CoreType],
) -> Result<Option<BasicValueEnum<'ctx>>, CodegenError> {
    let task = value.ok_or_else(|| CodegenError::new("missing child process root"))?;
    let ctx = cg.context;
    let b = &cg.builder;
    let raw = ctx.i8_type().ptr_type(AddressSpace::default());
    let args = &[raw.into()];
    let action = ctx.void_type().fn_type(args, false);
    let release = declare(&cg.module, "opal_async_release", action);
    b.build_call(
        declare(&cg.module, "opal_async_run", action),
        &[task.into()],
        "",
    )?;
    let check = declare(
        &cg.module,
        "opal_async_child_cancelled",
        ctx.i32_type().fn_type(args, false),
    );
    let cancelled = b
        .build_call(check, &[task.into()], "child.cancelled")?
        .try_as_basic_value()
        .basic()
        .ok_or_else(|| CodegenError::new("missing child status"))?
        .into_int_value();
    let stopped = ctx.append_basic_block(thunk, "child.stopped");
    let ready = ctx.append_basic_block(thunk, "child.ready");
    b.build_conditional_branch(
        b.build_int_compare(
            inkwell::IntPredicate::EQ,
            cancelled,
            ctx.i32_type().const_zero(),
            "child.ok",
        )?,
        ready,
        stopped,
    )?;
    b.position_at_end(stopped);
    b.build_call(release, &[task.into()], "")?;
    b.build_return(None)?;
    b.position_at_end(ready);
    let output = crate::codegen::functions_call::build_function_type(
        cg,
        &[],
        core::slice::from_ref(result),
        errors,
    )?
    .get_return_type();
    let moved = if let Some(ty) = output {
        let take = declare(&cg.module, "opal_async_take", raw.fn_type(args, false));
        let slot = b
            .build_call(take, &[task.into()], "child.packet")?
            .try_as_basic_value()
            .basic()
            .ok_or_else(|| CodegenError::new("missing isolated result"))?
            .into_pointer_value();
        let ptr = b.build_pointer_cast(
            slot,
            inkwell::types::BasicType::ptr_type(&ty, AddressSpace::default()),
            "child.output",
        )?;
        Some(crate::codegen::suspension::captures::take(
            cg,
            ptr,
            "child.transfer",
        )?)
    } else {
        None
    };
    b.build_call(release, &[task.into()], "")?;
    Ok(moved)
}

/// Stable tags in `opal_isolated_value.h`, independent of LLVM widths.
fn tag(ty: &CoreType) -> Result<u8, CodegenError> {
    Ok(match *ty {
        CoreType::Unit => 1,
        CoreType::Boolean => 2,
        CoreType::Int8 => 3,
        CoreType::Int16 => 4,
        CoreType::Int32 => 5,
        CoreType::Int64 => 6,
        CoreType::UInt8 => 7,
        CoreType::UInt16 => 8,
        CoreType::UInt32 => 9,
        CoreType::UInt64 => 10,
        CoreType::Float32 => 11,
        CoreType::Float64 => 12,
        CoreType::String => 13,
        _ => return Err(CodegenError::new("unsupported process wire value")),
    })
}

/// Retain the section slot itself as a call operand so LLVM cannot discard
/// the registration or fold identical descriptors from different callers.
fn register<'ctx>(
    cg: &CodegenContext<'ctx>,
    entry: PointerValue<'ctx>,
    tags: PointerValue<'ctx>,
    legacy: PointerValue<'ctx>,
    count: IntValue<'ctx>,
    result: IntValue<'ctx>,
) -> Result<BasicValueEnum<'ctx>, CodegenError> {
    let ctx = cg.context;
    let raw = tags.get_type();
    let descriptor = ctx.const_struct(
        &[
            entry.into(),
            tags.into(),
            legacy.into(),
            count.into(),
            result.into(),
        ],
        false,
    );
    let record = cg
        .module
        .add_global(descriptor.get_type(), None, "__opal.process.entry");
    record.set_initializer(&descriptor);
    record.set_constant(true);
    record.set_linkage(Linkage::Internal);
    let slot = cg.module.add_global(raw, None, "__opal.process.slot");
    slot.set_initializer(&record.as_pointer_value().const_cast(raw));
    slot.set_linkage(Linkage::Internal);
    slot.set_constant(true);
    slot.set_alignment(8);
    if cg.target.platform == crate::build_system::targets::Platform::Linux {
        slot.set_section(Some("opal_process_entries"));
    }
    let lookup = declare(
        &cg.module,
        "opal_std_process_slot",
        ctx.i32_type().fn_type(&[raw.into()], false),
    );
    cg.builder
        .build_call(
            lookup,
            &[slot.as_pointer_value().const_cast(raw).into()],
            "process.id",
        )?
        .try_as_basic_value()
        .basic()
        .ok_or_else(|| CodegenError::new("missing process entry ID"))
}

/// Retain each managed operand before retiring the provisional call scope.
pub(super) fn capture<'ctx>(
    cg: &CodegenContext<'ctx>,
    entry: PointerValue<'ctx>,
    parameters: &[CoreType],
    result: &CoreType,
    errors: &[CoreType],
    values: Vec<BasicValueEnum<'ctx>>,
) -> Result<BasicValueEnum<'ctx>, CodegenError> {
    let ctx = cg.context;
    let b = &cg.builder;
    let raw = ctx.i8_type().ptr_type(AddressSpace::default());
    let int = ctx.i32_type();
    let count = u32::try_from(parameters.len())
        .map_err(|_overflow| CodegenError::new("too many process inputs"))?;
    let n = int.const_int(u64::from(count), false);
    let output = int.const_int(u64::from(tag(result)?), false);
    let bytes = parameters.iter().map(tag).collect::<Result<Vec<_>, _>>()?;
    let literal = ctx.const_string(&bytes, true);
    let types = cg
        .module
        .add_global(literal.get_type(), None, "__opal.process.tags");
    types.set_initializer(&literal);
    types.set_constant(true);
    types.set_linkage(Linkage::Private);
    let tags = types.as_pointer_value().const_cast(raw);
    let legacy = match *errors {
        [] => raw.const_null(),
        [ref error] => b
            .build_global_string_ptr(&error.to_string(), "process.error")?
            .as_pointer_value(),
        _ => return Err(CodegenError::new("ambiguous process error identity")),
    };
    let id = register(cg, entry, tags, legacy, n, output)?;
    let make = declare(
        &cg.module,
        "opal_std_process_new",
        raw.fn_type(
            &[int.into(), raw.into(), int.into(), int.into(), raw.into()],
            false,
        ),
    );
    let task = b
        .build_call(
            make,
            &[
                id.into(),
                tags.into(),
                n.into(),
                output.into(),
                legacy.into(),
            ],
            "process.cold",
        )?
        .try_as_basic_value()
        .basic()
        .ok_or_else(|| CodegenError::new("missing process task"))?;
    for (index, (value, ty)) in values.into_iter().zip(parameters).enumerate() {
        let (symbol, payload) = if *ty == CoreType::String {
            ("opal_std_process_text", value)
        } else {
            ("opal_std_process_word", word(cg, value, ty)?)
        };
        let abi = ctx
            .void_type()
            .fn_type(&[raw.into(), int.into(), payload.get_type().into()], false);
        b.build_call(
            declare(&cg.module, symbol, abi),
            &[task.into(), ordinal(cg, index)?, payload.into()],
            "",
        )?;
    }
    Ok(task.as_basic_value_enum())
}
