//! Move an affine expression result across branch-local cleanup. No handle
//! from the unselected branch exists, even while the selected arm suspends.
use super::{CodegenContext, CodegenEnv, CodegenError};
use crate::ast::{Expr, Stmt};
use crate::codegen::{binding_store, control_flow, expressions, scope_tracker, statements};
use crate::type_system::types::CoreType;
use inkwell::values::BasicValueEnum;

/// Merge only after both source owners have been retired on their own edge.
pub(in crate::codegen) fn emit<'ctx>(
    cg: &CodegenContext<'ctx>,
    env: &mut CodegenEnv<'ctx>,
    condition: &Expr,
    yes: &Stmt,
    no: &Stmt,
    ty: &CoreType,
) -> Result<BasicValueEnum<'ctx>, CodegenError> {
    let test = expressions::codegen_expression(cg, env, condition, Some(&CoreType::Boolean))?;
    let bit = control_flow::coerce_condition_to_i1(cg, env, test)?;
    let function = expressions::current_function(cg)?;
    let left = cg.context.append_basic_block(function, "owner.then");
    let right = cg.context.append_basic_block(function, "owner.else");
    let ready = cg.context.append_basic_block(function, "owner.ready");
    cg.builder.build_conditional_branch(bit, left, right)?;
    let mut lower = |block, stmt| {
        cg.builder.position_at_end(block);
        let _scope = env.enter_scope();
        let value = arm(cg, env, stmt, ty)?;
        // Shield the result with an outer temporary while inner cleanup
        // may suspend, stop, or fail. Never publish it on those exits.
        let lexical = env
            .scope_stack
            .pop()
            .ok_or_else(|| CodegenError::new("missing conditional arm"))?;
        env.enter_operand_scope();
        binding_store::hold_managed_initializer(cg, env, ty, value, false)?;
        env.scope_stack.push(lexical);
        scope_tracker::cleanup_scopes_to_depth_with_malloc_string_release(
            cg,
            env,
            env.current_scope_depth().saturating_sub(1),
            &[],
        )?;
        env.finish_construction(cg)?;
        let exit = cg
            .builder
            .get_insert_block()
            .ok_or_else(|| CodegenError::new("missing conditional exit"))?;
        cg.builder.build_unconditional_branch(ready)?;
        Ok::<_, CodegenError>((value, exit))
    };
    let (first, a) = lower(left, yes)?;
    let (second, b) = lower(right, no)?;
    cg.builder.position_at_end(ready);
    let phi = cg.builder.build_phi(first.get_type(), "owner.selected")?;
    phi.add_incoming(&[(&first, a), (&second, b)]);
    Ok(phi.as_basic_value())
}

/// Prefix statements run in source order. Only the final expression moves.
fn arm<'ctx>(
    cg: &CodegenContext<'ctx>,
    env: &mut CodegenEnv<'ctx>,
    stmt: &Stmt,
    ty: &CoreType,
) -> Result<BasicValueEnum<'ctx>, CodegenError> {
    match *stmt {
        Stmt::Expression { ref expr, .. } => {
            expressions::codegen_expression(cg, env, expr, Some(ty))
        }
        Stmt::Block { ref statements, .. } => {
            let mut items = statements
                .iter()
                .filter(|item| !matches!(**item, Stmt::Comment { .. }));
            let last = items
                .next_back()
                .ok_or_else(|| CodegenError::new("missing conditional result"))?;
            for item in items {
                statements::codegen_statement(cg, env, item)?;
            }
            arm(cg, env, last, ty)
        }
        Stmt::If {
            ref condition,
            ref then_branch,
            else_branch: Some(ref other),
            ..
        } => emit(cg, env, condition, then_branch, other, ty),
        _ => Err(CodegenError::new("expected affine conditional result")),
    }
}
