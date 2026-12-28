//! Inline products use target-derived offsets, never a host Rust layout.
//! Managed leaves carry a runtime disposal kind alongside their offset.
use super::{BasicValueEnum, CodegenContext, CodegenEnv, CodegenError, CoreType, declare};
use crate::codegen::types::core_type_to_llvm;
use inkwell::{
    AddressSpace,
    targets::TargetData,
    types::{BasicType, IntType},
    values::{IntValue, PointerValue},
};

/// Bit 31 marks relative layouts; a zero index is reserved for a Bytes leaf.
const LAYOUT_BIT: u32 = 0x8000_0000;

/// Mirrors the leaf tags in `opal_channel_owner.h`.
enum Leaf {
    /// One retained string share or a pinned literal.
    Text,
    /// The only response capability for an outstanding request.
    Reply,
    /// An owned Bytes allocation, possibly holding separate shared backing.
    Bytes,
    /// Relative subtable for an array of products or an indirect record.
    Layout(Vec<u64>),
    /// A single array root owns every initialized layer below it. The low
    /// bit distinguishes text and scalar leaves; higher bits encode rank.
    Array {
        /// Number of array layers, starting at one.
        rank: u64,
        /// Whether to charge string allocations at the innermost layer.
        text: bool,
    },
}

impl Leaf {
    /// Bit 31 distinguishes a subtable index from a simple leaf kind.
    /// Indices are relative to the enclosing table, never host pointers.
    fn encode(fields: Vec<(u64, Self)>) -> Result<Vec<u64>, CodegenError> {
        let mut table = Vec::new();
        let mut tails = Vec::new();
        for (offset, field) in fields {
            table.push(offset);
            table.push(match field {
                Self::Text => 0,
                Self::Reply => 1,
                Self::Bytes => u64::from(LAYOUT_BIT), // OPAL_FIELD_BYTES
                Self::Array { rank, text } => (rank << 1_u32) | u64::from(text),
                Self::Layout(words) => {
                    tails.push((table.len(), words));
                    0
                }
            });
        }
        for (index, words) in tails {
            let position = u32::try_from(table.len())
                .ok()
                .filter(|&n| n < LAYOUT_BIT)
                .ok_or_else(|| CodegenError::new("channel descriptor too large"))?;
            table[index] = u64::from(position | LAYOUT_BIT);
            table.extend(words);
        }
        Ok(table)
    }
}

/// Append a counted table. All member offsets are relative to the first
/// pair after the count, even inside a variable-length variant description.
fn append_members(words: &mut Vec<u64>, members: Vec<(u64, Leaf)>) -> Result<(), CodegenError> {
    words.push(
        u64::try_from(members.len())
            .map_err(|_overflow| CodegenError::new("too many channel members"))?,
    );
    words.extend(Leaf::encode(members)?);
    Ok(())
}

/// Rank zero describes one nominal allocation. Tagged layouts carry the
/// discriminant in two halves so 32-bit targets also compare all 64 bits.
fn nominal_layout(
    cg: &CodegenContext<'_>,
    env: &CodegenEnv<'_>,
    target: &TargetData,
    name: &str,
    tagged: bool,
    parents: &mut Vec<String>,
) -> Result<Leaf, CodegenError> {
    if parents.iter().any(|parent| parent == name) {
        return Err(CodegenError::new("recursive channel record layout"));
    }
    parents.push(name.to_owned());
    let mut words = vec![0, 0];
    if tagged {
        let prefix = format!("{}.", env.adt_layout_key(name));
        let mut cases = 0_u64;
        for (variant, &index) in env.adt_variant_discriminants.range(prefix.clone()..) {
            if !variant.starts_with(&prefix) {
                break;
            }
            let mut members = Vec::new();
            record_fields(cg, env, target, variant, true, &mut members, parents)?;
            let bits = crate::codegen::types::integer_literal_bits(index)?;
            let mut body = Vec::new();
            append_members(&mut body, members)?;
            let length = u64::try_from(body.len())
                .map_err(|_overflow| CodegenError::new("channel variant too large"))?;
            words.extend([bits & 0xFFFF_FFFF, bits >> 32_u32, length]);
            words.extend(body);
            cases = cases.saturating_add(1);
        }
        if cases == 0 {
            return Err(CodegenError::new("missing channel variant layouts"));
        }
        words[1] = cases;
    } else {
        let mut members = Vec::new();
        record_fields(
            cg,
            env,
            target,
            name,
            env.adt_variant_discriminant(name).is_some(),
            &mut members,
            parents,
        )?;
        append_members(&mut words, members)?;
    }
    parents.pop();
    Ok(Leaf::Layout(words))
}

/// Walk semantic and physical fields together. The runtime copies these
/// offsets before publishing the packet; it never borrows a frame address.
fn fields(
    cg: &CodegenContext<'_>,
    env: &CodegenEnv<'_>,
    target: &TargetData,
    ty: &CoreType,
    base: u64,
    offsets: &mut Vec<(u64, Leaf)>,
    parents: &mut Vec<String>,
) -> Result<(), CodegenError> {
    if *ty == CoreType::String {
        offsets.push((base, Leaf::Text));
        return Ok(());
    }
    if matches!(*ty, CoreType::Array(_)) {
        let mut rank = 0_u64;
        let mut item = ty;
        while let CoreType::Array(ref inner) = *item {
            rank = rank.saturating_add(1);
            item = inner;
        }
        let text = *item == CoreType::String;
        let element = core_type_to_llvm(cg.context, item);
        if text || element.is_int_type() || element.is_float_type() || *item == CoreType::Unit {
            offsets.push((base, Leaf::Array { rank, text }));
            return Ok(());
        }
        let mut members = Vec::new();
        fields(cg, env, target, item, 0, &mut members, parents)?;
        if members.is_empty() {
            offsets.push((base, Leaf::Array { rank, text: false }));
        } else {
            let mut words = vec![
                rank,
                target.get_abi_size(&element),
                u64::from(target.get_abi_alignment(&element)),
            ];
            append_members(&mut words, members)?;
            offsets.push((base, Leaf::Layout(words)));
        }
        return Ok(());
    }
    let layout = core_type_to_llvm(cg.context, ty);
    if layout.is_int_type() || layout.is_float_type() || *ty == CoreType::Unit {
        return Ok(());
    }
    if let CoreType::Generic {
        ref name,
        ref type_args,
    } = *ty
    {
        if name == "Bytes" && type_args.is_empty() {
            offsets.push((base, Leaf::Bytes));
            return Ok(());
        }
        if name == "ReplySender" && type_args.len() == 1 {
            offsets.push((base, Leaf::Reply));
            return Ok(());
        }
        if type_args.is_empty() && cg.is_managed_nominal(name) {
            let indirect = nominal_layout(cg, env, target, name, env.is_tagged_sum(ty), parents)?;
            offsets.push((base, indirect));
            return Ok(());
        }
        if name == "Pair" && type_args.len() == 2 {
            for (index, field) in (0_u32..2).zip(type_args) {
                let offset = target
                    .offset_of_element(&layout.into_struct_type(), index)
                    .and_then(|offset| base.checked_add(offset))
                    .ok_or_else(|| CodegenError::new("invalid message field layout"))?;
                fields(cg, env, target, field, offset, offsets, parents)?;
            }
            return Ok(());
        }
    }
    Err(CodegenError::new(format!(
        "unsupported channel product field {ty:?}"
    )))
}

/// A nominal value is one RC pointer. Walk the same ordered payload used by
/// record construction for charging only; its drop visitor owns all fields.
fn record_fields(
    cg: &CodegenContext<'_>,
    env: &CodegenEnv<'_>,
    target: &TargetData,
    name: &str,
    tagged: bool,
    offsets: &mut Vec<(u64, Leaf)>,
    parents: &mut Vec<String>,
) -> Result<(), CodegenError> {
    let members = env
        .adt_field_layout(name)
        .ok_or_else(|| CodegenError::new(format!("missing channel record layout for {name}")))?;
    let types = members
        .iter()
        .map(|&(_, ref ty)| core_type_to_llvm(cg.context, ty))
        .collect::<Vec<_>>();
    let layout = cg.context.struct_type(&types, false);
    let base = if tagged {
        let tagged_layout = cg
            .context
            .struct_type(&[cg.context.i64_type().into(), layout.into()], false);
        target
            .offset_of_element(&tagged_layout, 1)
            .ok_or_else(|| CodegenError::new("invalid variant payload offset"))?
    } else {
        0
    };
    for (index, &(_, ref field)) in (0_u32..).zip(members) {
        let offset = target
            .offset_of_element(&layout, index)
            .and_then(|field_offset| base.checked_add(field_offset))
            .ok_or_else(|| CodegenError::new("invalid channel record offset"))?;
        fields(cg, env, target, field, offset, offsets, parents)?;
    }
    Ok(())
}

/// A private constant is borrowed only during the synchronous charge. The
/// packet never points back into the emitting module's descriptor storage.
fn descriptor<'ctx>(
    cg: &CodegenContext<'ctx>,
    word: IntType<'ctx>,
    offsets: Vec<(u64, Leaf)>,
) -> Result<(PointerValue<'ctx>, IntValue<'ctx>), CodegenError> {
    let count = u64::try_from(offsets.len())
        .map_err(|_overflow| CodegenError::new("too many channel fields"))?;
    let raw = cg.context.i8_type().ptr_type(AddressSpace::default());
    if count == 0 {
        return Ok((raw.const_null(), word.const_zero()));
    }
    let entries = Leaf::encode(offsets)?
        .into_iter()
        .map(|entry| word.const_int(entry, false))
        .collect::<Vec<_>>();
    let table = word.const_array(&entries);
    let storage = cg
        .module
        .add_global(table.get_type(), None, "channel.fields");
    storage.set_linkage(inkwell::module::Linkage::Private);
    storage.set_constant(true);
    storage.set_initializer(&table);
    Ok((
        storage.as_pointer_value().const_cast(raw),
        word.const_int(count, false),
    ))
}

/// Select a descriptor before loading any field. Inactive cases may have
/// shorter allocations or scalars in place of managed pointers. An unknown
/// tag leaves an impossible count, rejected by the runtime extent check.
fn variant_descriptor<'ctx>(
    cg: &CodegenContext<'ctx>,
    env: &CodegenEnv<'ctx>,
    target: &TargetData,
    word: IntType<'ctx>,
    name: &str,
    value: BasicValueEnum<'ctx>,
) -> Result<(PointerValue<'ctx>, IntValue<'ctx>), CodegenError> {
    let tag = crate::codegen::adt_metadata::variant_tag(cg, value)?;
    let mut pointer = cg
        .context
        .i8_type()
        .ptr_type(AddressSpace::default())
        .const_null();
    let mut count = word.const_all_ones();
    let prefix = format!("{}.", env.adt_layout_key(name));
    for (variant, &index) in env.adt_variant_discriminants.range(prefix.clone()..) {
        if !variant.starts_with(&prefix) {
            break;
        }
        let mut offsets = Vec::new();
        record_fields(
            cg,
            env,
            target,
            variant,
            true,
            &mut offsets,
            &mut Vec::new(),
        )?;
        let (table, length) = descriptor(cg, word, offsets)?;
        let bits = crate::codegen::types::integer_literal_bits(index)?;
        let selected = cg.builder.build_int_compare(
            inkwell::IntPredicate::EQ,
            tag,
            tag.get_type().const_int(bits, true),
            "channel.case",
        )?;
        pointer = cg
            .builder
            .build_select(selected, table, pointer, "channel.fields")?
            .into_pointer_value();
        count = cg
            .builder
            .build_select(selected, length, count, "channel.count")?
            .into_int_value();
    }
    Ok((pointer, count))
}

/// The lexical producer borrows the endpoint for a cold send. The reply
/// producer consumes it and returns the checked error pointer synchronously.
pub(super) fn emit<'ctx>(
    cg: &CodegenContext<'ctx>,
    env: &CodegenEnv<'ctx>,
    owner: BasicValueEnum<'ctx>,
    value: BasicValueEnum<'ctx>,
    payload: &CoreType,
) -> Result<BasicValueEnum<'ctx>, CodegenError> {
    let target = cg
        .target_machine
        .as_ref()
        .ok_or_else(|| CodegenError::new("missing channel target"))?
        .get_target_data();
    let layout = core_type_to_llvm(cg.context, payload);
    if layout != value.get_type() {
        return Err(CodegenError::new("inconsistent product message layout"));
    }
    let size = layout
        .size_of()
        .ok_or_else(|| CodegenError::new("unsized product message"))?;
    let word = size.get_type();
    let mut offsets = Vec::new();
    let (symbol, (pointer, count)) = match *payload {
        CoreType::Generic {
            ref name,
            ref type_args,
        } if type_args.is_empty() && cg.is_managed_nominal(name) => {
            let selected = if env.is_tagged_sum(payload) {
                variant_descriptor(cg, env, &target, word, name, value)?
            } else {
                record_fields(
                    cg,
                    env,
                    &target,
                    name,
                    env.adt_variant_discriminant(name).is_some(),
                    &mut offsets,
                    &mut Vec::new(),
                )?;
                descriptor(cg, word, offsets)?
            };
            ("opal_std_channel_record", selected)
        }
        _ => {
            fields(cg, env, &target, payload, 0, &mut offsets, &mut Vec::new())?;
            ("opal_std_channel_product", descriptor(cg, word, offsets)?)
        }
    };
    let b = &cg.builder;
    let raw = cg.context.i8_type().ptr_type(AddressSpace::default());
    let slot = b.build_alloca(layout, "product.message")?;
    b.build_store(slot, value)?;
    let source = b.build_pointer_cast(slot, raw, "product.source")?;
    let signature = raw.fn_type(
        &[raw.into(), raw.into(), word.into(), raw.into(), word.into()],
        false,
    );
    let send = declare(&cg.module, symbol, signature);
    b.build_call(
        send,
        &[
            owner.into(),
            source.into(),
            size.into(),
            pointer.into(),
            count.into(),
        ],
        "product.outcome",
    )?
    .try_as_basic_value()
    .basic()
    .ok_or_else(|| CodegenError::new("missing product delivery result"))
}
