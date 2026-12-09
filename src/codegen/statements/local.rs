//! Local binding initialization and the ownership of its initializer.

extern crate alloc;
use super::codegen_let_destructure_statement;
use super::inference::{infer_core_type_from_expr, lower_let_annotation};
use crate::ast::{Expr, LetBinding};
use crate::codegen::adts::product_field_indices_from_constructor;
use crate::codegen::binding_store::initialize_binding_value;
use crate::codegen::context::CodegenContext;
use crate::codegen::error::CodegenError;
use crate::codegen::expressions::{CodegenEnv, VariableBinding, codegen_expression};
use crate::codegen::expressions_array::{codegen_array_literal_reusing, take_array_reuse_source};
use crate::codegen::scope_tracker::{
    expr_requires_malloc_string_cleanup, mark_binding_malloc_string_cleanup,
};
use crate::codegen::string_ownership::string_expr_needs_retain_at_ownership_boundary;
use crate::codegen::types::core_type_to_llvm;
use crate::type_system::types::CoreType;
use inkwell::values::BasicValueEnum;
use alloc::collections::BTreeMap;

/// Lower a local declaration. The analysis provides dead owners from the same scope.
pub(super) fn codegen_let_statement<'context>(
    codegen: &CodegenContext<'context>,
    env: &mut CodegenEnv<'context>,
    binding: &LetBinding,
    initializer: Option<&Expr>,
    reuse_sources: &[&str],
) -> Result<(), CodegenError> {
    if let Some(expression @ &Expr::Loop { .. }) = initializer {
        return codegen_let_destructure_statement(
            codegen,
            env,
            core::slice::from_ref(binding),
            expression,
        );
    }
    let declared_type = match (binding.type_annotation.as_ref(), initializer) {
        (Some(annotation), _) => lower_let_annotation(env, annotation)?,
        (None, Some(expr)) => infer_core_type_from_expr(codegen, env, expr),
        (None, None) => CoreType::Unit,
    };
    let lowered = initializer
        .map(|expr| codegen_initializer(codegen, env, expr, &declared_type, reuse_sources))
        .transpose()?;
    let llvm_type = lowered.as_ref().map_or_else(
        || core_type_to_llvm(codegen.context, &declared_type),
        BasicValueEnum::get_type,
    );
    let alloca = codegen
        .builder
        .build_alloca(llvm_type, binding.name.as_str())?;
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
        let retain = initializer_borrows_value(expression, &declared_type);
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

/// Parentheses preserve ownership. A field load borrows the array, while
/// indexing and calls may return already-owned values.
fn initializer_borrows_value(mut expr: &Expr, core_type: &CoreType) -> bool {
    if *core_type == CoreType::String {
        return string_expr_needs_retain_at_ownership_boundary(expr);
    }
    while let &Expr::Parenthesized { expr: ref inner, .. } = expr {
        expr = inner;
    }
    matches!(expr, &Expr::Identifier { .. })
        || (matches!(core_type, &CoreType::Array(_)) && matches!(expr, &Expr::Member { .. }))
}

/// Lower only the root array literal with the statement's reuse candidates.
fn codegen_initializer<'context>(
    codegen: &CodegenContext<'context>,
    env: &mut CodegenEnv<'context>,
    expr: &Expr,
    core_type: &CoreType,
    reuse_sources: &[&str],
) -> Result<BasicValueEnum<'context>, CodegenError> {
    if let (&Expr::Array { ref elements, .. }, &CoreType::Array(_)) = (expr, core_type) {
        let previous = take_array_reuse_source(codegen, env, core_type, reuse_sources)?;
        return codegen_array_literal_reusing(codegen, env, elements, Some(core_type), previous);
    }
    codegen_expression(codegen, env, expr, Some(core_type))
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
