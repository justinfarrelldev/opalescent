//! Field evaluation and ownership at nominal ADT construction boundaries.

extern crate alloc;

use crate::ast::{ConstructorField, Expr};
use crate::codegen::binding_store::{Ownership, result_ownership};
use crate::codegen::binding_store::{binding_requires_rc_cleanup, initialize_binding_value};
use crate::codegen::context::CodegenContext;
use crate::codegen::error::CodegenError;
use crate::codegen::expressions::{CodegenEnv, VariableBinding, codegen_expression};
use crate::type_system::types::CoreType;
use alloc::collections::BTreeMap;
use inkwell::values::BasicValueEnum;

/// Pair is an inline structural ABI, including across module and async
/// packet boundaries. Evaluate in source order, but never use that order
/// for the destination indices or the field-specific retention strategy.
pub(super) fn pair<'ctx>(
    cg: &CodegenContext<'ctx>,
    env: &mut CodegenEnv<'ctx>,
    expr: &Expr,
    fields: &[ConstructorField],
) -> Result<BasicValueEnum<'ctx>, CodegenError> {
    let checked = crate::codegen::statements::inference::batch_operand(env, expr);
    let mut slots = [None, None];
    env.enter_operand_scope();
    for field in fields {
        let index = match field.name.as_str() {
            "first" => 0,
            "second" => 1,
            _ => return Err(CodegenError::new("unexpected Pair field")),
        };
        let ty = match checked {
            Some(CoreType::Generic { ref type_args, .. }) if type_args.len() == 2 => {
                type_args[index].clone()
            }
            _ => crate::codegen::statements::inference::infer_core_type_from_expr(
                cg,
                env,
                &field.value,
            ),
        };
        let value = codegen_expression(cg, env, &field.value, Some(&ty))?;
        slots[index] = Some(if binding_requires_rc_cleanup(cg, &ty) {
            own_managed_field(cg, env, &ty, &field.value, value)?
        } else {
            value
        });
    }
    let [Some(first), Some(second)] = slots else {
        return Err(CodegenError::new("incomplete Pair"));
    };
    let layout = cg
        .context
        .struct_type(&[first.get_type(), second.get_type()], false);
    let prefix = cg
        .builder
        .build_insert_value(layout.get_undef(), first, 0, "pair.first")?;
    let pair = cg
        .builder
        .build_insert_value(prefix, second, 1, "pair.second")?;
    env.finish_construction(cg)?;
    Ok(pair.into_struct_value().into())
}

/// A named request lends plain fields. Endpoint projection instead evaluates
/// the ordinary moving read; the caller retains the field before dropping
/// the consumed record, leaving exactly one live share of the wrapper.
pub(super) fn record_receiver<'ctx>(
    cg: &CodegenContext<'ctx>,
    env: &mut CodegenEnv<'ctx>,
    object: &Expr,
    member: &str,
    ty: &CoreType,
    owned: bool,
) -> Result<(BasicValueEnum<'ctx>, bool), CodegenError> {
    if let (
        &Expr::Identifier {
            name: ref local, ..
        },
        &CoreType::Generic { ref name, .. },
    ) = (object.direct_callee(), ty)
    {
        if env.endpoint_owner(ty) {
            let field = env
                .adt_field_layout(name)
                .and_then(|fields| fields.iter().find(|field| field.0 == member))
                .ok_or_else(|| CodegenError::new("missing request field"))?;
            if !env.endpoint_owner(&field.1) {
                let binding = env
                    .variables
                    .get(local)
                    .ok_or_else(|| CodegenError::new("missing request binding"))?;
                return Ok((
                    cg.builder.build_load(binding.alloca, "request.borrow")?,
                    false,
                ));
            }
        }
    }
    Ok((codegen_expression(cg, env, object, None)?, owned))
}

/// Plain projections borrow from the intact request. Taking an endpoint
/// field moves the whole binding and retires its sibling immediately.
pub(super) fn project_request<'ctx>(
    cg: &CodegenContext<'ctx>,
    env: &CodegenEnv<'ctx>,
    binding: &VariableBinding<'ctx>,
    member: &str,
) -> Result<Option<BasicValueEnum<'ctx>>, CodegenError> {
    let CoreType::Generic {
        ref name,
        ref type_args,
    } = binding.core_type
    else {
        return Ok(None);
    };
    if name != "Pair" || !env.endpoint_owner(&binding.core_type) {
        return Ok(None);
    }
    let [ref first, ref second] = *type_args.as_slice() else {
        return Err(CodegenError::new("invalid request layout"));
    };
    let (index, selected, other) = match member {
        "first" => (0, first, second),
        "second" => (1, second, first),
        _ => return Ok(None),
    };
    let b = &cg.builder;
    let pair = if env.endpoint_owner(selected) {
        let pair = crate::codegen::suspension::captures::take(cg, binding.alloca, "request.take")?
            .into_struct_value();
        let sibling = b.build_extract_value(pair, index ^ 1, "request.sibling")?;
        crate::codegen::binding_store::release_binding_value_if_needed(
            cg,
            other,
            sibling,
            "request.sibling",
        )?;
        pair
    } else {
        b.build_load(binding.alloca, "request.borrow")?
            .into_struct_value()
    };
    Ok(Some(b.build_extract_value(pair, index, "request.field")?))
}

/// Evaluate in source order, storing by layout index. Hold managed references in a provisional
/// scope until all initializers succeed, then transfer them to the product.
/// A return or native-abort edge in a later initializer cleans up that scope.
pub(super) fn lower_product_fields<'context>(
    context: &CodegenContext<'context>,
    env: &mut CodegenEnv<'context>,
    name: &str,
    fields: &[ConstructorField],
    layout: &[(String, CoreType)],
) -> Result<Vec<BasicValueEnum<'context>>, CodegenError> {
    let mut indices = layout
        .iter()
        .enumerate()
        .map(|(index, field)| (field.0.as_str(), (index, &field.1)))
        .collect::<BTreeMap<_, _>>();
    let mut values = vec![None; layout.len()];
    env.enter_operand_scope();
    for field in fields {
        let (index, field_type) = indices.remove(field.name.as_str()).ok_or_else(|| {
            CodegenError::new(format!(
                "unexpected field '{}' for constructor '{name}'",
                field.name
            ))
        })?;
        let expr = &field.value;
        let value = codegen_expression(context, env, expr, Some(field_type))?;
        values[index] = Some(if binding_requires_rc_cleanup(context, field_type) {
            own_managed_field(context, env, field_type, expr, value)?
        } else {
            value
        });
    }
    let ordered = values
        .into_iter()
        .collect::<Option<Vec<_>>>()
        .ok_or_else(|| CodegenError::new(format!("incomplete constructor '{name}'")))?;
    env.finish_construction(context)?;
    Ok(ordered)
}

/// Retain a borrowed value once; take over an owned expression's reference.
/// Register either form for release if construction does not complete.
pub(super) fn own_managed_field<'context>(
    context: &CodegenContext<'context>,
    env: &mut CodegenEnv<'context>,
    field_type: &CoreType,
    expr: &Expr,
    value: BasicValueEnum<'context>,
) -> Result<BasicValueEnum<'context>, CodegenError> {
    if result_ownership(context, env, expr, field_type) == Ownership::Borrowed {
        crate::codegen::binding_store::retain_new_binding_value_if_needed(
            context, field_type, value,
        )?;
    }
    // Register the materialized share, not the original literal. A later
    // field may suspend, propagate, or abort before the product exists.
    let owned = crate::codegen::binding_store::aggregate_transfer(context, field_type, value)?;
    let _owner = hold_managed_field(context, env, field_type, owned, false)?;
    Ok(owned)
}

/// Keep an initialized field (or a temporary receiver) alive until construction finishes.
pub(super) fn hold_managed_field<'context>(
    context: &CodegenContext<'context>,
    env: &mut CodegenEnv<'context>,
    field_type: &CoreType,
    value: BasicValueEnum<'context>,
    retain: bool,
) -> Result<String, CodegenError> {
    let name = env.next_name("adt.managed.field");
    let alloca = context.builder.build_alloca(value.get_type(), &name)?;
    env.variables.insert(
        name.clone(),
        VariableBinding {
            alloca,
            core_type: field_type.clone(),
            length: None,
            capacity: None,
            is_mutable: false,
        },
    );
    env.register_provisional_owner(&name);
    initialize_binding_value(context, env, &name, value, "adt.managed.field.init", retain)?;
    Ok(name)
}
