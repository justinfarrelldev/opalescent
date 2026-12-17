//! Checked errors cross the error ABI as identities, not tagged sum storage.
//! Keep lexical provenance separate from the nominal type used for matching.
use super::{TypeChecker, TypeError, async_effects};
use crate::ast::{AstNode, Expr, LetBinding};
use crate::token::Span;
use crate::type_system::types::CoreType;

impl TypeChecker {
    /// Only source sum types have a distinct tagged success representation.
    pub(super) fn register_error_identity(&mut self, name: &str, span: Span, ty: &CoreType) {
        if matches!(*ty, CoreType::Generic { name: ref family, .. } if self.adt_variants.contains_key(family))
        {
            self.context
                .error_identities
                .insert((span.start.offset, name.to_owned()));
        }
    }

    /// Use the reaching declaration rather than the spelling, so a later
    /// shadow can hold an ordinary value of the same nominal family.
    pub(super) fn identity_name(&self, name: &str) -> bool {
        !self.context.error_identities.is_empty()
            && self.symbol_table().lookup(name).is_some_and(|symbol| {
                self.context
                    .error_identities
                    .contains(&(symbol.source_location.start.offset, name.to_owned()))
            })
    }

    /// Grouping, constraints and explicit borrowing preserve the source slot.
    fn identity_operand(&self, expr: &Expr) -> bool {
        match *expr {
            Expr::Identifier { ref name, .. } => self.identity_name(name),
            Expr::Parenthesized { ref expr, .. }
            | Expr::Constrain {
                value: ref expr, ..
            }
            | Expr::BorrowArgument {
                target: ref expr, ..
            } => self.identity_operand(expr),
            _ => false,
        }
    }

    /// A local alias keeps the guard's string representation.
    pub(super) fn bind_error_identity(&mut self, binding: &LetBinding, expr: &Expr) {
        if self.identity_operand(expr) {
            self.context
                .error_identities
                .insert((binding.span.start.offset, binding.name.clone()));
        }
    }

    /// A source call or field projection requires storage the caller does not own.
    pub(super) fn require_tagged_value(
        &self,
        expr: &Expr,
        operation: &str,
    ) -> Result<(), TypeError> {
        if self.identity_operand(expr) {
            return Err(async_effects::invalid(
                expr.span(),
                &format!("cannot {operation} an error identity; compare its variant instead"),
            ));
        }
        Ok(())
    }
}
