//! A scalar scan borrows a live receiver and cannot suspend. The C loop
//! stops on an inherited cancellation but never unwinds through native code.
//! Callers must retire unregistered temporaries before `after_helper`.
mod primitive;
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

/// Standard text transformations sharing a string result packet. Keep
/// direct symbol lookup and indirect thunk selection on the same list.
const TEXT_ADAPTERS: [(&str, Scan); 9] = [
    (
        "string_take_prefix",
        Scan::Take("opal_std_string_take_prefix_chunked"),
    ),
    (
        "string_take_suffix",
        Scan::Take("opal_std_string_take_suffix_chunked"),
    ),
    (
        "opal_std_string_to_ascii_lowercase",
        Scan::UnaryText("opal_std_string_to_ascii_lowercase_chunked"),
    ),
    (
        "opal_std_string_to_ascii_uppercase",
        Scan::UnaryText("opal_std_string_to_ascii_uppercase_chunked"),
    ),
    (
        "string_trim_whitespace",
        Scan::UnaryText("opal_std_string_trim_whitespace_chunked"),
    ),
    (
        "opal_std_string_trim_leading_whitespace",
        Scan::UnaryText("opal_std_string_trim_leading_whitespace_chunked"),
    ),
    (
        "opal_std_string_trim_trailing_whitespace",
        Scan::UnaryText("opal_std_string_trim_trailing_whitespace_chunked"),
    ),
    (
        "opal_std_string_strip_prefix",
        Scan::Strip("opal_std_string_strip_prefix_chunked"),
    ),
    (
        "opal_std_string_strip_suffix",
        Scan::Strip("opal_std_string_strip_suffix_chunked"),
    ),
];

/// Signed and unsigned parser thunks are distinct even when the LLVM
/// result widths coincide. Do not select them by the result ABI alone.
const NUMBER_PARSERS: [(&str, Scan); 10] = {
    macro_rules! decimal {
        ($name:literal, $ty:ident) => {
            (
                $name,
                Scan::Number(concat!("opal_std_", $name, "_chunked"), &CoreType::$ty),
            )
        };
    }
    [
        decimal!("string_to_int8", Int8),
        decimal!("string_to_int16", Int16),
        decimal!("string_to_int32", Int32),
        decimal!("string_to_int64", Int64),
        decimal!("string_to_uint8", UInt8),
        decimal!("string_to_uint16", UInt16),
        decimal!("string_to_uint32", UInt32),
        decimal!("string_to_uint64", UInt64),
        decimal!("string_to_float32", Float32),
        decimal!("string_to_float64", Float64),
    ]
};

/// Scalar scans return primitives; fallible scans use explicit packet storage.
#[derive(Clone, Copy, Debug)]
pub(in crate::codegen) enum Scan {
    /// Borrowed buffer predicate, count or search.
    Primitive(&'static str),
    /// Numeric conversion with the original signedness and packet width.
    Number(&'static str, &'static CoreType),
    /// Last matching scalar index or a declared search error.
    FindLast,
    /// Encode one component without interpreting URI delimiters.
    Uri,
    /// Validate and copy a length-delimited UTF-8 buffer.
    Decode,
    /// Copy the UTF-8 representation of language text into an owned packet.
    Encode,
    /// Encode bytes directly to a managed string, without an error packet.
    EncodeHex,
    /// Copy two borrowed buffers into a single private owner.
    Concatenate,
    /// Copy immutable data into a separately counted shared backing.
    ShareBytes,
    /// Copy a checked range with the original signed 32-bit bounds.
    Slice,
    /// Decode hexadecimal pairs into a private Bytes buffer.
    Hex,
    /// Join a borrowed string array without publishing partial output.
    Join,
    /// Normalize a path assembled from a borrowed component array.
    PathJoin,
    /// Compact a single path using the same lexical pass as a join.
    NormalizePath,
    /// Return a managed array with a checked allocation error packet.
    Split,
    /// Recognize CRLF as one delimiter and omit a final empty line.
    SplitLines,
    /// Collapse whitespace runs and omit empty fields.
    SplitWords,
    /// Convert case or trim Unicode whitespace into an owned copy.
    UnaryText(&'static str),
    /// Extract a prefix or suffix by scalar count.
    Take(&'static str),
    /// Strip one literal prefix or suffix into an owned copy.
    Strip(&'static str),
    /// Replace every disjoint literal match in a private result.
    ReplaceAll,
    /// Repeat the source into an unpublished destination.
    Repeat,
    /// Copy the selected span.
    Extract,
    /// Replace an empty span.
    Insert,
    /// Replace with an empty string.
    Delete,
    /// Replace a span with another string.
    Replace,
}

impl Scan {
    /// Select a thunk only for its exact application packet layout.
    fn matches(self, signature: &CoreType) -> bool {
        use CoreType::{Int64 as Index, String as Text};
        let CoreType::Function {
            ref parameters,
            ref return_types,
            ref error_types,
            ..
        } = *signature
        else {
            return false;
        };
        let expected: &[CoreType] = match self {
            Self::Number(_, result) => {
                return *parameters == [Text]
                    && return_types == core::slice::from_ref(result)
                    && !error_types.is_empty();
            }
            Self::FindLast => {
                return *parameters == [Text, Text]
                    && *return_types == [Index]
                    && !error_types.is_empty();
            }
            Self::Primitive(name) => {
                return error_types.is_empty()
                    && primitive::matches(name, parameters, return_types);
            }
            Self::ShareBytes => {
                return *parameters == [crate::standard_helpers::Kind::Bytes.core()]
                    && parameters == return_types
                    && error_types.is_empty();
            }
            Self::Slice | Self::Concatenate => {
                let bytes = crate::standard_helpers::Kind::Bytes.core();
                let slice = matches!(self, Self::Slice);
                return return_types == core::slice::from_ref(&bytes)
                    && error_types.is_empty() != slice
                    && if slice {
                        *parameters == [bytes, CoreType::Int32, CoreType::Int32]
                    } else {
                        *parameters == [bytes.clone(), bytes]
                    };
            }
            Self::EncodeHex => {
                return *parameters == [crate::standard_helpers::Kind::Bytes.core()]
                    && *return_types == [Text]
                    && error_types.is_empty();
            }
            Self::Decode | Self::Encode | Self::Hex => {
                let (bytes, text) = if matches!(self, Self::Hex | Self::Encode) {
                    (return_types, parameters)
                } else {
                    (parameters, return_types)
                };
                return matches!(bytes.as_slice(), &[CoreType::Generic { ref name, ref type_args }] if name == "Bytes" && type_args.is_empty())
                    && *text == [Text]
                    && !error_types.is_empty();
            }
            Self::Split | Self::SplitLines | Self::SplitWords => {
                let inputs = if matches!(self, Self::Split) {
                    &[Text, Text][..]
                } else {
                    &[Text][..]
                };
                return parameters == inputs
                    && *return_types == [CoreType::Array(Box::new(Text))]
                    && !error_types.is_empty();
            }
            Self::Uri | Self::UnaryText(_) => &[Text],
            Self::Join => &[CoreType::Array(Box::new(Text)), Text],
            Self::PathJoin | Self::NormalizePath => {
                let path = CoreType::Generic {
                    name: "FilesystemPath".to_owned(),
                    type_args: Vec::new(),
                };
                return error_types.is_empty()
                    && return_types == core::slice::from_ref(&path)
                    && if matches!(self, Self::NormalizePath) {
                        *parameters == [path]
                    } else {
                        *parameters == [path, CoreType::Array(Box::new(Text))]
                    };
            }
            Self::Strip(_) => &[Text, Text],
            Self::ReplaceAll => &[Text, Text, Text],
            Self::Repeat | Self::Take(_) => &[Text, Index],
            Self::Extract | Self::Delete => &[Text, Index, Index],
            Self::Insert => &[Text, Index, Text],
            Self::Replace => &[Text, Index, Index, Text],
        };
        parameters == expected && *return_types == [Text] && !error_types.is_empty()
    }

    /// Ordinary and array callback calls must apply the same identity and
    /// scheduling checks. A synchronous-only call retains its original ABI.
    pub(in crate::codegen) fn scheduled(
        ctx: &CodegenContext<'_>,
        env: &super::CodegenEnv<'_>,
        function: inkwell::values::FunctionValue<'_>,
        callee: &crate::ast::Expr,
    ) -> Result<Option<Self>, CodegenError> {
        let crate::ast::Expr::Identifier { ref name, .. } = *callee.direct_callee() else {
            return Ok(None);
        };
        if !can_unwind(current_function(ctx)?) {
            return Ok(None);
        }
        Ok(Self::binding(env, function, name))
    }

    /// The same identity check applies when taking a callback address.
    pub(in crate::codegen) fn binding(
        env: &super::CodegenEnv<'_>,
        function: inkwell::values::FunctionValue<'_>,
        name: &str,
    ) -> Option<Self> {
        if function.count_basic_blocks() != 0 || env.source_borrow_modes.contains_key(name) {
            return None;
        }
        match function.get_name().to_bytes() {
            b"opal_std_string_split" => Some(Self::Split),
            b"opal_string_split_lines_managed" => Some(Self::SplitLines),
            b"opal_std_string_split_whitespace" => Some(Self::SplitWords),
            b"opal_std_uri_encode_component" => Some(Self::Uri),
            b"opal_std_bytes_decode_utf8" => Some(Self::Decode),
            b"opal_std_bytes_encode_utf8" => Some(Self::Encode),
            b"bytes_from_hex" => Some(Self::Hex),
            b"bytes_to_hex" => Some(Self::EncodeHex),
            b"bytes_slice" => Some(Self::Slice),
            b"bytes_concatenate" => Some(Self::Concatenate),
            b"opal_std_share_bytes" => Some(Self::ShareBytes),
            b"opal_std_string_repeat" => Some(Self::Repeat),
            b"opal_std_string_replace_all" => Some(Self::ReplaceAll),
            b"string_join" => Some(Self::Join),
            b"join_path_components" => Some(Self::PathJoin),
            b"normalize_path" => Some(Self::NormalizePath),
            b"string_extract_range" => Some(Self::Extract),
            b"string_insert_at" => Some(Self::Insert),
            b"string_delete_range" => Some(Self::Delete),
            b"string_replace_range" => Some(Self::Replace),
            b"string_find_last_index_of_text" => Some(Self::FindLast),
            _ => {
                let symbol = function.get_name().to_str().ok()?;
                TEXT_ADAPTERS
                    .iter()
                    .chain(&NUMBER_PARSERS)
                    .find_map(|&(entry, scan)| (entry == symbol).then_some(scan))
                    .or_else(|| primitive::binding(symbol).map(Self::Primitive))
            }
        }
    }

    /// Normalize the interval once, after lowering operands in source order.
    pub(in crate::codegen) fn emit<'ctx>(
        self,
        ctx: &CodegenContext<'ctx>,
        args: &[inkwell::values::BasicMetadataValueEnum<'ctx>],
    ) -> Result<BasicValueEnum<'ctx>, CodegenError> {
        self.emit_packet(ctx, args, true)
    }

    /// Packet adapters accept the original operands between output and poll.
    /// Direct join calls have already unpacked their array argument.
    const fn packet_adapter(self, arity: usize) -> Option<&'static str> {
        match self {
            Self::Join if arity == 3 => Some("opal_std_string_join_slice_chunked"),
            Self::Split => Some("opal_std_string_split_chunked"),
            Self::SplitLines => Some("opal_std_string_split_lines_chunked"),
            Self::SplitWords => Some("opal_std_string_split_whitespace_chunked"),
            Self::Join => Some("opal_std_string_join_chunked"),
            Self::Number(symbol, _)
            | Self::Strip(symbol)
            | Self::UnaryText(symbol)
            | Self::Take(symbol) => Some(symbol),
            Self::ReplaceAll => Some("opal_std_string_replace_all_chunked"),
            Self::Repeat => Some("opal_std_string_repeat_chunked"),
            Self::Uri => Some("opal_std_uri_encode_component_chunked"),
            Self::Decode => Some("opal_std_bytes_decode_utf8_chunked"),
            Self::Encode => Some("opal_std_bytes_encode_utf8_chunked"),
            Self::Hex => Some("opal_std_bytes_from_hex_chunked"),
            Self::Slice => Some("opal_std_bytes_slice_chunked"),
            Self::FindLast => Some("opal_std_string_find_last_index_of_text_chunked"),
            _ => None,
        }
    }

    /// Both indirect ABIs use the same initialized C packet. A null callback
    /// keeps synchronous-only code independent of the executor.
    fn emit_packet<'ctx>(
        self,
        ctx: &CodegenContext<'ctx>,
        args: &[inkwell::values::BasicMetadataValueEnum<'ctx>],
        scheduled: bool,
    ) -> Result<BasicValueEnum<'ctx>, CodegenError> {
        let raw = ctx
            .context
            .i8_type()
            .ptr_type(inkwell::AddressSpace::default());
        let word = ctx.context.i64_type();
        let poll = if scheduled {
            poll_callback(ctx)
        } else {
            ctx.context
                .i32_type()
                .fn_type(&[], false)
                .ptr_type(inkwell::AddressSpace::default())
                .const_null()
        };
        if let Self::Primitive(name) = self {
            return primitive::emit(ctx, name, args, poll);
        }
        let direct = match self {
            Self::PathJoin if args.len() == 3 => Some("opal_std_join_path_components_chunked"),
            Self::PathJoin => Some("opal_std_join_path_array_chunked"),
            Self::NormalizePath => Some("opal_std_normalize_path_chunked"),
            Self::Concatenate => Some("opal_std_bytes_concatenate_chunked"),
            Self::ShareBytes => Some("opal_std_share_bytes_chunked"),
            Self::EncodeHex => Some("opal_std_bytes_to_hex_chunked"),
            _ => None,
        };
        if let Some(symbol) = direct {
            let mut inputs = args.to_vec();
            inputs.push(poll.into());
            let signature = raw.fn_type(&primitive::inputs(&inputs)?, false);
            let copy = declare(&ctx.module, symbol, signature);
            return ctx
                .builder
                .build_call(copy, &inputs, "scan.copy")?
                .try_as_basic_value()
                .basic()
                .ok_or_else(|| CodegenError::new("missing scan output"));
        }
        let success = match self {
            Self::FindLast => word.into(),
            Self::Number(_, result) => {
                crate::codegen::types::core_type_to_llvm(ctx.context, result)
            }
            _ => raw.into(),
        };
        let packet = ctx.context.struct_type(&[success, raw.into()], false);
        let out = ctx.builder.build_alloca(packet, "scan.packet")?;
        if let Some(symbol) = self.packet_adapter(args.len()) {
            let mut values = vec![out.into()];
            values.extend_from_slice(args);
            values.push(poll.into());
            let signature = ctx
                .context
                .void_type()
                .fn_type(&primitive::inputs(&values)?, false);
            let scan = declare(&ctx.module, symbol, signature);
            ctx.builder.build_call(scan, &values, "")?;
            return Ok(ctx.builder.build_load(out, "scan.result")?);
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

/// Freeze the receiver once, including an owned temporary from an await.
/// The decoder returns a new managed string or rolls its private prefix
/// back before signaling cancellation. Retire the receiver before unwinding.
pub(in crate::codegen) fn inspect_response<'ctx>(
    ctx: &CodegenContext<'ctx>,
    env: &mut super::CodegenEnv<'ctx>,
    callee: &crate::ast::Expr,
    result: &CoreType,
) -> Result<BasicValueEnum<'ctx>, CodegenError> {
    use crate::codegen::{binding_store, error_abi};
    let crate::ast::Expr::Member { ref object, .. } = *callee.direct_callee() else {
        return Err(CodegenError::new("missing HTTP response receiver"));
    };
    let ty = CoreType::Generic {
        name: crate::type_system::async_types::HTTP_RESPONSE.to_owned(),
        type_args: Vec::new(),
    };
    env.enter_operand_scope();
    let response = if env.batch_layouts.download_method(callee) {
        super::channel::borrow(ctx, env, object)?
    } else {
        binding_store::lower_initializer(ctx, env, object, &ty)?
    };
    let text = *result == CoreType::String;
    let symbol = if text {
        "opal_std_http_body"
    } else {
        "opal_std_http_ensure_success"
    };
    let raw = ctx
        .context
        .i8_type()
        .ptr_type(inkwell::AddressSpace::default());
    let inspect = declare(&ctx.module, symbol, raw.fn_type(&[raw.into()], false));
    let value = ctx
        .builder
        .build_call(inspect, &[response.into()], "http.inspect")?
        .try_as_basic_value()
        .basic()
        .ok_or_else(|| CodegenError::new("missing HTTP inspection result"))?;
    let packet = if text {
        Scan::Decode.emit_packet(ctx, &[value.into()], can_unwind(current_function(ctx)?))?
    } else {
        let success = error_abi::build_void_success_aggregate(ctx)?;
        ctx.builder
            .build_insert_value(success, value, 1, "http.status")?
            .into_struct_value()
            .into()
    };
    env.exit_scope_cleanup(ctx, &[])?;
    if text {
        super::after_helper(ctx, env)?;
    }
    Ok(packet)
}

/// Passing the poll explicitly keeps the standalone string runtime independent
/// of the executor and lets virtual tests expire a particular scan chunk.
pub(in crate::codegen) fn poll_callback<'ctx>(ctx: &CodegenContext<'ctx>) -> PointerValue<'ctx> {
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
    if !can_unwind(current_function(ctx)?) {
        return Ok(code);
    }
    if is_count_type(signature) {
        return select_callback(ctx, signature, code, None);
    }
    let mut selected = code;
    for scan in [
        Scan::Uri,
        Scan::Decode,
        Scan::Encode,
        Scan::Hex,
        Scan::EncodeHex,
        Scan::Concatenate,
        Scan::Slice,
        Scan::ShareBytes,
        Scan::Repeat,
        Scan::ReplaceAll,
        Scan::Join,
        Scan::PathJoin,
        Scan::NormalizePath,
        Scan::Split,
        Scan::SplitLines,
        Scan::SplitWords,
        Scan::FindLast,
        Scan::Extract,
        Scan::Insert,
        Scan::Delete,
        Scan::Replace,
    ]
    .into_iter()
    .chain(TEXT_ADAPTERS.map(|(_, scan)| scan))
    .chain(NUMBER_PARSERS.map(|(_, scan)| scan))
    .chain(primitive::NAMES.map(Scan::Primitive))
    {
        if scan.matches(signature) {
            selected = select_callback(ctx, signature, selected, Some(scan))?;
        }
    }
    Ok(selected)
}

/// Several scans can share a signature. Compare addresses, not just types.
fn select_callback<'ctx>(
    ctx: &CodegenContext<'ctx>,
    signature: &CoreType,
    code: PointerValue<'ctx>,
    scan: Option<Scan>,
) -> Result<PointerValue<'ctx>, CodegenError> {
    let ordinary = callback(ctx, signature, scan, false)?.into_pointer_value();
    let checked = callback(ctx, signature, scan, true)?.into_pointer_value();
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

/// A standard scan borrows its strings; only the caller owns the argument
/// and can unwind it. The thunk therefore returns the scan placeholder in
/// the normal success lane and leaves stop delivery to the indirect caller.
pub(in crate::codegen) fn callback<'ctx>(
    ctx: &CodegenContext<'ctx>,
    signature: &CoreType,
    scan: Option<Scan>,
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
        return Err(CodegenError::new("string scan requires a callback type"));
    };
    if !scan.map_or_else(
        || is_count_type(signature),
        |operation| operation.matches(signature),
    ) {
        return Err(CodegenError::new("string scan callback signature mismatch"));
    }
    let saved = ctx
        .builder
        .get_insert_block()
        .ok_or_else(|| CodegenError::new("missing scalar callback use site"))?;
    let native = native_callable::active(ctx);
    let kind = match scan {
        Some(Scan::Primitive(name)) => name.to_owned(),
        Some(operation) => format!("{operation:?}"),
        None => "count".to_owned(),
    };
    let symbol = &format!(
        "__opal.scalar.{kind}{}{}",
        if native { ".native" } else { "" },
        if scheduled { ".checked" } else { "" }
    );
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
    let packet = if let Some(operation) = scan {
        let args = thunk.get_param_iter().map(Into::into).collect::<Vec<_>>();
        operation.emit_packet(ctx, &args, scheduled)?
    } else if scheduled {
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
        let result = outcome.build_completed(ctx, Some(packet))?;
        ctx.builder.build_return(Some(&result))?;
    } else {
        ctx.builder.build_return(Some(&packet))?;
    }
    ctx.builder.position_at_end(saved);
    Ok(thunk
        .as_global_value()
        .as_pointer_value()
        .const_cast(erased)
        .into())
}
