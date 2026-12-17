//! A proven concurrency limit is part of the return ABI. Evaluate only
//! side-effect-free integer trees and preserve the width of bit operations.
use crate::ast::{BinaryOp, Expr, LiteralValue, Type, UnaryOp};
use crate::type_system::arithmetic::fold_integer_binary_values;

/// Return the exact value the compiler will emit, or require validation at
/// admission. Wider operands must not be narrowed before folding division.
pub fn constant_limit(expr: &Expr) -> Option<i128> {
    evaluate(expr).map(|(value, _)| value)
}

/// Integer literals default to int64. An explicit cast fixes the word size
/// for subsequent shifts, including arithmetic versus logical right shift.
fn evaluate(expr: &Expr) -> Option<(i128, u32)> {
    match *expr {
        Expr::Literal {
            value: LiteralValue::Integer(n),
            ..
        } => Some((i128::from(n), 64)),
        Expr::Parenthesized { ref expr, .. } => evaluate(expr),
        Expr::Cast {
            ref expr,
            target_type: Type::Basic { ref name, .. },
            ..
        } => {
            let (value, _) = evaluate(expr)?;
            let bits = match name.as_str() {
                "int32" => 32,
                "int64" => 64,
                _ => return None,
            };
            checked(value, bits)
        }
        Expr::Unary {
            ref operand,
            ref operator,
            ..
        } => {
            let (value, bits) = evaluate(operand)?;
            let result = match operator {
                UnaryOp::Plus => value,
                UnaryOp::Negate => value.checked_neg()?,
                UnaryOp::BitNot => !value,
                _ => return None,
            };
            checked(result, bits)
        }
        Expr::Binary {
            ref left,
            ref right,
            ref operator,
            ..
        } => {
            let (a, bits) = evaluate(left)?;
            let (b, width) = evaluate(right)?;
            let value = match operator {
                BinaryOp::BitAnd => a & b,
                BinaryOp::BitOr => a | b,
                BinaryOp::BitXor => a ^ b,
                BinaryOp::BitShiftLeft
                | BinaryOp::BitShiftRight
                | BinaryOp::BitUnsignedShiftRight => {
                    let n = u32::try_from(b).ok().filter(|n| *n < bits)?;
                    let shift = 128_u32.checked_sub(bits)?;
                    let result = match operator {
                        BinaryOp::BitShiftLeft => {
                            a.checked_shl(n)?.checked_shl(shift)?.checked_shr(shift)?
                        }
                        BinaryOp::BitShiftRight => a.checked_shr(n)?,
                        _ if n == 0 => a,
                        _ => (a & i128::MAX.checked_shr(127_u32.checked_sub(bits)?)?)
                            .checked_shr(n)?,
                    };
                    return Some((result, bits));
                }
                _ => fold_integer_binary_values(operator, a, b)?,
            };
            checked(value, bits.max(width))
        }
        _ => None,
    }
}

/// Do not suppress a runtime arithmetic error for an overflowing expression.
fn checked(value: i128, bits: u32) -> Option<(i128, u32)> {
    if bits == 32 {
        i32::try_from(value).ok()?;
    } else {
        i64::try_from(value).ok()?;
    }
    Some((value, bits))
}
