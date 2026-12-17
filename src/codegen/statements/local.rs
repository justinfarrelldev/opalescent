//! Local binding initialization and the ownership of its initializer.

extern crate alloc;
use super::codegen_let_destructure_statement;
use super::inference::{infer_core_type_from_expr, lower_let_annotation};
use crate::ast::{Expr, LetBinding};
use crate::codegen::adts::product_field_indices_from_constructor;
use crate::codegen::binding_store::{Ownership, initialize_binding_value, result_ownership};
use crate::codegen::context::CodegenContext;
use crate::codegen::error::CodegenError;
use crate::codegen::expressions::{CodegenEnv, VariableBinding, codegen_expression};
use crate::codegen::expressions_array::codegen_array_literal_reusing;
use crate::codegen::expressions_string::codegen_string_interpolation_reusing;
use crate::codegen::scope_tracker::{
    expr_requires_malloc_string_cleanup, mark_binding_malloc_string_cleanup,
};
use crate::codegen::types::core_type_to_llvm;
use crate::type_system::rc_analysis::ReuseSources;
use crate::type_system::types::CoreType;
use alloc::collections::BTreeMap;
use inkwell::values::{BasicValueEnum, PointerValue};

/// Lower a local declaration. The analysis provides dead owners from the same scope.
pub(super) fn codegen_let_statement<'context>(
    codegen: &CodegenContext<'context>,
    env: &mut CodegenEnv<'context>,
    binding: &LetBinding,
    initializer: Option<&Expr>,
    reuse_sources: ReuseSources<'_, '_>,
) -> Result<(), CodegenError> {
    if let Some(expression @ &Expr::Loop { .. }) = initializer {
        return codegen_let_destructure_statement(
            codegen,
            env,
            core::slice::from_ref(binding),
            expression,
        );
    }
    if initializer.is_some_and(|expr| {
        crate::codegen::native_generics::bind_template(codegen, env, binding, expr)
    }) {
        return Ok(());
    }
    let declared_type = match (binding.type_annotation.as_ref(), initializer) {
        (Some(annotation), _) => {
            let ty = lower_let_annotation(env, annotation)?;
            if env.is_tagged_sum(&ty)
                && initializer.is_some_and(|expr| {
                    infer_core_type_from_expr(codegen, env, expr) == CoreType::String
                })
            {
                CoreType::String
            } else {
                ty
            }
        }
        (None, Some(expr)) => infer_core_type_from_expr(codegen, env, expr),
        (None, None) => CoreType::Unit,
    };
    // A typed callback is a code pointer or closure, not a way to coerce
    // a scalar into either representation. Validate even for direct IR users
    // which bypass the source checker.
    if matches!(declared_type, CoreType::Function { .. })
        && initializer.is_some_and(|expr| matches!(*expr, Expr::Literal { .. }))
    {
        return Err(CodegenError::new(
            "unsupported type annotation in let binding: a literal cannot initialize a callable",
        ));
    }
    let lowered = initializer
        .map(|expr| codegen_initializer(codegen, env, expr, &declared_type, reuse_sources, None))
        .transpose()?;
    let llvm_type = lowered.as_ref().map_or_else(
        || core_type_to_llvm(codegen.context, &declared_type),
        BasicValueEnum::get_type,
    );
    let alloca = codegen
        .builder
        .build_alloca(llvm_type, binding.name.as_str())?;
    let mut retain = initializer.is_some_and(|expr| {
        result_ownership(codegen, env, expr, &declared_type) == Ownership::Borrowed
    });
    // Even an immutable alias can be rebound through a mutable ref. A later
    // observer must still see the original lexical owner in that case.
    if let Some(&Expr::Identifier { ref name, .. }) =
        initializer.map(crate::codegen::reuse::allocation_root)
    {
        if retain
            && codegen.weak_free
            && llvm_type.is_pointer_type()
            && !binding.is_mutable
            && reuse_sources.after.contains(&name.as_str())
            && env
                .scope_stack
                .last()
                .is_some_and(|frame| frame.contains(name))
            && crate::codegen::binding_store::binding_requires_rc_cleanup(codegen, &declared_type)
        {
            if let Some(slot) = crate::codegen::reuse::local_slot(env, &declared_type, &[name]) {
                let _store = codegen
                    .builder
                    .build_store(slot, llvm_type.into_pointer_type().const_null())?;
                retain = false;
            }
        }
    }
    env.prepare_binding_shadow(&binding.name);
    env.variables.insert(
        binding.name.clone(),
        VariableBinding {
            alloca,
            core_type: declared_type.clone(),
            length: None,
            capacity: None,
            is_mutable: binding.is_mutable,
        },
    );
    env.register_scope_binding(binding.name.as_str());
    if let (Some(expression), Some(value)) = (initializer, lowered) {
        if declared_type == CoreType::String
            && expr_requires_malloc_string_cleanup(codegen, env, expression, &BTreeMap::new())
        {
            mark_binding_malloc_string_cleanup(env, binding.name.as_str());
        }
        initialize_binding_value(
            codegen,
            env,
            binding.name.as_str(),
            value,
            "let.init",
            retain,
        )?;
        record_product_field_metadata(env, binding, expression);
    }
    Ok(())
}

/// Lower a root allocation with the dead owners proved by analysis, or with
/// the old value of a slot that the assignment is about to overwrite.
pub(in crate::codegen) fn codegen_initializer<'context>(
    codegen: &CodegenContext<'context>,
    env: &mut CodegenEnv<'context>,
    expr: &Expr,
    core_type: &CoreType,
    reuse_sources: ReuseSources<'_, '_>,
    overwrite: Option<(&str, PointerValue<'context>)>,
) -> Result<BasicValueEnum<'context>, CodegenError> {
    use crate::codegen::functions_call::array::append;
    use crate::codegen::reuse::{allocation_root, local_slot};
    let root = allocation_root(expr);
    if let Some(args @ &[Expr::Identifier { ref name, .. }, _]) = append::operands(env, root) {
        let slot = overwrite
            .filter(|(target, _)| *target == name.as_str())
            .map(|(_, slot)| slot)
            .or_else(|| {
                // Append exposes the old children through the result. An alias
                // can be acquired *after* donation, beyond any runtime probe.
                // Same-slot assignment above explicitly ends the old lifetime.
                let preserves_children = codegen.weak_free
                    || core_type.array_element_type().is_some_and(|element| {
                        !crate::codegen::binding_store::binding_requires_rc_cleanup(
                            codegen, element,
                        )
                    });
                if preserves_children && reuse_sources.after.contains(&name.as_str()) {
                    local_slot(env, core_type, &[name])
                } else {
                    None
                }
            });
        if slot.is_some() {
            return append::lower(codegen, env, args, slot);
        }
    }
    if !crate::codegen::binding_store::binding_requires_rc_cleanup(codegen, core_type) {
        return codegen_expression(codegen, env, expr, Some(core_type));
    }
    // Every reusable constructor finishes all operand reads before consuming
    // its donor; an owned local can die either just before or in those reads.
    let mut slots = Vec::new();
    if let Some((_, address)) = overwrite {
        slots.push(address);
    } else {
        for name in reuse_sources.before.iter().chain(reuse_sources.after) {
            if let Some(address) = local_slot(env, core_type, &[*name]) {
                if !slots.contains(&address) {
                    slots.push(address);
                }
            }
        }
    }
    let slot = (!slots.is_empty()).then_some(slots.as_slice());
    match (root, core_type) {
        (&Expr::Constructor { .. }, _) => crate::codegen::adts::codegen_constructor_expression(
            codegen,
            env,
            root,
            Some(core_type),
            slot,
        ),
        (&Expr::RecordUpdate { .. }, _) => {
            crate::codegen::adts::adts_record_update::codegen_record_update_reusing(
                codegen,
                env,
                root,
                Some(core_type),
                slot,
            )
        }
        (&Expr::Array { ref elements, .. }, &CoreType::Array(_)) => {
            codegen_array_literal_reusing(codegen, env, elements, Some(core_type), slot)
        }
        (&Expr::StringInterpolation { ref parts, .. }, &CoreType::String) => {
            codegen_string_interpolation_reusing(codegen, env, parts, slot)
        }
        _ => codegen_expression(codegen, env, expr, Some(core_type)),
    }
}

/// Record the automatically derived field indices and identifier aliases.
fn record_product_field_metadata(env: &mut CodegenEnv<'_>, binding: &LetBinding, expr: &Expr) {
    let &Expr::Constructor { ref fields, .. } = expr else {
        return;
    };
    let Some(indices) = product_field_indices_from_constructor(expr) else {
        return;
    };
    env.variable_field_indices
        .insert(binding.name.clone(), indices);
    let aliases: BTreeMap<_, _> = fields
        .iter()
        .filter_map(|field| {
            if let Expr::Identifier { ref name, .. } = field.value {
                return Some((field.name.clone(), name.clone()));
            }
            None
        })
        .collect();
    if !aliases.is_empty() {
        env.variable_field_aliases
            .insert(binding.name.clone(), aliases);
    }
}
