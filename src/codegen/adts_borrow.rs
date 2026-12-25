//! Address projections for existing typed product-reference arguments.
use super::{adts_sum, infer_product_core_type};
use crate::ast::Expr;
use crate::codegen::context::CodegenContext;
use crate::codegen::error::CodegenError;
use crate::codegen::expressions::{CodegenEnv, codegen_expression};
use crate::type_system::types::CoreType;
use inkwell::values::PointerValue;

/// Project the actual field address, never a copied local value.
///
/// # Errors
/// Rejects unknown nominal layouts and escaping addresses of value temporaries.
pub fn field_address<'context>(
    codegen: &CodegenContext<'context>,
    env: &mut CodegenEnv<'context>,
    expression: &Expr,
) -> Result<PointerValue<'context>, CodegenError> {
    let Expr::Member {
        ref object,
        ref member,
        ..
    } = *expression
    else {
        return Err(CodegenError::new(
            "native borrow requires a product-field projection",
        ));
    };
    let core = infer_product_core_type(env, object)
        .ok_or_else(|| CodegenError::new("native borrow receiver has no typed product layout"))?;
    let index = product_field_index_for_core_type(env, &core, member)
        .ok_or_else(|| CodegenError::new("native borrow field is not declared by its receiver"))?;
    let value = codegen_expression(codegen, env, object, Some(&core))?;
    let pointer = if value.is_pointer_value() {
        let CoreType::Generic { ref name, .. } = core else {
            return Err(CodegenError::new(
                "native pointer field borrow requires a nominal product",
            ));
        };
        let layout = env
            .adt_field_layout(name)
            .ok_or_else(|| CodegenError::new("native borrow product field metadata is missing"))?;
        let fields: Vec<_> = layout
            .iter()
            .map(|&(_, ref field)| crate::codegen::types::core_type_to_llvm(codegen.context, field))
            .collect();
        let structure = codegen.context.struct_type(&fields, false);
        adts_sum::pointer_for_pointer_backed_field_access(
            codegen,
            env,
            name,
            value.into_pointer_value(),
            structure,
        )?
    } else if let Expr::Identifier { ref name, .. } = **object {
        env.variables
            .get(name)
            .ok_or_else(|| CodegenError::new("native value product has no original storage"))?
            .alloca
    } else {
        return Err(CodegenError::new(
            "native borrow cannot retain the address of a temporary product value",
        ));
    };
    // SAFETY: The checked nominal field layout and declared field index establish the
    // in-bounds projection, exactly as ordinary product read/write lowering.
    Ok(unsafe {
        codegen.builder.build_in_bounds_gep(
            pointer,
            &[
                codegen.context.i32_type().const_zero(),
                codegen
                    .context
                    .i32_type()
                    .const_int(u64::from(index), false),
            ],
            "native.borrow.field",
        )?
    })
}

/// Rebuild a managed product from the leaf outwards, then publish the new
/// root through the original binding (including a mutable reference). A
/// projected pointer into a shared heap object would mutate every snapshot.
pub fn assign_field<'context>(
    codegen: &CodegenContext<'context>,
    env: &mut CodegenEnv<'context>,
    target: &Expr,
    value: &Expr,
) -> Result<(), CodegenError> {
    let Expr::Member {
        ref object,
        ref member,
        span,
        id,
    } = *target
    else {
        return Err(CodegenError::new("expected a product field assignment"));
    };
    let mut root = object.as_ref();
    while let Expr::Member {
        object: ref parent, ..
    } = *root
    {
        root = parent;
    }
    if !matches!(*root, Expr::Identifier { .. }) {
        return Err(CodegenError::new(
            "field assignment requires a named product root",
        ));
    }
    let Some(CoreType::Generic { name, type_args }) = infer_product_core_type(env, object) else {
        return Err(CodegenError::new("field assignment requires a product"));
    };
    // World handles refer to one runner-owned state cell shared by setup,
    // callbacks and teardown. They are not source-level record values.
    let world = name.starts_with("__opal_world_") && name.contains(':') && member == "state";
    if type_args.is_empty() && !world {
        let update = Expr::RecordUpdate {
            receiver: object.clone(),
            fields: vec![crate::ast::ConstructorField {
                name: member.clone(),
                value: value.clone(),
                span,
            }],
            span,
            id,
        };
        return crate::codegen::statements::codegen_assignment(codegen, env, object, &update);
    }
    // Only a directly bound inline Pair has independent storage here.
    if (!world && name != "Pair") || !matches!(**object, Expr::Identifier { .. }) {
        return Err(CodegenError::new("unsupported generic field assignment"));
    }
    let core_type = infer_product_core_type(env, target)
        .ok_or_else(|| CodegenError::new("native field assignment has no checked value type"))?;
    let address = field_address(codegen, env, target)?;
    let lowered = codegen_expression(codegen, env, value, Some(&core_type))?;
    let mode = crate::codegen::statements::store_mode::assignment_store_mode(
        codegen, env, value, &core_type,
    );
    crate::codegen::binding_store::overwrite_typed_slot(
        codegen,
        &core_type,
        address,
        lowered,
        "native.field.assign",
        mode,
    )
}

/// Resolve a declared field index, including the existing inline Pair layout.
pub(super) fn product_field_index_for_core_type(
    env: &CodegenEnv<'_>,
    core: &CoreType,
    member: &str,
) -> Option<u32> {
    match *core {
        CoreType::Generic {
            ref name,
            ref type_args,
        } if name == "Pair" && type_args.len() == 2 => match member {
            "first" => Some(0),
            "second" => Some(1),
            _ => None,
        },
        CoreType::Generic { ref name, .. } => env
            .adt_field_indices_for(name)
            .and_then(|indices| indices.get(member).copied()),
        _ => None,
    }
}
