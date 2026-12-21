//! Borrow-only text and byte operations share their source signature with the ordinary
//! entry, plus an explicit poll. No partially owned result crosses this ABI.
use super::{CodegenContext, CodegenError, CoreType, declare};
use crate::standard_helpers::{Kind, lookup};
use inkwell::values::{BasicMetadataValueEnum, BasicValueEnum, PointerValue};

/// Only helpers with reviewed chunked C implementations participate.
pub(super) const NAMES: [&str; 19] = [
    "string_array_find_index_or",
    "string_array_contains",
    "string_is_blank",
    "string_find_index_or",
    "string_find_last_index_or",
    "string_contains",
    "string_count",
    "string_starts_with",
    "string_ends_with",
    "string_is_ascii",
    "string_is_ascii_digits",
    "string_equals_ignoring_ascii_case",
    "bytes_count",
    "bytes_find_index_or",
    "bytes_find_last_index_or",
    "bytes_contains",
    "bytes_starts_with",
    "bytes_ends_with",
    "bytes_equals",
];

/// Legacy primitives predate the helper table and use unprefixed symbols.
pub(super) fn binding(symbol: &str) -> Option<&'static str> {
    NAMES.into_iter().find(|&known| {
        if matches!(
            known,
            "bytes_count" | "string_find_index_or" | "string_is_blank"
        ) {
            known == symbol
        } else {
            symbol.strip_prefix("opal_std_") == Some(known)
        }
    })
}

/// Constrain callback address comparison to the matching concrete ABI.
pub(super) fn matches(name: &str, inputs: &[CoreType], results: &[CoreType]) -> bool {
    if name == "string_is_blank" {
        return inputs == [CoreType::String] && results == [Kind::Boolean.core()];
    }
    if name == "string_find_index_or" {
        return inputs == [CoreType::String, CoreType::String, CoreType::Int64]
            && results == [CoreType::Int64];
    }
    if name == "bytes_count" {
        return inputs == [Kind::Bytes.core(), CoreType::UInt8] && results == [CoreType::Int64];
    }
    lookup(name).is_some_and(|helper| {
        helper
            .inputs
            .iter()
            .map(|kind| kind.core())
            .eq(inputs.iter().cloned())
            && results == [helper.result.core()]
    })
}

/// Scan adapters take the checked scalar or pointer operands verbatim.
pub(super) fn inputs<'ctx>(
    values: &[BasicMetadataValueEnum<'ctx>],
) -> Result<Vec<inkwell::types::BasicMetadataTypeEnum<'ctx>>, CodegenError> {
    values
        .iter()
        .map(|&value| {
            let basic = BasicValueEnum::try_from(value)
                .map_err(|()| CodegenError::new("missing scan operand"))?;
            Ok(basic.get_type().into())
        })
        .collect()
}

/// Derive the primitive C signature from the checked operands. The types are
/// pointers, uint8 and int64; predicates use the ordinary C boolean ABI.
pub(super) fn emit<'ctx>(
    ctx: &CodegenContext<'ctx>,
    name: &str,
    args: &[BasicMetadataValueEnum<'ctx>],
    poll: PointerValue<'ctx>,
) -> Result<BasicValueEnum<'ctx>, CodegenError> {
    let mut values = args.to_vec();
    values.push(poll.into());
    let inputs = inputs(&values)?;
    let result = if name == "string_is_blank"
        || lookup(name).is_some_and(|helper| helper.result == Kind::Boolean)
    {
        ctx.context.bool_type()
    } else {
        ctx.context.i64_type()
    };
    let symbol = format!("opal_std_{name}_chunked");
    let target = declare(&ctx.module, &symbol, result.fn_type(&inputs, false));
    ctx.builder
        .build_call(target, &values, "primitive.scan")?
        .try_as_basic_value()
        .basic()
        .ok_or_else(|| CodegenError::new("missing primitive scan result"))
}
