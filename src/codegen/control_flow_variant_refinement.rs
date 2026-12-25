//! Branch-local codegen support for nominal sum variant refinements.

extern crate alloc;

use crate::ast::{BinaryOp, Expr};
use crate::codegen::binding_store::{
    binding_requires_rc_cleanup, retain_new_binding_value_if_needed,
};
use crate::codegen::context::CodegenContext;
use crate::codegen::error::CodegenError;
use crate::codegen::expressions::{CodegenEnv, VariableBinding, codegen_expression};
use crate::codegen::types::core_type_to_llvm;
use crate::type_system::types::CoreType;
use alloc::string::String;
use alloc::vec::Vec;

#[derive(Clone)]
pub(super) struct VariantRefinementRequest {
    value: Expr,
    narrowed_identifier: Option<String>,
    variant_type_name: String,
    payload_binding: Option<String>,
}

pub(super) struct AppliedVariantRefinement<'context> {
    narrowed_identifier: Option<(String, VariableBinding<'context>)>,
}

fn variant_type_expression_name(env: &CodegenEnv<'_>, expr: &Expr) -> Option<String> {
    let Expr::Member { object, member, .. } = expr else {
        return None;
    };
    let Expr::Identifier { name, .. } = object.as_ref() else {
        return None;
    };
    let variant_owner = format!("{name}.{member}");
    if env
        .adt_variant_discriminant(variant_owner.as_str())
        .is_none()
        && crate::type_system::terminal_proposal_variant_id(name.as_str(), member.as_str())
            .is_none()
    {
        return None;
    }
    // Refinement changes the field layout, not the family's ownership.
    // A return inside the arm cleans up before lexical types are restored.
    Some(env.adt_layout_key(&variant_owner).to_owned())
}

pub(super) fn variant_refinement_request(
    env: &CodegenEnv<'_>,
    condition: &Expr,
) -> Option<VariantRefinementRequest> {
    match condition {
        Expr::Refinement {
            value,
            variant,
            payload_binding,
            ..
        } => {
            let variant_type_name = variant_type_expression_name(env, variant.as_ref())?;
            // Match the checker's transparent grouping even for synthesized ASTs.
            let mut subject = value.as_ref();
            while let Expr::Parenthesized { expr, .. } = subject {
                subject = expr;
            }
            let narrowed_identifier = if let Expr::Identifier { name, .. } = subject {
                Some(name.clone())
            } else {
                None
            };
            Some(VariantRefinementRequest {
                value: value.as_ref().clone(),
                narrowed_identifier,
                variant_type_name,
                payload_binding: Some(payload_binding.clone()),
            })
        }
        Expr::Binary {
            left,
            operator: BinaryOp::Is,
            right,
            ..
        } => {
            let variant_type_name = variant_type_expression_name(env, right.as_ref())?;
            let Expr::Identifier { name, .. } = left.as_ref() else {
                return None;
            };
            Some(VariantRefinementRequest {
                value: left.as_ref().clone(),
                narrowed_identifier: Some(name.clone()),
                variant_type_name,
                payload_binding: None,
            })
        }
        _ => None,
    }
}

pub(super) fn apply_variant_refinement<'context>(
    codegen_context: &CodegenContext<'context>,
    env: &mut CodegenEnv<'context>,
    request: Option<&VariantRefinementRequest>,
) -> Result<Option<AppliedVariantRefinement<'context>>, CodegenError> {
    let Some(request) = request else {
        return Ok(None);
    };
    // A guard identity has only a name. A successful name comparison
    // neither changes its destructor nor creates storage for payload fields.
    if crate::codegen::statements::inference::infer_core_type_from_expr(
        codegen_context,
        env,
        &request.value,
    ) == CoreType::String
    {
        if request.payload_binding.is_some() {
            return Err(CodegenError::new(
                "cannot extract a variant payload from an error identity; compare its variant without `into`",
            ));
        }
        return Ok(None);
    }
    let variant_core_type = CoreType::Generic {
        name: request.variant_type_name.clone(),
        type_args: Vec::new(),
    };

    let mut applied = AppliedVariantRefinement {
        narrowed_identifier: None,
    };

    if let Some(identifier) = &request.narrowed_identifier {
        if let Some(previous) = env.variables.get(identifier.as_str()).cloned() {
            let mut narrowed = previous.clone();
            narrowed.core_type = variant_core_type.clone();
            env.variables.insert(identifier.clone(), narrowed);
            applied.narrowed_identifier = Some((identifier.clone(), previous));
        }
    }

    if let Some(payload_binding) = &request.payload_binding {
        let payload_alloca = if let Some(identifier) = &request.narrowed_identifier {
            env.variables
                .get(identifier.as_str())
                .map(|binding| binding.alloca)
        } else {
            None
        };
        let payload_alloca = if let Some(slot) = payload_alloca {
            if binding_requires_rc_cleanup(codegen_context, &variant_core_type) {
                let value = codegen_context
                    .builder
                    .build_load(slot, "refinement.owner.load")?;
                retain_new_binding_value_if_needed(codegen_context, &variant_core_type, value)?;
                let alloca = codegen_context
                    .builder
                    .build_alloca(value.get_type(), "refinement.owner")?;
                let store = codegen_context.builder.build_store(alloca, value)?;
                crate::codegen::suspension::ownership::publish(
                    codegen_context,
                    &variant_core_type,
                    store,
                )?;
                alloca
            } else {
                slot
            }
        } else {
            let llvm_type = core_type_to_llvm(codegen_context.context, &variant_core_type);
            let alloca = codegen_context
                .builder
                .build_alloca(llvm_type, &env.next_name("refinement.payload.alloca"))?;
            let value = codegen_expression(codegen_context, env, &request.value, None)?;
            let store = codegen_context.builder.build_store(alloca, value)?;
            crate::codegen::suspension::ownership::publish(
                codegen_context,
                &variant_core_type,
                store,
            )?;
            alloca
        };
        env.prepare_binding_shadow(payload_binding);
        env.variables.insert(
            payload_binding.clone(),
            VariableBinding {
                alloca: payload_alloca,
                core_type: variant_core_type,
                length: None,
                capacity: None,
                is_mutable: false,
            },
        );
        env.register_scope_binding(payload_binding.as_str());
    }

    Ok(Some(applied))
}

pub(super) fn restore_variant_refinement<'context>(
    env: &mut CodegenEnv<'context>,
    applied: Option<AppliedVariantRefinement<'context>>,
) {
    let Some(applied) = applied else {
        return;
    };
    if let Some((name, previous)) = applied.narrowed_identifier {
        env.variables.insert(name, previous);
    }
}
