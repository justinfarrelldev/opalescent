//! Shift counts have an independent integer type. Check the original count
//! before converting it to the left operand's LLVM type; negative counts are
//! out of bounds under the same unsigned comparison.
use super::{
    BinaryOp, CodegenContext, CodegenEnv, CodegenError, Expr, current_function, emit_trap_call,
};
use crate::codegen::{
    binding_store::lower_held_operand, statements::inference::infer_core_type_from_expr,
};
use inkwell::{IntPredicate, values::BasicValueEnum};

/// Evaluate the count exactly once inside the caller's operand scope.
pub(super) fn emit<'ctx>(
    cg: &CodegenContext<'ctx>,
    env: &mut CodegenEnv<'ctx>,
    lhs: BasicValueEnum<'ctx>,
    right: &Expr,
    operator: &BinaryOp,
) -> Result<BasicValueEnum<'ctx>, CodegenError> {
    let value = lhs.into_int_value();
    let count_type = infer_core_type_from_expr(cg, env, right);
    let count = lower_held_operand(cg, env, right, Some(&count_type))?.into_int_value();
    let bound = count
        .get_type()
        .const_int(u64::from(value.get_type().get_bit_width()), false);
    let builder = &cg.builder;
    let valid = builder.build_int_compare(IntPredicate::ULT, count, bound, "shift.valid")?;
    let function = current_function(cg)?;
    let fail = cg.context.append_basic_block(function, "shift.trap");
    let resume = cg.context.append_basic_block(function, "shift.checked");
    builder.build_conditional_branch(valid, resume, fail)?;
    builder.position_at_end(fail);
    emit_trap_call(cg)?;
    builder.build_unreachable()?;
    builder.position_at_end(resume);
    let amount = builder.build_int_cast(count, value.get_type(), "shift.count")?;
    let result = match *operator {
        BinaryOp::BitShiftLeft => builder.build_left_shift(value, amount, "bshl")?,
        BinaryOp::BitShiftRight => builder.build_right_shift(value, amount, true, "bshr")?,
        BinaryOp::BitUnsignedShiftRight => {
            builder.build_right_shift(value, amount, false, "bushr")?
        }
        _ => return Err(CodegenError::new("unsupported shift op")),
    };
    Ok(result.into())
}
