//! Borrow-only byte operations share their source signature with the ordinary
//! entry, plus an explicit poll. No partially owned result crosses this ABI.
use super::{CodegenContext, CodegenError, CoreType, declare};
use crate::standard_helpers::{Kind, lookup};
use inkwell::values::{BasicMetadataValueEnum, BasicValueEnum, PointerValue};

/// Only helpers with reviewed chunked C implementations participate.
pub(super) const NAMES: [&str; 7] = [
    "bytes_count",
    "bytes_find_index_or",
    "bytes_find_last_index_or",
    "bytes_contains",
    "bytes_starts_with",
    "bytes_ends_with",
    "bytes_equals",
];

/// Count predates the helper table and has an unprefixed ordinary symbol.
pub(super) fn binding(symbol: &str) -> Option<&'static str> {
    if symbol == "bytes_count" {
        return Some("bytes_count");
    }
    let name = symbol.strip_prefix("opal_std_")?;
    NAMES
        .into_iter()
        .find(|&known| known == name && known != "bytes_count")
}

/// Constrain callback address comparison to the matching concrete ABI.
pub(super) fn matches(name: &str, inputs: &[CoreType], results: &[CoreType]) -> bool {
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
    let inputs = values
        .iter()
        .map(|&value| {
            let basic = BasicValueEnum::try_from(value)
                .map_err(|()| CodegenError::new("missing byte scan operand"))?;
            Ok(basic.get_type().into())
        })
        .collect::<Result<Vec<_>, CodegenError>>()?;
    let result = if lookup(name).is_some_and(|helper| helper.result == Kind::Boolean) {
        ctx.context.bool_type()
    } else {
        ctx.context.i64_type()
    };
    let symbol = format!("opal_std_{name}_chunked");
    let target = declare(&ctx.module, &symbol, result.fn_type(&inputs, false));
    ctx.builder
        .build_call(target, &values, "bytes.scan")?
        .try_as_basic_value()
        .basic()
        .ok_or_else(|| CodegenError::new("missing byte scan result"))
}
