//! Boolean control flow shared by ordinary and resumable functions.
use super::{
    CodegenContext, CodegenEnv, CodegenError, CoreType, Expr, current_function,
    normalize_boolean_operand,
};
use inkwell::values::{BasicValueEnum, IntValue};

/// Split before evaluating any RHS operand, including its cold constructor.
/// Use the actual block after RHS cleanup as the second phi predecessor:
/// the operand may itself suspend, branch, or propagate.
pub(super) fn short_circuit<'ctx>(
    cg: &CodegenContext<'ctx>,
    env: &mut CodegenEnv<'ctx>,
    left: IntValue<'ctx>,
    rhs: &Expr,
    and: bool,
) -> Result<BasicValueEnum<'ctx>, CodegenError> {
    let function = current_function(cg)?;
    let current = || {
        cg.builder
            .get_insert_block()
            .ok_or_else(|| CodegenError::new("missing logical operand block"))
    };
    let skip = current()?;
    let evaluate = cg.context.append_basic_block(function, "logical.rhs");
    let join = cg.context.append_basic_block(function, "logical.merge");
    let (yes, no) = if and {
        (evaluate, join)
    } else {
        (join, evaluate)
    };
    cg.builder.build_conditional_branch(left, yes, no)?;
    cg.builder.position_at_end(evaluate);
    // A named guard on this side exists only on the taken edge. Keep its
    // registration in a real lexical frame, not the enclosing operand scope.
    let _depth = env.enter_scope();
    let right =
        crate::codegen::binding_store::lower_held_operand(cg, env, rhs, Some(&CoreType::Boolean))?;
    let right = normalize_boolean_operand(cg, right.into_int_value())?;
    env.exit_scope_cleanup(cg, &[])?;
    let completed = current()?;
    cg.builder.build_unconditional_branch(join)?;
    cg.builder.position_at_end(join);
    let result = cg.builder.build_phi(left.get_type(), "logical.result")?;
    result.add_incoming(&[(&left, skip), (&right, completed)]);
    Ok(result.as_basic_value())
}
