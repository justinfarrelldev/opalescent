//! A proven concurrency limit is part of the return ABI. Evaluate only
//! side-effect-free integer trees, preserving the checker's operand widths.
use crate::ast::{BinaryOp, Expr, LiteralValue, Type, UnaryOp};
use crate::type_system::arithmetic::fold_integer_binary_values;

/// Never narrow operands to the destination width before folding division.
pub fn constant_limit(expr: &Expr) -> Option<i128> {
    evaluate(expr).map(|(value, _)| value)
}

/// Width and signedness after contextual literal conversion.
#[derive(Clone, Copy)]
struct Word {
    /// Number of value and sign bits combined.
    bits: u32,
    /// Whether to sign extend a bit pattern after a shift.
    signed: bool,
}

impl Word {
    /// Casts are proofs only when the value is exactly representable.
    fn checked(self, value: i128) -> Option<(i128, Self)> {
        let magnitude = self.bits.checked_sub(u32::from(self.signed))?;
        let end = 1_i128.checked_shl(magnitude)?;
        let start = if self.signed { end.checked_neg()? } else { 0 };
        (start..end).contains(&value).then_some((value, self))
    }

    /// Retain low bits and extend according to the operand's signedness.
    fn extend(self, value: i128) -> Option<i128> {
        let shift = 128_u32.checked_sub(self.bits)?;
        if self.signed {
            value.checked_shl(shift)?.checked_shr(shift)
        } else {
            Some(value & self.mask()?)
        }
    }

    /// A bit mask with exactly the declared number of low bits set.
    fn mask(self) -> Option<i128> {
        1_i128.checked_shl(self.bits)?.checked_sub(1)
    }

    /// A shift count never widens its left operand.
    fn binary(self, operator: &BinaryOp, a: i128, b: i128) -> Option<i128> {
        let count = || u32::try_from(b).ok().filter(|n| *n < self.bits);
        match *operator {
            BinaryOp::BitAnd => Some(a & b),
            BinaryOp::BitOr => Some(a | b),
            BinaryOp::BitXor => Some(a ^ b),
            BinaryOp::BitShiftLeft => self.extend(a.checked_shl(count()?)?),
            BinaryOp::BitShiftRight => {
                let signed = Self {
                    signed: true,
                    ..self
                }
                .extend(a)?;
                self.extend(signed.checked_shr(count()?)?)
            }
            BinaryOp::BitUnsignedShiftRight => {
                self.extend((a & self.mask()?).checked_shr(count()?)?)
            }
            _ => fold_integer_binary_values(operator, a, b),
        }
    }
}

/// Only a direct literal takes its peer's type, matching `coerce_literal_to_expected`.
fn evaluate(expr: &Expr) -> Option<(i128, Word)> {
    match *expr {
        Expr::Literal {
            value: LiteralValue::Integer(n),
            ..
        } => Some((
            i128::from(n),
            Word {
                bits: 64,
                signed: true,
            },
        )),
        Expr::Parenthesized { ref expr, .. } => evaluate(expr),
        Expr::Cast {
            ref expr,
            target_type: Type::Basic { ref name, .. },
            ..
        } => {
            let (value, _) = evaluate(expr)?;
            let signed = !name.starts_with('u');
            let bits = name
                .strip_prefix('u')
                .unwrap_or(name)
                .strip_prefix("int")?
                .parse()
                .ok()?;
            Word { bits, signed }.checked(value)
        }
        Expr::Unary {
            ref operand,
            ref operator,
            ..
        } => {
            let (value, word) = evaluate(operand)?;
            let result = match *operator {
                UnaryOp::Plus => value,
                UnaryOp::Negate => value.checked_neg()?,
                UnaryOp::BitNot => word.extend(!value)?,
                _ => return None,
            };
            word.checked(result)
        }
        Expr::Binary {
            ref left,
            ref right,
            ref operator,
            ..
        } => {
            let (a, lhs) = evaluate(left)?;
            let (b, rhs) = evaluate(right)?;
            let word = if !operator.is_shift() && matches!(**left, Expr::Literal { .. }) {
                rhs
            } else {
                lhs
            };
            word.checked(a)?;
            if !operator.is_shift() {
                word.checked(b)?;
            }
            word.checked(word.binary(operator, a, b)?)
        }
        _ => None,
    }
}
