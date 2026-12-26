//! Runtime tag checks for generated nominal sum variants.

extern crate alloc;

use crate::ast::Expr;
use crate::codegen::binding_store::lower_held_operand;
use crate::codegen::context::CodegenContext;
use crate::codegen::error::CodegenError;
use crate::codegen::expressions::CodegenEnv;
use crate::codegen::types::integer_literal_bits;
use alloc::string::String;
use inkwell::values::{BasicValue, BasicValueEnum, IntValue};
use inkwell::{AddressSpace, IntPredicate};

fn variant_type_expression_parts(expr: &Expr) -> Option<(&str, &str)> {
    let Expr::Member { object, member, .. } = expr else {
        return None;
    };
    let Expr::Identifier { name, .. } = object.as_ref() else {
        return None;
    };
    Some((name.as_str(), member.as_str()))
}

pub(super) fn codegen_variant_tag_compare<'context>(
    codegen_context: &CodegenContext<'context>,
    env: &mut CodegenEnv<'context>,
    value_expr: &Expr,
    variant_expr: &Expr,
    invert: bool,
) -> Result<Option<BasicValueEnum<'context>>, CodegenError> {
    let Some((type_name, variant_name)) = variant_type_expression_parts(variant_expr) else {
        return Ok(None);
    };
    let variant_owner = alloc::format!("{type_name}.{variant_name}");
    let Some(variant_tag) = env
        .adt_variant_discriminant(variant_owner.as_str())
        .or_else(|| crate::type_system::terminal_proposal_variant_id(type_name, variant_name))
    else {
        return Ok(None);
    };

    // A guard receives a named error identity, not the original tagged
    // payload. Never read an integer discriminator from its string bytes.
    if let Expr::Identifier { ref name, .. } = *value_expr.direct_callee() {
        if let Some(slot) = env
            .variables
            .get(name)
            .filter(|binding| binding.core_type == crate::type_system::types::CoreType::String)
            .map(|binding| binding.alloca)
        {
            let error = codegen_context
                .builder
                .build_load(slot, "guard.identity")?
                .into_pointer_value();
            let matches = error_matches(codegen_context, env, error, type_name, variant_name)?;
            let result = if invert {
                codegen_context.builder.build_not(matches, "guard.not")?
            } else {
                matches
            };
            return Ok(Some(result.into()));
        }
    }
    let tag_value = read_variant_tag(codegen_context, env, value_expr)?;
    let expected_bits =
        integer_literal_bits(variant_tag).map_err(|error| CodegenError::new(error.to_string()))?;
    let predicate = if invert {
        IntPredicate::NE
    } else {
        IntPredicate::EQ
    };
    let comparison = codegen_context.builder.build_int_compare(
        predicate,
        tag_value,
        codegen_context
            .context
            .i64_type()
            .const_int(expected_bits, true),
        &env.next_name("variant.test"),
    )?;
    Ok(Some(comparison.as_basic_value_enum()))
}

/// Error display names intentionally omit the family. Compare the canonical
/// owner copied into the error graph, never a lexical import alias.
pub(in crate::codegen) fn error_matches<'ctx>(
    cg: &CodegenContext<'ctx>,
    env: &mut CodegenEnv<'ctx>,
    error: inkwell::values::PointerValue<'ctx>,
    type_name: &str,
    variant: &str,
) -> Result<IntValue<'ctx>, CodegenError> {
    let family = env.adt_layout_key(type_name);
    if crate::type_system::terminal_proposal_variant_id(family, variant).is_some() {
        return crate::codegen::functions_call::build_error_variant_match(cg, env, error, variant);
    }
    let owner = cg
        .builder
        .build_global_string_ptr(family, "guard.family")?
        .as_pointer_value();
    let name = cg
        .builder
        .build_global_string_ptr(variant, "guard.variant")?
        .as_pointer_value();
    let word = cg.context.i32_type();
    let abi = word.fn_type(&[error.get_type().into(); 3], false);
    let check = crate::codegen::suspension::declare(&cg.module, "opal_error_is_source", abi);
    let flag = cg
        .builder
        .build_call(
            check,
            &[error.into(), owner.into(), name.into()],
            "guard.family.matches",
        )?
        .try_as_basic_value()
        .basic()
        .ok_or_else(|| CodegenError::new("missing error family comparison"))?
        .into_int_value();
    Ok(cg
        .builder
        .build_int_compare(IntPredicate::NE, flag, word.const_zero(), "guard.matches")?)
}

/// Wrapper returns bypass ordinary sum construction. Preserve their family
/// exactly as for a propagated tagged value, without allocating that value.
pub(in crate::codegen) fn returned_identity<'ctx>(
    cg: &CodegenContext<'ctx>,
    env: &mut CodegenEnv<'ctx>,
    expr: &Expr,
    variant: &str,
) -> Result<inkwell::values::PointerValue<'ctx>, CodegenError> {
    let target = if let Expr::Constructor { callee, .. } = expr {
        callee.as_ref()
    } else {
        expr
    };
    let Some((owner, _)) = variant_type_expression_parts(target) else {
        return crate::codegen::error_abi::intern_variant_name(cg, env, variant);
    };
    let family = env.adt_layout_key(owner);
    if crate::type_system::terminal_proposal_variant_id(family, variant).is_some() {
        return crate::codegen::error_abi::intern_variant_name(cg, env, variant);
    }
    let family_ptr = cg
        .builder
        .build_global_string_ptr(family, "return.family")?
        .as_pointer_value();
    let name = cg
        .builder
        .build_global_string_ptr(variant, "return.variant")?
        .as_pointer_value();
    let ptr = name.get_type();
    let abi = ptr.fn_type(&[ptr.into(), ptr.into()], false);
    let make = crate::codegen::suspension::declare(&cg.module, "opal_error_source", abi);
    Ok(cg
        .builder
        .build_call(make, &[name.into(), family_ptr.into()], "return.error")?
        .try_as_basic_value()
        .basic()
        .ok_or_else(|| CodegenError::new("missing wrapper identity"))?
        .into_pointer_value())
}

/// Only the scalar tag escapes this scope. A directly awaited sum owns its
/// payload even when no refinement binding is introduced.
fn read_variant_tag<'context>(
    codegen_context: &CodegenContext<'context>,
    env: &mut CodegenEnv<'context>,
    value_expr: &Expr,
) -> Result<IntValue<'context>, CodegenError> {
    env.enter_operand_scope();
    let value = lower_held_operand(codegen_context, env, value_expr, None)?;
    let i64_type = codegen_context.context.i64_type();
    let tag_value = if value.is_pointer_value() {
        let tagged_type = codegen_context.context.struct_type(
            &[
                i64_type.into(),
                codegen_context.context.i8_type().array_type(64).into(),
            ],
            false,
        );
        let tagged_ptr = codegen_context.builder.build_pointer_cast(
            value.into_pointer_value(),
            tagged_type.ptr_type(AddressSpace::default()),
            &env.next_name("variant.test.tagged.cast"),
        )?;
        // SAFETY: GEP selects the tag field within the tagged nominal payload layout.
        let tag_ptr = unsafe {
            codegen_context.builder.build_in_bounds_gep(
                tagged_ptr,
                &[
                    codegen_context.context.i32_type().const_zero(),
                    codegen_context.context.i32_type().const_zero(),
                ],
                &env.next_name("variant.test.tag.ptr"),
            )?
        };
        codegen_context
            .builder
            .build_load(tag_ptr, &env.next_name("variant.test.tag.load"))?
            .into_int_value()
    } else if value.is_struct_value() {
        codegen_context
            .builder
            .build_extract_value(
                value.into_struct_value(),
                0,
                &env.next_name("variant.test.tag.extract"),
            )?
            .into_int_value()
    } else {
        return Err(CodegenError::new(String::from(
            "variant test expects a tagged nominal value",
        )));
    };

    env.exit_scope_cleanup(codegen_context, &[])?;
    Ok(tag_value)
}
