//! A cold request carries a borrow, not the manager's close authority.
//! All visible managers are lexically nested, so the latest declaration
//! is the shortest lifetime. No additional runtime owner is introduced.
use super::{AstNode, BTreeMap, Expr, Flow, TypeError, invalid};

/// Sources are checked once per executable path, alongside affine moves.
#[derive(Clone, Default)]
pub(super) struct Loans {
    /// Request or forwarding expression node to innermost manager offset.
    values: BTreeMap<usize, usize>,
    /// Declaration offsets survive lexical shadowing and conditional moves.
    bindings: BTreeMap<usize, usize>,
    /// Only a continuing expression arm may hand a borrow to its join.
    pub(super) arm: Option<usize>,
}

impl Loans {
    /// Follow grouping without conflating a call with its callee.
    pub(super) fn of(&self, expr: &Expr) -> Option<usize> {
        self.values.get(&expr.node_id().0).copied()
    }

    /// Retain provenance even when a forwarding call changes the result type.
    pub(super) fn bind(&mut self, offset: usize, source: &Expr) {
        if let Some(owner) = self.of(source) {
            self.bindings.insert(offset, owner);
        }
    }
}

impl Flow<'_> {
    /// Plain values returned after observation do not borrow the manager.
    pub(super) fn check_loan_return(&self, value: &Expr) -> Result<(), TypeError> {
        if self.facts.producers.contains_key(&value.node_id().0) && self.loans.of(value).is_some() {
            return Err(invalid(
                value.span(),
                "a group request cannot escape its lexical owner",
            ));
        }
        Ok(())
    }

    /// Compute the lifetime after visiting operands, but before the caller
    /// binds the result. An await yielding plain data ends the borrow; a
    /// nested operation result can still forward the original request.
    pub(super) fn record_loan(&mut self, expr: &Expr) -> Result<(), TypeError> {
        if self.facts.requests.is_empty() {
            return Ok(());
        }
        let owner = match *expr {
            Expr::Identifier { span, .. } => self
                .facts
                .uses
                .get(&span.start.offset)
                .and_then(|key| self.loans.bindings.get(key))
                .copied(),
            Expr::Call {
                ref callee,
                ref args,
                ..
            } => {
                let input = args.iter().filter_map(|arg| self.loans.of(arg)).max();
                let group = self.facts.requests.get(&callee.node_id().0).copied();
                if group.is_some() && input > group {
                    return Err(invalid(
                        expr.span(),
                        "a group request cannot escape into a longer-lived task group",
                    ));
                }
                group.or(input)
            }
            Expr::Array { ref elements, .. } => {
                elements.iter().filter_map(|item| self.loans.of(item)).max()
            }
            Expr::Parenthesized {
                expr: ref inner, ..
            }
            | Expr::Propagate {
                call: ref inner, ..
            }
            | Expr::Unary {
                operand: ref inner, ..
            } => self.loans.of(inner),
            Expr::If { .. } => self.loans.arm,
            _ => None,
        };
        if let Some(key) = owner {
            self.loans.values.insert(expr.node_id().0, key);
        }
        Ok(())
    }
}
