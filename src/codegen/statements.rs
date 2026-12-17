#![allow(
    clippy::all,
    clippy::arithmetic_side_effects,
    clippy::cognitive_complexity,
    clippy::needless_pass_by_ref_mut,
    clippy::missing_docs_in_private_items,
    clippy::pattern_type_mismatch,
    clippy::too_many_lines,
    reason = "internal codegen implementation module"
)]
extern crate alloc;
pub(crate) mod store_mode;
use self::store_mode::assignment_store_mode;

use crate::ast::{Expr, LabeledValue, LetBinding, Stmt};
use crate::codegen::binding_store::{
    StoreMode, initialize_binding_value, store_binding_overwrite_rc_safe,
    store_binding_overwrite_rc_safe_with_mode,
};
use crate::codegen::context::CodegenContext;
use crate::codegen::control_flow::{
    codegen_if_statement, codegen_loop_expression_into_slots, codegen_loop_statement,
    codegen_return_statement_reusing,
};
use crate::codegen::error::CodegenError;
use crate::codegen::error_abi::build_error_aggregate;
use crate::codegen::expressions::{CodegenEnv, VariableBinding, codegen_expression};
use crate::codegen::expressions_array::codegen_identifier_indexed_array_assignment;
use crate::codegen::scope_tracker::{
    cleanup_scopes_to_depth_preserving_codegen_env,
    infer_loop_break_binding_requires_malloc_string_cleanup, mark_binding_malloc_string_cleanup,
};
use crate::codegen::types::core_type_to_llvm;
use crate::type_system::types::CoreType;
use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::vec::Vec;
use inkwell::values::{BasicValue, FunctionValue};

#[path = "statements/inference.rs"]
#[doc = "Expression and annotation type inference helpers for statement lowering."]
pub(super) mod inference;
mod local;
pub(super) use self::local::codegen_initializer;
use self::local::codegen_let_statement;
#[path = "statements/runtime_type_info.rs"]
#[doc = "Runtime return and guard-success type mapping helpers for statement lowering."]
mod runtime_type_info;
#[path = "statements/using_cleanup.rs"]
#[doc = "Using statement scope-cleanup lowering helpers."]
mod using_cleanup;
use self::inference::{ast_type_to_core_type_for_let, infer_core_type_from_expr};
pub(super) use self::runtime_type_info::infer_guard_success_core_type;
use self::runtime_type_info::{known_guard_success_type, known_runtime_return_type};
pub(super) use self::using_cleanup::cleanup_registration_for_type;
use self::using_cleanup::{codegen_using_statement, mark_success, mark_transfer, prepare_flag};

/// Lower one typed statement into LLVM IR side effects.
pub fn codegen_statement<'context>(
    codegen_context: &CodegenContext<'context>,
    env: &mut CodegenEnv<'context>,
    stmt: &Stmt,
) -> Result<(), CodegenError> {
    codegen_statement_on_edge(codegen_context, env, stmt, &[])
}

/// Lower an exactly-once edge with owners proved dead at its merge.
pub(super) fn codegen_statement_on_edge<'context>(
    codegen_context: &CodegenContext<'context>,
    env: &mut CodegenEnv<'context>,
    stmt: &Stmt,
    inherited: &[&str],
) -> Result<(), CodegenError> {
    match *stmt {
        Stmt::Testing { ref statement, .. } => {
            crate::codegen::native_assertions::codegen_testing_statement(
                codegen_context,
                env,
                statement,
            )
        }
        Stmt::Let {
            ref binding,
            ref initializer,
            ..
        } => codegen_let_statement(
            codegen_context,
            env,
            binding,
            initializer.as_ref(),
            crate::type_system::rc_analysis::ReuseSources {
                before: inherited,
                after: inherited,
            },
        ),
        Stmt::LetDestructure {
            ref bindings,
            ref initializer,
            ..
        } => codegen_let_destructure_statement(
            codegen_context,
            env,
            bindings.as_slice(),
            initializer,
        ),
        Stmt::Assignment {
            ref target,
            ref value,
            ..
        } => codegen_assignment(codegen_context, env, target, value),
        Stmt::If {
            ref condition,
            ref then_branch,
            ref else_branch,
            ..
        } => codegen_if_statement(
            codegen_context,
            env,
            condition,
            then_branch.as_ref(),
            else_branch.as_deref(),
            [inherited, inherited],
        ),
        Stmt::Guard {
            ref expression,
            ref success_binding,
            ref success_bindings,
            ref error_binding,
            ref else_body,
            ..
        } => codegen_guard_statement(
            codegen_context,
            env,
            expression.as_ref(),
            success_binding.as_deref(),
            success_bindings.as_slice(),
            error_binding.as_str(),
            else_body.as_ref(),
        ),
        Stmt::For { .. } | Stmt::While { .. } | Stmt::Loop { .. } => {
            if !inherited.is_empty() {
                return Err(CodegenError::new(
                    "loop backedge cannot consume inherited owners",
                ));
            }
            codegen_loop_statement(codegen_context, env, stmt)
        }
        Stmt::PropagateGuardError {
            ref error_binding, ..
        } => {
            codegen_guard_error_propagation_statement(codegen_context, env, error_binding.as_str())
        }
        Stmt::Return { ref values, .. } => codegen_return_statement_reusing(
            codegen_context,
            env,
            values.as_slice(),
            crate::type_system::rc_analysis::ReuseSources {
                before: inherited,
                after: inherited,
            },
        ),
        Stmt::Block { ref statements, .. } => {
            let _block_scope_depth = env.enter_scope();
            let analysis =
                crate::type_system::rc_analysis::RcAnalysis::analyze_block(statements, inherited)
                    .map_err(CodegenError::new)?;
            for (index, statement) in statements.iter().enumerate() {
                let step = analysis.step(index, statement);
                if env
                    .scope_stack
                    .last()
                    .is_none_or(|frame| frame.declaration_count() < step.unwind)
                {
                    return Err(CodegenError::new(
                        "missing cleanup registration on exceptional edge",
                    ));
                }
                let candidates = step.sources;
                super::reuse::release_dead_locals(codegen_context, env, step.entry)?;
                if let &Stmt::Let {
                    ref binding,
                    ref initializer,
                    ..
                } = statement
                {
                    codegen_let_statement(
                        codegen_context,
                        env,
                        binding,
                        initializer.as_ref(),
                        candidates,
                    )?;
                    if !env.scope_stack.last().is_some_and(|frame| {
                        frame.contains(&binding.name) || frame.templates.contains_key(&binding.name)
                    }) {
                        return Err(CodegenError::new("unregistered local cleanup slot"));
                    }
                } else if let &Stmt::Return { ref values, .. } = statement {
                    codegen_return_statement_reusing(
                        codegen_context,
                        env,
                        values.as_slice(),
                        candidates,
                    )?;
                } else if let &Stmt::If {
                    ref condition,
                    ref then_branch,
                    ref else_branch,
                    ..
                } = statement
                {
                    codegen_if_statement(
                        codegen_context,
                        env,
                        condition,
                        then_branch,
                        else_branch.as_deref(),
                        [&step.edges.taken, &step.edges.alternate],
                    )?;
                } else if matches!(
                    *statement,
                    Stmt::Block { .. } | Stmt::For { .. } | Stmt::While { .. } | Stmt::Loop { .. }
                ) {
                    codegen_statement_on_edge(codegen_context, env, statement, &step.edges.taken)?;
                } else {
                    codegen_statement(codegen_context, env, statement)?;
                }
                if codegen_context
                    .builder
                    .get_insert_block()
                    .is_none_or(|block| block.get_terminator().is_some())
                {
                    break;
                }
                if !step.merge.is_empty() {
                    super::reuse::release_dead_locals(codegen_context, env, step.merge)?;
                }
            }
            if let Some(current_block) = codegen_context.builder.get_insert_block() {
                if current_block.get_terminator().is_none() {
                    crate::codegen::scope_tracker::cleanup_scopes_to_depth_with_malloc_string_release(
                        codegen_context,
                        env,
                        env.current_scope_depth().saturating_sub(1),
                        &[],
                    )?;
                } else {
                    unwind_scope_without_cleanup(env);
                }
            } else {
                unwind_scope_without_cleanup(env);
            }
            Ok(())
        }
        Stmt::Defer { ref expr, .. } => using_cleanup::register_defer(codegen_context, env, expr),
        Stmt::Expression { ref expr, .. } => {
            codegen_discarded_expression(codegen_context, env, expr)
        }
        Stmt::Break { ref values, .. } => {
            codegen_break_statement(codegen_context, env, values.as_slice())
        }
        Stmt::Continue { ref values, .. } => {
            codegen_continue_statement(codegen_context, env, values.as_slice())
        }
        Stmt::Using {
            ref binding,
            ref acquisition,
            ref body,
            ..
        } => codegen_using_statement(codegen_context, env, binding, acquisition, body.as_ref()),
        Stmt::Comment { .. } => Ok(()),
    }
}

/// Expression statements own fresh results until the statement discards them.
pub(super) fn codegen_discarded_expression<'context>(
    codegen: &CodegenContext<'context>,
    env: &mut CodegenEnv<'context>,
    expr: &Expr,
) -> Result<(), CodegenError> {
    let value = codegen_expression(codegen, env, expr, None)?;
    // Direct error propagation has already retired the lexical prefix and
    // returned. Its unit placeholder is not another copy of the operand.
    if codegen
        .builder
        .get_insert_block()
        .is_some_and(|block| block.get_terminator().is_some())
    {
        return Ok(());
    }
    if (value.is_pointer_value() || value.is_struct_value())
        && !crate::codegen::binding_store::value_expr_is_borrowed(env, expr)
    {
        let core_type = infer_core_type_from_expr(codegen, env, expr);
        crate::codegen::binding_store::release_binding_value_if_needed(
            codegen,
            &core_type,
            value,
            "discarded expression",
        )?;
    }
    Ok(())
}

pub(crate) fn unwind_scope_without_cleanup<'context>(env: &mut CodegenEnv<'context>) {
    env.discard_scope();
}

/// Lower a destructuring `let` from a loop expression or ordinary multi-return call.
fn codegen_let_destructure_statement<'context>(
    codegen_context: &CodegenContext<'context>,
    env: &mut CodegenEnv<'context>,
    bindings: &[LetBinding],
    initializer: &Expr,
) -> Result<(), CodegenError> {
    if let Expr::Loop { ref body, .. } = *initializer {
        let mut slots = Vec::new();
        let mut labels = Vec::new();
        let mut staged_bindings = Vec::new();
        for binding in bindings {
            let binding_type = if let Some(annotation) = binding.type_annotation.as_ref() {
                inference::lower_let_annotation(env, annotation)?
            } else {
                infer_loop_break_binding_type(
                    codegen_context,
                    env,
                    body.as_ref(),
                    bindings,
                    binding.name.as_str(),
                )
            };
            let slot_type = core_type_to_llvm(codegen_context.context, &binding_type);
            let alloca = codegen_context
                .builder
                .build_alloca(slot_type, binding.name.as_str())?;
            slots.push(alloca);
            labels.push(
                binding
                    .returned_label
                    .clone()
                    .unwrap_or_else(|| binding.name.clone()),
            );
            let is_malloc_string = binding_type == CoreType::String
                && infer_loop_break_binding_requires_malloc_string_cleanup(
                    codegen_context,
                    env,
                    body.as_ref(),
                    bindings,
                    binding.name.as_str(),
                );
            staged_bindings.push((
                binding,
                VariableBinding {
                    alloca,
                    core_type: binding_type,
                    length: None,
                    capacity: None,
                    is_mutable: binding.is_mutable,
                },
                is_malloc_string,
            ));
        }

        codegen_loop_expression_into_slots(codegen_context, env, body.as_ref(), &slots, &labels)?;
        for (binding, value, is_malloc_string) in staged_bindings {
            env.prepare_binding_shadow(&binding.name);
            env.variables.insert(binding.name.clone(), value);
            env.register_scope_binding(binding.name.as_str());
            if is_malloc_string {
                mark_binding_malloc_string_cleanup(env, binding.name.as_str());
            }
        }
        return Ok(());
    }

    let producer = match initializer {
        Expr::Propagate { call, .. } => call.as_ref(),
        other => other,
    };
    let mut return_types = inference::producer_types(codegen_context, env, producer)
        .ok_or_else(|| CodegenError::new("could not infer destructured result types"))?;
    if matches!(*initializer, Expr::Propagate { .. }) && return_types.len() == bindings.len() + 1 {
        let _trailing_error_type = return_types.pop();
    }
    if return_types.len() != bindings.len() {
        return Err(CodegenError::new(format!(
            "destructuring let expected {} values but call returns {}",
            bindings.len(),
            return_types.len()
        )));
    }

    // Evaluate before publishing outputs that may shadow operand bindings.
    let aggregate = codegen_expression(codegen_context, env, initializer, None)?;
    for (binding, binding_type) in bindings.iter().zip(return_types.iter()) {
        let storage_type = if let Some(annotation) = binding.type_annotation.as_ref() {
            inference::lower_let_annotation(env, annotation)?
        } else {
            binding_type.clone()
        };
        let slot_type = core_type_to_llvm(codegen_context.context, &storage_type);
        let alloca = codegen_context
            .builder
            .build_alloca(slot_type, binding.name.as_str())?;
        codegen_context
            .builder
            .build_store(alloca, slot_type.const_zero())?;
        env.prepare_binding_shadow(&binding.name);
        env.variables.insert(
            binding.name.clone(),
            VariableBinding {
                alloca,
                core_type: storage_type.clone(),
                length: None,
                capacity: None,
                is_mutable: binding.is_mutable,
            },
        );
        env.register_scope_binding(binding.name.as_str());
        if storage_type == CoreType::String {
            mark_binding_malloc_string_cleanup(env, binding.name.as_str());
        }
    }

    let struct_value = if aggregate.is_struct_value() {
        aggregate.into_struct_value()
    } else {
        return Err(CodegenError::new(String::from(
            "multi-return call did not lower to an aggregate value",
        )));
    };
    for (index, binding) in bindings.iter().enumerate() {
        let extracted = codegen_context
            .builder
            .build_extract_value(
                struct_value,
                u32::try_from(index)
                    .map_err(|conversion_error| CodegenError::new(format!("{conversion_error}")))?,
                env.next_name("destructure.call.extract").as_str(),
            )?
            .as_basic_value_enum();
        initialize_binding_value(
            codegen_context,
            env,
            binding.name.as_str(),
            extracted,
            "let.destructure.call.init",
            false,
        )?;
    }

    Ok(())
}

/// Lower a `break` statement using the active loop frame.
fn codegen_break_statement<'context>(
    codegen_context: &CodegenContext<'context>,
    env: &mut CodegenEnv<'context>,
    values: &[LabeledValue],
) -> Result<(), CodegenError> {
    let loop_context = env
        .current_loop()
        .cloned()
        .ok_or_else(|| CodegenError::new(String::from("break used outside of loop body")))?;
    let staged = store_break_values_into_slots(
        codegen_context,
        env,
        values,
        loop_context.break_slots.as_slice(),
        loop_context.break_labels.as_slice(),
    )?;
    if !staged.is_empty() && env.needs_staged_exit(loop_context.scope_depth) {
        env.cleanup_staged_break(codegen_context, loop_context.scope_depth, staged)?;
    } else {
        cleanup_scopes_to_depth_preserving_codegen_env(
            codegen_context,
            env,
            loop_context.scope_depth,
            &[],
        )?;
    }
    let _branch = codegen_context
        .builder
        .build_unconditional_branch(loop_context.break_target)?;
    let continuation = codegen_context
        .context
        .append_basic_block(current_function(codegen_context)?, "break.after");
    codegen_context.builder.position_at_end(continuation);
    Ok(())
}

/// Lower a `continue` statement using the active loop frame.
fn codegen_continue_statement<'context>(
    codegen_context: &CodegenContext<'context>,
    env: &mut CodegenEnv<'context>,
    values: &[LabeledValue],
) -> Result<(), CodegenError> {
    if !values.is_empty() {
        return Err(CodegenError::new(String::from(
            "continue payloads are not supported during code generation",
        )));
    }

    let loop_context = env
        .current_loop()
        .cloned()
        .ok_or_else(|| CodegenError::new(String::from("continue used outside of loop body")))?;
    cleanup_scopes_to_depth_preserving_codegen_env(
        codegen_context,
        env,
        loop_context.scope_depth,
        &[],
    )?;
    let _branch = codegen_context
        .builder
        .build_unconditional_branch(loop_context.continue_target)?;
    let continuation = codegen_context
        .context
        .append_basic_block(current_function(codegen_context)?, "continue.after");
    codegen_context.builder.position_at_end(continuation);
    Ok(())
}

/// Store loop-break payload values into pre-allocated binding slots.
fn store_break_values_into_slots<'context>(
    codegen_context: &CodegenContext<'context>,
    env: &mut CodegenEnv<'context>,
    values: &[LabeledValue],
    break_slots: &[inkwell::values::PointerValue<'context>],
    break_labels: &[String],
) -> Result<Vec<VariableBinding<'context>>, CodegenError> {
    if break_slots.is_empty() {
        return Ok(Vec::new());
    }

    // Each result needs an independent share. Keep previous results rooted
    // until every operand completed; propagation unwinds this frame too.
    env.enter_operand_scope();
    let mut results = Vec::with_capacity(break_slots.len());
    for (index, slot) in break_slots.iter().copied().enumerate() {
        let matching_value = break_labels
            .get(index)
            .and_then(|label| values.iter().find(|value| value.label == *label))
            .or_else(|| values.get(index));
        let value = matching_value.ok_or_else(|| CodegenError::new("missing loop break result"))?;
        let ty = inference::infer_core_type_from_expr(codegen_context, env, &value.value);
        let result = super::binding_store::lower_held_operand(
            codegen_context,
            env,
            &value.value,
            Some(&ty),
        )?;
        results.push((slot, result, ty));
    }
    // The destination slots belong to the enclosing scope only after the
    // entire operand prefix has succeeded. Every break must publish the same
    // identities before joining the continuation after the loop.
    let mut staged = Vec::with_capacity(results.len());
    for (slot, result, ty) in results {
        let store = codegen_context.builder.build_store(slot, result)?;
        super::suspension::ownership::publish(codegen_context, &ty, store)?;
        staged.push(VariableBinding {
            alloca: slot,
            core_type: ty,
            length: None,
            capacity: None,
            is_mutable: false,
        });
    }
    env.finish_construction(codegen_context)?;
    Ok(staged)
}

fn infer_loop_break_binding_type<'context>(
    codegen_context: &CodegenContext<'context>,
    env: &CodegenEnv<'context>,
    stmt: &Stmt,
    bindings: &[LetBinding],
    binding_name: &str,
) -> CoreType {
    let mut local_bindings = BTreeMap::new();
    infer_loop_break_binding_type_with_locals(
        codegen_context,
        env,
        stmt,
        bindings,
        binding_name,
        &mut local_bindings,
    )
}

fn infer_loop_break_binding_type_with_locals<'context>(
    codegen_context: &CodegenContext<'context>,
    env: &CodegenEnv<'context>,
    stmt: &Stmt,
    bindings: &[LetBinding],
    binding_name: &str,
    local_bindings: &mut BTreeMap<String, CoreType>,
) -> CoreType {
    match stmt {
        &Stmt::Break { ref values, .. } => {
            let selected_value = if bindings.len() == 1 {
                values.first()
            } else {
                values
                    .iter()
                    .find(|value| value.label == binding_name)
                    .or_else(|| {
                        bindings
                            .iter()
                            .position(|binding| binding.name == binding_name)
                            .and_then(|index| values.get(index))
                    })
            };
            selected_value.map_or(CoreType::Int64, |value| {
                infer_loop_break_value_type(codegen_context, env, &value.value, local_bindings)
            })
        }
        &Stmt::Block { ref statements, .. } => {
            let mut scoped_bindings = local_bindings.clone();
            for statement in statements {
                let inferred = infer_loop_break_binding_type_with_locals(
                    codegen_context,
                    env,
                    statement,
                    bindings,
                    binding_name,
                    &mut scoped_bindings,
                );
                if inferred != CoreType::Int64 {
                    return inferred;
                }
                register_inferred_local_binding(
                    codegen_context,
                    env,
                    statement,
                    &mut scoped_bindings,
                );
            }
            CoreType::Int64
        }
        &Stmt::If {
            ref then_branch,
            ref else_branch,
            ..
        } => {
            let mut then_bindings = local_bindings.clone();
            let then_type = infer_loop_break_binding_type_with_locals(
                codegen_context,
                env,
                then_branch.as_ref(),
                bindings,
                binding_name,
                &mut then_bindings,
            );
            if then_type != CoreType::Int64 {
                return then_type;
            }
            else_branch.as_deref().map_or(CoreType::Int64, |else_stmt| {
                let mut else_bindings = local_bindings.clone();
                infer_loop_break_binding_type_with_locals(
                    codegen_context,
                    env,
                    else_stmt,
                    bindings,
                    binding_name,
                    &mut else_bindings,
                )
            })
        }
        &Stmt::Guard { ref else_body, .. }
        | &Stmt::Loop {
            body: ref else_body,
            ..
        } => {
            let mut nested_bindings = local_bindings.clone();
            infer_loop_break_binding_type_with_locals(
                codegen_context,
                env,
                else_body.as_ref(),
                bindings,
                binding_name,
                &mut nested_bindings,
            )
        }
        &Stmt::Using { ref body, .. }
        | &Stmt::While { ref body, .. }
        | &Stmt::For { ref body, .. } => {
            let mut nested_bindings = local_bindings.clone();
            infer_loop_break_binding_type_with_locals(
                codegen_context,
                env,
                body.as_ref(),
                bindings,
                binding_name,
                &mut nested_bindings,
            )
        }
        _ => CoreType::Int64,
    }
}

fn infer_loop_break_value_type<'context>(
    codegen_context: &CodegenContext<'context>,
    env: &CodegenEnv<'context>,
    expr: &Expr,
    local_bindings: &BTreeMap<String, CoreType>,
) -> CoreType {
    if let Some(ty) = inference::loop_local_type(codegen_context, env, expr, local_bindings) {
        return ty;
    }

    if let &Expr::Call { ref callee, .. } = expr {
        if let &Expr::Identifier { ref name, .. } = callee.as_ref() {
            if let Some(runtime_name) = env.imported_functions.get(name) {
                if runtime_name == "string_join" {
                    return CoreType::String;
                }
                if let Some(runtime_type) = known_runtime_return_type(runtime_name.as_str()) {
                    return runtime_type;
                }
            }
            if name == "string_join" {
                return CoreType::String;
            }
            if let Some(runtime_type) = known_runtime_return_type(name.as_str()) {
                return runtime_type;
            }
        }
    }

    infer_core_type_from_expr(codegen_context, env, expr)
}

fn infer_named_guard_success_type<'context>(
    env: &CodegenEnv<'context>,
    expression: &Expr,
) -> Option<CoreType> {
    let Expr::Call { ref callee, .. } = *expression else {
        return None;
    };
    let Expr::Identifier { ref name, .. } = *callee.as_ref() else {
        return None;
    };

    env.imported_functions
        .get(name)
        .and_then(|runtime_name| known_guard_success_type(runtime_name.as_str()))
        .or_else(|| known_guard_success_type(name.as_str()))
}

fn register_inferred_local_binding<'context>(
    codegen_context: &CodegenContext<'context>,
    env: &CodegenEnv<'context>,
    stmt: &Stmt,
    local_bindings: &mut BTreeMap<String, CoreType>,
) {
    if let &Stmt::Let {
        ref binding,
        initializer: Some(ref initializer),
        ..
    } = stmt
    {
        let binding_type = binding.type_annotation.as_ref().map_or_else(
            || infer_loop_break_value_type(codegen_context, env, initializer, local_bindings),
            |annotation| ast_type_to_core_type_for_let(annotation).unwrap_or(CoreType::Int64),
        );
        local_bindings.insert(binding.name.clone(), binding_type);
        return;
    }

    if let Stmt::Guard {
        expression,
        success_binding,
        success_binding_type,
        success_bindings,
        ..
    } = stmt
    {
        if let Some(binding_name) = success_binding.as_ref() {
            let binding_type = success_binding_type
                .as_ref()
                .and_then(|annotation| ast_type_to_core_type_for_let(annotation).ok())
                .or_else(|| infer_named_guard_success_type(env, expression.as_ref()))
                .unwrap_or(CoreType::Int64);
            local_bindings.insert(binding_name.clone(), binding_type);
        }

        for binding in success_bindings {
            let binding_type = binding
                .type_annotation
                .as_ref()
                .and_then(|annotation| ast_type_to_core_type_for_let(annotation).ok())
                .or_else(|| infer_named_guard_success_type(env, expression.as_ref()))
                .unwrap_or(CoreType::Int64);
            local_bindings.insert(binding.name.clone(), binding_type);
        }
    }
}

/// Lower a simple identifier assignment into a store.
fn codegen_assignment<'context>(
    codegen_context: &CodegenContext<'context>,
    env: &mut CodegenEnv<'context>,
    target: &Expr,
    value: &Expr,
) -> Result<(), CodegenError> {
    match *target {
        Expr::Identifier { ref name, .. } => {
            let Some(binding_snapshot) = env.variables.get(name) else {
                return Err(CodegenError::new(format!(
                    "assignment target '{name}' not found"
                )));
            };
            if !binding_snapshot.is_mutable {
                return Err(CodegenError::new(format!(
                    "cannot assign to immutable variable: {name}"
                )));
            }
            let binding_type = binding_snapshot.core_type.clone();
            if binding_type == CoreType::String || env.is_tagged_sum(&binding_type) {
                let rhs = infer_core_type_from_expr(codegen_context, env, value);
                if (binding_type == CoreType::String && env.is_tagged_sum(&rhs))
                    || (rhs == CoreType::String && env.is_tagged_sum(&binding_type))
                {
                    return Err(CodegenError::new(
                        "cannot mix a tagged payload and an error identity in one mutable binding",
                    ));
                }
            }
            let owns_target = env.scope_stack.iter().any(|scope| scope.contains(name));
            let overwrite = owns_target.then_some((name.as_str(), binding_snapshot.alloca));
            let rhs_value = local::codegen_initializer(
                codegen_context,
                env,
                value,
                &binding_type,
                crate::type_system::rc_analysis::ReuseSources::default(),
                overwrite,
            )?;
            match assignment_store_mode(codegen_context, env, value, &binding_type) {
                StoreMode::Retain => store_binding_overwrite_rc_safe(
                    codegen_context,
                    env,
                    name.as_str(),
                    rhs_value,
                    "assign",
                ),
                StoreMode::TakeOwned => store_binding_overwrite_rc_safe_with_mode(
                    codegen_context,
                    env,
                    name.as_str(),
                    rhs_value,
                    "assign",
                    StoreMode::TakeOwned,
                ),
            }
        }
        Expr::Member { .. }
            if codegen_context
                .builder
                .get_insert_block()
                .and_then(inkwell::basic_block::BasicBlock::get_parent)
                .is_some_and(|function| {
                    codegen_context.native_function_outcome(function).is_some()
                }) =>
        {
            crate::codegen::adts::adts_borrow::assign_field(codegen_context, env, target, value)
        }
        Expr::Index {
            ref object,
            ref index,
            ..
        } => codegen_identifier_indexed_array_assignment(
            codegen_context,
            env,
            object.as_ref(),
            index.as_ref(),
            value,
        ),
        _ => Err(CodegenError::new(String::from(
            "assignment target must be an identifier or identifier-backed index expression",
        ))),
    }
}

/// Lower a guard statement by evaluating and binding the success value.
#[expect(
    clippy::too_many_lines,
    reason = "guard statement codegen requires handling multiple cases"
)]
fn codegen_guard_statement<'context>(
    codegen_context: &CodegenContext<'context>,
    env: &mut CodegenEnv<'context>,
    expression: &Expr,
    success_binding: Option<&str>,
    success_bindings: &[LetBinding],
    error_binding: &str,
    else_body: &Stmt,
) -> Result<(), CodegenError> {
    let (value, upgraded_type) =
        super::weak_references::guard_subject(codegen_context, env, expression, None)?;
    if value.is_struct_value() {
        let struct_value = value.into_struct_value();
        let field_count = struct_value.get_type().count_fields();
        if field_count >= 2 {
            let error_field_index = crate::codegen::error_abi::error_field_index(field_count);
            let error_value = codegen_context.builder.build_extract_value(
                struct_value,
                error_field_index,
                env.next_name("guard.err").as_str(),
            )?;

            if error_value.is_pointer_value() {
                let uses_multi_bindings = success_bindings.len() > 1
                    || success_bindings
                        .first()
                        .is_some_and(|binding| binding.returned_label.is_some());
                let current_fn = current_function(codegen_context)?;
                let success_block = codegen_context
                    .context
                    .append_basic_block(current_fn, env.next_name("guard.success").as_str());
                let else_block = codegen_context
                    .context
                    .append_basic_block(current_fn, env.next_name("guard.else").as_str());
                let merge_block = codegen_context
                    .context
                    .append_basic_block(current_fn, env.next_name("guard.merge").as_str());

                let mut success_slots = Vec::new();
                let mut success_slot_types = Vec::new();
                if uses_multi_bindings {
                    let mut return_types =
                        inference::producer_types(codegen_context, env, expression).ok_or_else(
                            || {
                                CodegenError::new(String::from(
                                    "could not infer guard destructured call return types",
                                ))
                            },
                        )?;
                    if return_types.len() == success_bindings.len() + 1 {
                        let _trailing_error_type = return_types.pop();
                    }
                    if return_types.len() != success_bindings.len() {
                        return Err(CodegenError::new(format!(
                            "guard destructuring expected {} values but call returns {}",
                            success_bindings.len(),
                            return_types.len()
                        )));
                    }
                    for (binding, binding_type) in success_bindings.iter().zip(return_types.iter())
                    {
                        let slot_type = core_type_to_llvm(codegen_context.context, binding_type);
                        success_slots.push(
                            codegen_context
                                .builder
                                .build_alloca(slot_type, binding.name.as_str())?,
                        );
                        success_slot_types.push(binding_type.clone());
                    }
                }

                let error_ptr = error_value.into_pointer_value();
                let using_cleanup_success_flag = prepare_flag(codegen_context, env, expression)?;
                let is_success = codegen_context
                    .builder
                    .build_is_null(error_ptr, env.next_name("guard.is_success").as_str())?;
                let branch = codegen_context.builder.build_conditional_branch(
                    is_success,
                    success_block,
                    else_block,
                )?;
                codegen_context.builder.position_at_end(success_block);
                let success_binding_name = success_binding.unwrap_or("");
                let success_alloca = if !uses_multi_bindings && error_field_index > 0 {
                    let (normalized_success_value, success_core_type) =
                        super::functions_call::guard_payload(
                            codegen_context,
                            env,
                            expression,
                            struct_value,
                            upgraded_type,
                        )?;
                    // Only the zeroed storage must dominate both paths.
                    codegen_context.builder.position_before(&branch);
                    let alloca = codegen_context
                        .builder
                        .build_alloca(normalized_success_value.get_type(), success_binding_name)?;
                    let _success_init = codegen_context
                        .builder
                        .build_store(alloca, normalized_success_value.get_type().const_zero())?;
                    success_slot_types.push(success_core_type.clone());
                    success_slots.push(alloca);
                    Some((alloca, normalized_success_value, success_core_type))
                } else {
                    None
                };

                codegen_context.builder.position_at_end(success_block);
                mark_success(codegen_context, using_cleanup_success_flag)?;
                if uses_multi_bindings {
                    for (index, success_slot) in success_slots.iter().enumerate() {
                        let success_value = codegen_context
                            .builder
                            .build_extract_value(
                                struct_value,
                                u32::try_from(index).map_err(|conversion_error| {
                                    CodegenError::new(format!("{conversion_error}"))
                                })?,
                                env.next_name("guard.ok.multi").as_str(),
                            )?
                            .as_basic_value_enum();
                        let store = codegen_context
                            .builder
                            .build_store(*success_slot, success_value)?;
                        super::suspension::ownership::publish(
                            codegen_context,
                            &success_slot_types[index],
                            store,
                        )?;
                    }
                } else if let Some((success_slot, normalized_success_value, ref ty)) =
                    success_alloca
                {
                    if success_binding.is_some() {
                        let store = codegen_context
                            .builder
                            .build_store(success_slot, normalized_success_value)?;
                        super::suspension::ownership::publish(codegen_context, ty, store)?;
                    } else {
                        super::binding_store::release_binding_value_if_needed(
                            codegen_context,
                            ty,
                            normalized_success_value,
                            "discarded guard success",
                        )?;
                    }
                }
                if let Some(block) = codegen_context.builder.get_insert_block() {
                    if block.get_terminator().is_none() {
                        let _jump_merge = codegen_context
                            .builder
                            .build_unconditional_branch(merge_block)?;
                    }
                }

                codegen_context.builder.position_at_end(else_block);
                let cleanup_flag = using_cleanup_success_flag.as_ref().copied();
                mark_transfer(codegen_context, env, expression, error_ptr, cleanup_flag)?;
                let _else_scope_depth = env.enter_scope();
                let error_alloca = codegen_context
                    .builder
                    .build_alloca(error_value.get_type(), error_binding)?;
                let store = codegen_context
                    .builder
                    .build_store(error_alloca, error_value)?;
                super::suspension::ownership::publish(codegen_context, &CoreType::String, store)?;
                env.prepare_binding_shadow(error_binding);
                env.variables.insert(
                    error_binding.to_owned(),
                    VariableBinding {
                        alloca: error_alloca,
                        core_type: CoreType::String,
                        length: None,
                        capacity: None,
                        is_mutable: false,
                    },
                );
                env.register_scope_binding(error_binding);
                env.push_active_guard_error_slot(error_alloca);

                codegen_statement(codegen_context, env, else_body)?;

                let popped_guard_error_slot = env.pop_active_guard_error_slot();
                debug_assert!(
                    popped_guard_error_slot == Some(error_alloca),
                    "guard error slot stack should unwind in LIFO order"
                );

                if let Some(block) = codegen_context.builder.get_insert_block() {
                    if block.get_terminator().is_none() {
                        crate::codegen::scope_tracker::cleanup_scopes_to_depth_with_malloc_string_release(
                            codegen_context,
                            env,
                            env.current_scope_depth().saturating_sub(1),
                            &[],
                        )?;
                    } else {
                        unwind_scope_without_cleanup(env);
                    }
                } else {
                    unwind_scope_without_cleanup(env);
                }

                if let Some(block) = codegen_context.builder.get_insert_block() {
                    if block.get_terminator().is_none() {
                        let _jump_merge = codegen_context
                            .builder
                            .build_unconditional_branch(merge_block)?;
                    }
                }

                codegen_context.builder.position_at_end(merge_block);
                if uses_multi_bindings {
                    for ((binding, success_slot), success_core_type) in success_bindings
                        .iter()
                        .zip(success_slots.iter())
                        .zip(success_slot_types.iter())
                    {
                        env.prepare_binding_shadow(&binding.name);
                        env.variables.insert(
                            binding.name.clone(),
                            VariableBinding {
                                alloca: *success_slot,
                                core_type: success_core_type.clone(),
                                length: None,
                                capacity: None,
                                is_mutable: binding.is_mutable,
                            },
                        );
                        env.register_scope_binding(binding.name.as_str());
                    }
                } else if success_binding.is_some() {
                    let Some((success_slot, _, success_core_type)) = success_alloca else {
                        return Err(CodegenError::new(String::from(
                            "guard success binding slot missing in bound guard path",
                        )));
                    };
                    env.prepare_binding_shadow(success_binding_name);
                    env.variables.insert(
                        success_binding_name.to_owned(),
                        VariableBinding {
                            alloca: success_slot,
                            core_type: success_core_type,
                            length: None,
                            capacity: None,
                            is_mutable: false,
                        },
                    );
                    env.register_scope_binding(success_binding_name);
                }

                return Ok(());
            }
        }
    }

    if let Some(success_name) = success_binding {
        let inferred_type = infer_core_type_from_expr(codegen_context, env, expression);
        let alloca = codegen_context
            .builder
            .build_alloca(value.get_type(), success_name)?;
        let store = codegen_context.builder.build_store(alloca, value)?;
        super::suspension::ownership::publish(codegen_context, &inferred_type, store)?;

        env.prepare_binding_shadow(success_name);
        env.variables.insert(
            success_name.to_owned(),
            VariableBinding {
                alloca,
                core_type: inferred_type,
                length: None,
                capacity: None,
                is_mutable: false,
            },
        );
        env.register_scope_binding(success_name);
    }

    Ok(())
}

/// Fetch current LLVM function from builder insertion block.
fn codegen_guard_error_propagation_statement<'context>(
    codegen_context: &CodegenContext<'context>,
    env: &mut CodegenEnv<'context>,
    error_binding: &str,
) -> Result<(), CodegenError> {
    let Some(error_slot) = env.current_guard_error_slot() else {
        return Err(CodegenError::new(format!(
            "guard error binding '{error_binding}' is not active during propagation"
        )));
    };
    let loaded_error = codegen_context
        .builder
        .build_load(error_slot, env.next_name("guard.err.propagate").as_str())?;
    if !loaded_error.is_pointer_value() {
        return Err(CodegenError::new(format!(
            "guard error binding '{error_binding}' does not lower to a pointer error payload"
        )));
    }

    let current_fn = current_function(codegen_context)?;
    let Some(return_type) = codegen_context.application_return_type(current_fn) else {
        return Err(CodegenError::new(String::from(
            "guard error propagation requires caller to return an error aggregate",
        )));
    };
    if !return_type.is_struct_type() {
        return Err(CodegenError::new(String::from(
            "guard error propagation requires caller error aggregate return type",
        )));
    }

    let return_struct_type = return_type.into_struct_type();
    if return_struct_type.count_fields() != 2 {
        return Err(CodegenError::new(String::from(
            "guard error propagation requires canonical two-field error aggregate",
        )));
    }

    let success_type = return_struct_type
        .get_field_type_at_index(0)
        .ok_or_else(|| CodegenError::new(String::from("error aggregate missing success field")))?;
    let aggregate = build_error_aggregate(
        codegen_context,
        success_type,
        loaded_error.into_pointer_value(),
    )?;
    // The caller takes this error owner, not a pointer into a retired scope.
    let _transfer = codegen_context.builder.build_store(
        error_slot,
        loaded_error.into_pointer_value().get_type().const_null(),
    )?;
    env.emit_error_return(
        codegen_context,
        loaded_error.into_pointer_value(),
        aggregate.into(),
    )
}

fn current_function<'context>(
    codegen_context: &CodegenContext<'context>,
) -> Result<FunctionValue<'context>, CodegenError> {
    let Some(block) = codegen_context.builder.get_insert_block() else {
        return Err(CodegenError::new(String::from(
            "builder is not positioned in a block",
        )));
    };
    block
        .get_parent()
        .ok_or_else(|| CodegenError::new(String::from("insert block does not have parent")))
}
