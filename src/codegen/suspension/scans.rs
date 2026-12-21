//! A scalar scan borrows a live receiver and cannot suspend. The C loop
//! stops on an inherited cancellation but never unwinds through native code.
//! Callers must retire unregistered temporaries before `after_helper`.
use super::{CodegenContext, CodegenError, can_unwind, declare};
use crate::codegen::expressions::current_function;
use crate::type_system::types::CoreType;
use inkwell::values::{BasicValueEnum, IntValue, PointerValue};

/// The LLVM symbol identifies the runtime entry, while source parameter
/// modes are keyed by the *local* import name. Check both at resolution.
pub(in crate::codegen) fn standard_count(
    env: &super::CodegenEnv<'_>,
    function: inkwell::values::FunctionValue<'_>,
    binding: &str,
) -> bool {
    function.get_name().to_bytes() == b"string_length"
        && function.count_basic_blocks() == 0
        && !env.source_borrow_modes.contains_key(binding)
}

/// Fallible string scans use explicit packet storage on all targets.
#[derive(Clone, Copy)]
pub(in crate::codegen) enum StringScan {
    /// Encode one component without interpreting URI delimiters.
    Uri,
    /// Copy the selected span.
    Extract,
    /// Replace an empty span.
    Insert,
    /// Replace with an empty string.
    Delete,
    /// Replace a span with another string.
    Replace,
}

impl StringScan {
    /// Recognize actual runtime bindings, including local aliases.
    pub(in crate::codegen) fn resolve(
        env: &super::CodegenEnv<'_>,
        function: inkwell::values::FunctionValue<'_>,
        callee: &crate::ast::Expr,
    ) -> Option<Self> {
        let crate::ast::Expr::Identifier { ref name, .. } = *callee.direct_callee() else {
            return None;
        };
        if function.count_basic_blocks() != 0 || env.source_borrow_modes.contains_key(name) {
            return None;
        }
        match function.get_name().to_bytes() {
            b"opal_std_uri_encode_component" => Some(Self::Uri),
            b"string_extract_range" => Some(Self::Extract),
            b"string_insert_at" => Some(Self::Insert),
            b"string_delete_range" => Some(Self::Delete),
            b"string_replace_range" => Some(Self::Replace),
            _ => None,
        }
    }

    /// Normalize the interval once, after lowering operands in source order.
    pub(in crate::codegen) fn emit<'ctx>(
        self,
        ctx: &CodegenContext<'ctx>,
        args: &[inkwell::values::BasicMetadataValueEnum<'ctx>],
    ) -> Result<BasicValueEnum<'ctx>, CodegenError> {
        let raw = ctx
            .context
            .i8_type()
            .ptr_type(inkwell::AddressSpace::default());
        let word = ctx.context.i64_type();
        let packet = ctx.context.struct_type(&[raw.into(), raw.into()], false);
        let out = ctx.builder.build_alloca(packet, "scan.packet")?;
        let poll = poll_callback(ctx);
        if let (Self::Uri, &[text]) = (self, args) {
            let signature = ctx.context.void_type().fn_type(
                &[out.get_type().into(), raw.into(), poll.get_type().into()],
                false,
            );
            let scan = declare(
                &ctx.module,
                "opal_std_uri_encode_component_chunked",
                signature,
            );
            ctx.builder
                .build_call(scan, &[out.into(), text, poll.into()], "")?;
            return Ok(ctx.builder.build_load(out, "uri.result")?);
        }
        let signature = ctx.context.void_type().fn_type(
            &[
                out.get_type().into(),
                raw.into(),
                word.into(),
                word.into(),
                raw.into(),
                poll.get_type().into(),
            ],
            false,
        );
        let scan = declare(&ctx.module, "opal_std_string_range_chunked", signature);
        let (text, first, last, replacement) = match (self, args) {
            (Self::Extract, &[text, first, last]) => (text, first, last, raw.const_null().into()),
            (Self::Insert, &[text, first, added]) => (text, first, first, added),
            (Self::Delete, &[text, first, last]) => {
                let empty = ctx.builder.build_global_string_ptr("", "range.empty")?;
                (text, first, last, empty.as_pointer_value().into())
            }
            (Self::Replace, &[text, first, last, added]) => (text, first, last, added),
            _ => return Err(CodegenError::new("invalid range operation arguments")),
        };
        ctx.builder.build_call(
            scan,
            &[out.into(), text, first, last, replacement, poll.into()],
            "",
        )?;
        Ok(ctx.builder.build_load(out, "range.result")?)
    }
}

/// Passing the poll explicitly keeps the standalone string runtime independent
/// of the executor and lets virtual tests expire a particular scan chunk.
fn poll_callback<'ctx>(ctx: &CodegenContext<'ctx>) -> PointerValue<'ctx> {
    let signature = ctx.context.i32_type().fn_type(&[], false);
    declare(&ctx.module, "opal_async_helper_poll", signature)
        .as_global_value()
        .as_pointer_value()
}

/// The caller already checked the scalar index and rooted its receiver.
/// A stopped seek returns null, never a partially allocated scalar.
pub(in crate::codegen) fn string_index<'ctx>(
    ctx: &CodegenContext<'ctx>,
    env: &mut super::CodegenEnv<'ctx>,
    text: PointerValue<'ctx>,
    index: IntValue<'ctx>,
    name: &str,
) -> Result<BasicValueEnum<'ctx>, CodegenError> {
    let poll = poll_callback(ctx);
    let signature = text.get_type().fn_type(
        &[
            text.get_type().into(),
            index.get_type().into(),
            poll.get_type().into(),
        ],
        false,
    );
    let seek = declare(&ctx.module, "opal_std_string_index_chunked", signature);
    let result = ctx.builder.build_call(
        seek,
        &[text.into(), index.into(), poll.into()],
        &env.next_name(name),
    )?;
    super::after_helper(ctx, env)?;
    result
        .try_as_basic_value()
        .basic()
        .ok_or_else(|| CodegenError::new("string_index returned no value"))
}

/// Select the poll-free ABI for ordinary functions and a bounded scan for
/// scheduler-reachable code. Both return the same Unicode scalar count.
pub(in crate::codegen) fn string_length<'ctx>(
    ctx: &CodegenContext<'ctx>,
    receiver: BasicValueEnum<'ctx>,
) -> Result<BasicValueEnum<'ctx>, CodegenError> {
    emit_length(ctx, receiver, can_unwind(current_function(ctx)?))
}

/// Emit the scan itself without choosing an unwind owner in the callee.
fn emit_length<'ctx>(
    ctx: &CodegenContext<'ctx>,
    receiver: BasicValueEnum<'ctx>,
    scheduled: bool,
) -> Result<BasicValueEnum<'ctx>, CodegenError> {
    let result = if scheduled {
        let poll = poll_callback(ctx);
        let signature = ctx
            .context
            .i64_type()
            .fn_type(&[receiver.get_type().into(), poll.get_type().into()], false);
        let scan = declare(&ctx.module, "opal_std_string_length_chunked", signature);
        ctx.builder
            .build_call(scan, &[receiver.into(), poll.into()], "string.length")?
    } else {
        let function =
            crate::codegen::functions_stdlib::declare_stdlib_function(ctx, "string_length")
                .ok_or_else(|| CodegenError::new("string_length declaration missing"))?;
        ctx.builder
            .build_call(function, &[receiver.into()], "string.length")?
    };
    result
        .try_as_basic_value()
        .basic()
        .ok_or_else(|| CodegenError::new("string_length returned no value"))
}

/// A cached module value can be constructed outside any scheduler. Choose
/// its implementation when invoked, not when its address was first taken.
/// Only the canonical standard thunk can match; a same-shaped source helper
/// (including an imported function) retains its exact original dispatch.
pub(in crate::codegen) fn scheduled_target<'ctx>(
    ctx: &CodegenContext<'ctx>,
    signature: &CoreType,
    code: PointerValue<'ctx>,
) -> Result<PointerValue<'ctx>, CodegenError> {
    if !is_count_type(signature) || !can_unwind(current_function(ctx)?) {
        return Ok(code);
    }
    let ordinary = count_callback(ctx, signature, false)?.into_pointer_value();
    let checked = count_callback(ctx, signature, true)?.into_pointer_value();
    let selected = ctx.builder.build_int_compare(
        inkwell::IntPredicate::EQ,
        code,
        ordinary,
        "scalar.standard",
    )?;
    Ok(ctx
        .builder
        .build_select(selected, checked, code, "scalar.target")?
        .into_pointer_value())
}

/// Restrict thunk selection to the exact infallible count signature.
fn is_count_type(signature: &CoreType) -> bool {
    matches!(*signature, CoreType::Function { ref parameters, ref return_types, ref error_types, .. } if *parameters == [CoreType::String] && *return_types == [CoreType::Int64] && error_types.is_empty())
}

/// A standard count borrows its string; only the caller owns the argument
/// and can unwind it. The thunk therefore returns the scan placeholder in
/// the normal success lane and leaves stop delivery to the indirect caller.
pub(in crate::codegen) fn count_callback<'ctx>(
    ctx: &CodegenContext<'ctx>,
    signature: &CoreType,
    scheduled: bool,
) -> Result<BasicValueEnum<'ctx>, CodegenError> {
    use crate::codegen::{functions_call::native::indirect, native_callable, types};
    use inkwell::module::Linkage;
    let CoreType::Function {
        ref parameters,
        ref return_types,
        ref error_types,
        ..
    } = *signature
    else {
        return Err(CodegenError::new("scalar count requires a callback type"));
    };
    if !is_count_type(signature) {
        return Err(CodegenError::new(
            "scalar count callback signature mismatch",
        ));
    }
    let saved = ctx
        .builder
        .get_insert_block()
        .ok_or_else(|| CodegenError::new("missing scalar callback use site"))?;
    let native = native_callable::active(ctx);
    let symbol = match (native, scheduled) {
        (true, true) => "__opal.scalar.count.native.checked",
        (true, false) => "__opal.scalar.count.native",
        (false, true) => "__opal.scalar.count.checked",
        (false, false) => "__opal.scalar.count",
    };
    let erased = types::core_type_to_llvm(ctx.context, signature).into_pointer_type();
    if let Some(existing) = ctx.module.get_function(symbol) {
        return Ok(existing
            .as_global_value()
            .as_pointer_value()
            .const_cast(erased)
            .into());
    }
    let (abi, outcome) = indirect::callback_abi(ctx, parameters, return_types, error_types)?;
    // A cached address and its invocation can live in different objects.
    // Coalesce equivalent definitions so comparison uses one identity.
    let thunk = ctx
        .module
        .add_function(symbol, abi, Some(Linkage::LinkOnceODR));
    ctx.builder
        .position_at_end(ctx.context.append_basic_block(thunk, "entry"));
    let text = thunk
        .get_first_param()
        .ok_or_else(|| CodegenError::new("missing scalar callback argument"))?;
    let count = if scheduled {
        emit_length(ctx, text, true)?
    } else {
        let ty = ctx
            .context
            .i64_type()
            .fn_type(&[text.get_type().into()], false);
        let target = declare(&ctx.module, "opal_std_scalar_count", ty);
        ctx.builder
            .build_call(target, &[text.into()], "scalar.count")?
            .try_as_basic_value()
            .basic()
            .ok_or_else(|| CodegenError::new("scalar count omitted result"))?
    };
    if let Some(outcome) = outcome {
        let result = outcome.build_completed(ctx, Some(count))?;
        ctx.builder.build_return(Some(&result))?;
    } else {
        ctx.builder.build_return(Some(&count))?;
    }
    ctx.builder.position_at_end(saved);
    Ok(thunk
        .as_global_value()
        .as_pointer_value()
        .const_cast(erased)
        .into())
}
