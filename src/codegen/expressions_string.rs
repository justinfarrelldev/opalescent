extern crate alloc;

use crate::ast::{Expr, StringPart};
use crate::codegen::context::CodegenContext;
use crate::codegen::error::CodegenError;
use crate::codegen::expressions::{CodegenEnv, codegen_expression};
use crate::codegen::string_ownership::declare_or_get_opal_string_alloc;
use crate::type_system::types::CoreType;
use alloc::string::String;
use alloc::vec::Vec;
use inkwell::AddressSpace;
use inkwell::values::{
    BasicMetadataValueEnum, BasicValue, BasicValueEnum, FunctionValue, PointerValue,
};

/// Lower interpolation to a literal constant, a cancellable helper scan,
/// or ordinary dynamically sized `snprintf`.
pub fn codegen_string_interpolation<'context>(
    codegen_context: &CodegenContext<'context>,
    env: &mut CodegenEnv<'context>,
    parts: &[StringPart],
) -> Result<BasicValueEnum<'context>, CodegenError> {
    codegen_string_interpolation_reusing(codegen_context, env, parts, None)
}

/// Fill an exact-sized buffer, optionally reusing a dead string owner.
pub(crate) fn codegen_string_interpolation_reusing<'context>(
    codegen_context: &CodegenContext<'context>,
    env: &mut CodegenEnv<'context>,
    parts: &[StringPart],
    reuse_slot: Option<&[PointerValue<'context>]>,
) -> Result<BasicValueEnum<'context>, CodegenError> {
    if let Some(literal_text) = interpolation_literal_only(parts) {
        let ptr = codegen_context
            .builder
            .build_global_string_ptr(literal_text.as_str(), &env.next_name("interp.literal"))?
            .as_pointer_value();
        return Ok(ptr.as_basic_value_enum());
    }

    // Pointer operands are read during both formatting passes. Hold them across
    // later operand effects and across the decision to recycle the old slot.
    env.enter_operand_scope();
    let mut format_text = String::new();
    let mut format_args: Vec<BasicMetadataValueEnum<'context>> = Vec::new();

    for part in parts {
        match *part {
            StringPart::Literal(ref text) => {
                format_text.push_str(escape_printf_literal(text).as_str());
            }
            StringPart::Expression(ref expr) => {
                let value = codegen_expression(codegen_context, env, expr, None)?;
                let lowered = lower_interpolation_argument(
                    codegen_context,
                    env,
                    expr,
                    value,
                    &mut format_text,
                )?;
                format_args.push(lowered.into());
            }
        }
    }

    let format_ptr = codegen_context
        .builder
        .build_global_string_ptr(format_text.as_str(), &env.next_name("interp.fmt"))?
        .as_pointer_value();
    if super::suspension::is_helper(super::expressions::current_function(codegen_context)?) {
        let value = codegen_chunked_interpolation(codegen_context, env, format_ptr, &format_args)?;
        env.exit_scope_cleanup(codegen_context, &[])?;
        return Ok(value.into());
    }
    let snprintf_function = ensure_snprintf_function(codegen_context);
    let (buffer_ptr, buffer_size) = allocate_interpolation_buffer(
        codegen_context,
        env,
        snprintf_function,
        format_ptr,
        format_args.as_slice(),
        reuse_slot,
    )?;

    let mut call_args = Vec::with_capacity(format_args.len().saturating_add(3_usize));
    call_args.push(buffer_ptr.into());
    call_args.push(buffer_size.into());
    call_args.push(format_ptr.into());
    call_args.extend(format_args);

    let _snprintf_call = codegen_context.builder.build_call(
        snprintf_function,
        call_args.as_slice(),
        &env.next_name("interp.snprintf"),
    )?;

    env.exit_scope_cleanup(codegen_context, &[])?;
    Ok(buffer_ptr.as_basic_value_enum())
}

/// A cancellable helper must keep the old donor and every held operand
/// intact through both passes. The runtime retires a private partial buffer
/// before returning a stop; the existing lexical unwind releases the inputs.
fn codegen_chunked_interpolation<'ctx>(
    ctx: &CodegenContext<'ctx>,
    env: &mut CodegenEnv<'ctx>,
    format: PointerValue<'ctx>,
    operands: &[BasicMetadataValueEnum<'ctx>],
) -> Result<PointerValue<'ctx>, CodegenError> {
    use super::suspension::{after_helper, declare, scans::poll_callback};
    let poll = poll_callback(ctx);
    let text = format.get_type();
    let signature = text.fn_type(&[text.into(), poll.get_type().into()], true);
    let interpolate = declare(
        &ctx.module,
        "opal_std_string_interpolate_chunked",
        signature,
    );
    let mut args = vec![format.into(), poll.into()];
    args.extend_from_slice(operands);
    let call = ctx
        .builder
        .build_call(interpolate, &args, &env.next_name("interp.scan"))?;
    after_helper(ctx, env)?;
    let value = call
        .try_as_basic_value()
        .basic()
        .ok_or_else(|| CodegenError::new("chunked interpolation returned void"))?
        .into_pointer_value();
    super::rc_emitter::RcEmitter::new(&ctx.builder, &ctx.module).require_allocation(value)?;
    Ok(value)
}

/// Performs the first `snprintf` sizing pass and allocates a sufficiently sized
/// heap buffer (including trailing NUL) for interpolation output.
fn allocate_interpolation_buffer<'context>(
    codegen_context: &CodegenContext<'context>,
    env: &mut CodegenEnv<'context>,
    snprintf_function: FunctionValue<'context>,
    format_ptr: PointerValue<'context>,
    format_args: &[BasicMetadataValueEnum<'context>],
    reuse_slot: Option<&[PointerValue<'context>]>,
) -> Result<(PointerValue<'context>, inkwell::values::IntValue<'context>), CodegenError> {
    let i8_ptr_type = codegen_context
        .context
        .i8_type()
        .ptr_type(AddressSpace::default());
    let null_buffer = i8_ptr_type.const_null();
    let mut size_call_args = Vec::with_capacity(format_args.len().saturating_add(3_usize));
    size_call_args.push(null_buffer.into());
    size_call_args.push(codegen_context.context.i64_type().const_zero().into());
    size_call_args.push(format_ptr.into());
    size_call_args.extend(format_args.iter().copied());
    let required_length = codegen_context
        .builder
        .build_call(
            snprintf_function,
            size_call_args.as_slice(),
            &env.next_name("interp.snprintf.size"),
        )?
        .try_as_basic_value()
        .basic()
        .ok_or_else(|| CodegenError::new("snprintf returned void".to_owned()))?
        .into_int_value();
    let is_negative_required_length = codegen_context.builder.build_int_compare(
        inkwell::IntPredicate::SLT,
        required_length,
        codegen_context.context.i32_type().const_zero(),
        &env.next_name("interp.snprintf.neg"),
    )?;
    let clamped_required_length = codegen_context
        .builder
        .build_select(
            is_negative_required_length,
            codegen_context.context.i32_type().const_zero(),
            required_length,
            &env.next_name("interp.snprintf.clamp"),
        )?
        .into_int_value();
    let non_negative_required_length = codegen_context.builder.build_int_s_extend(
        clamped_required_length,
        codegen_context.context.i64_type(),
        &env.next_name("interp.snprintf.i64"),
    )?;
    let buffer_size = codegen_context.builder.build_int_add(
        non_negative_required_length,
        codegen_context.context.i64_type().const_int(1_u64, false),
        &env.next_name("interp.snprintf.size_plus_nul"),
    )?;
    let buffer_call = if let Some(slot) = reuse_slot {
        let previous = super::reuse::take_donor(codegen_context, slot, true, Some(buffer_size))?;
        let symbol = "opal_string_alloc_reusing";
        let function = codegen_context
            .module
            .get_function(symbol)
            .unwrap_or_else(|| {
                let function_type = i8_ptr_type.fn_type(
                    &[
                        i8_ptr_type.into(),
                        codegen_context.context.i64_type().into(),
                    ],
                    false,
                );
                codegen_context
                    .module
                    .add_function(symbol, function_type, None)
            });
        codegen_context.builder.build_call(
            function,
            &[previous.into(), buffer_size.into()],
            &env.next_name("interp.reuse"),
        )?
    } else {
        let function = declare_or_get_opal_string_alloc(codegen_context);
        codegen_context.builder.build_call(
            function,
            &[buffer_size.into()],
            &env.next_name("interp.buf"),
        )?
    };
    let buffer_ptr: PointerValue<'context> = buffer_call
        .try_as_basic_value()
        .basic()
        .ok_or_else(|| CodegenError::new("opal_string_alloc returned void".to_owned()))?
        .into_pointer_value();
    super::rc_emitter::RcEmitter::new(&codegen_context.builder, &codegen_context.module)
        .require_allocation(buffer_ptr)?;
    Ok((buffer_ptr, buffer_size))
}

/// Returns Some(concatenated text) if all parts are literal strings, or None if any expression parts exist.
fn interpolation_literal_only(parts: &[StringPart]) -> Option<String> {
    let mut output = String::new();
    for part in parts {
        match *part {
            StringPart::Literal(ref text) => output.push_str(text),
            StringPart::Expression(_) => return None,
        }
    }
    Some(output)
}

/// Escapes percent signs to double-percents so literal text can safely be used in printf-family format strings.
fn escape_printf_literal(text: &str) -> String {
    let mut escaped = String::new();
    for ch in text.chars() {
        if ch == '%' {
            escaped.push('%');
            escaped.push('%');
        } else {
            escaped.push(ch);
        }
    }
    escaped
}

/// Coerces a codegen'd expression value to a printf-compatible argument type,
/// appending the appropriate format specifier to `format_text`.
fn lower_interpolation_argument<'context>(
    codegen_context: &CodegenContext<'context>,
    env: &mut CodegenEnv<'context>,
    expr: &Expr,
    value: BasicValueEnum<'context>,
    format_text: &mut String,
) -> Result<BasicValueEnum<'context>, CodegenError> {
    if value.is_pointer_value() {
        format_text.push_str("%s");
        let borrowed = crate::codegen::binding_store::value_expr_is_borrowed(env, expr);
        crate::codegen::binding_store::hold_managed_initializer(
            codegen_context,
            env,
            &CoreType::String,
            value,
            borrowed,
        )?;
        return Ok(value);
    }

    if value.is_int_value() {
        let int_value = value.into_int_value();
        let bit_width = int_value.get_type().get_bit_width();
        if bit_width == 1_u32 {
            format_text.push_str("%d");
            let widened = codegen_context.builder.build_int_z_extend(
                int_value,
                codegen_context.context.i32_type(),
                &env.next_name("interp.bool.i32"),
            )?;
            return Ok(widened.as_basic_value_enum());
        }

        format_text.push_str("%lld");
        let lowered = match bit_width.cmp(&64_u32) {
            core::cmp::Ordering::Less
                if bit_width == 8
                    && crate::codegen::statements::inference::infer_core_type_from_expr(
                        codegen_context,
                        env,
                        expr,
                    ) == CoreType::UInt8 =>
            {
                codegen_context.builder.build_int_z_extend(
                    int_value,
                    codegen_context.context.i64_type(),
                    &env.next_name("interp.byte.i64"),
                )?
            }
            core::cmp::Ordering::Less => codegen_context.builder.build_int_s_extend(
                int_value,
                codegen_context.context.i64_type(),
                &env.next_name("interp.int.i64"),
            )?,
            core::cmp::Ordering::Greater => codegen_context.builder.build_int_truncate(
                int_value,
                codegen_context.context.i64_type(),
                &env.next_name("interp.int.i64"),
            )?,
            core::cmp::Ordering::Equal => int_value,
        };
        return Ok(lowered.as_basic_value_enum());
    }

    if value.is_float_value() {
        format_text.push_str("%f");
        let float_value = value.into_float_value();
        let bit_width = float_value.get_type().get_bit_width();
        let lowered = match bit_width.cmp(&64_u32) {
            core::cmp::Ordering::Less => codegen_context.builder.build_float_ext(
                float_value,
                codegen_context.context.f64_type(),
                &env.next_name("interp.float.f64"),
            )?,
            core::cmp::Ordering::Greater => codegen_context.builder.build_float_trunc(
                float_value,
                codegen_context.context.f64_type(),
                &env.next_name("interp.float.f64"),
            )?,
            core::cmp::Ordering::Equal => float_value,
        };
        return Ok(lowered.as_basic_value_enum());
    }

    Err(CodegenError::new(String::from(
        "unsupported interpolation expression value type",
    )))
}

/// Declares or retrieves the snprintf external function declaration from the LLVM module.
fn ensure_snprintf_function<'context>(
    codegen_context: &CodegenContext<'context>,
) -> FunctionValue<'context> {
    let i8_ptr_type = codegen_context
        .context
        .i8_type()
        .ptr_type(AddressSpace::default());
    let i32_type = codegen_context.context.i32_type();
    let i64_type = codegen_context.context.i64_type();
    codegen_context.module.get_function("snprintf").map_or_else(
        || {
            let snprintf_type = i32_type.fn_type(
                &[i8_ptr_type.into(), i64_type.into(), i8_ptr_type.into()],
                true,
            );
            codegen_context
                .module
                .add_function("snprintf", snprintf_type, None)
        },
        |existing| existing,
    )
}
