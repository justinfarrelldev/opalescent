//! Checked errors cross the error ABI as identities, not tagged sum storage.
//! Keep lexical provenance separate from the nominal type used for matching.
use super::{TypeChecker, TypeError, async_effects};
use crate::ast::{AstNode, Expr, LetBinding};
use crate::token::Span;
use crate::type_system::types::CoreType;

impl TypeChecker {
    /// A provisional comparison and propagation in its true branch must
    /// agree. Only the exact pass may reject a not-yet-submitted family.
    pub(super) fn guard_covers_family(&self, errors: &[CoreType], family: &CoreType) -> bool {
        self.context.groups.pending_request_errors(errors)
            || errors
                .iter()
                .any(|ty| Self::declared_error_type_covers(family, ty))
    }

    /// A union guard stores an identity, not a tagged value of any member.
    /// Only `is Family.Variant` on a direct binding can use this representation.
    pub(super) fn guard_variant_test(
        &self,
        left: &Expr,
        ty: &CoreType,
        right: &Expr,
        family: &CoreType,
    ) -> bool {
        let CoreType::Generic {
            ref name,
            ref type_args,
        } = *ty
        else {
            return false;
        };
        if name != "GuardErrorContext" || !matches!(*left.direct_callee(), Expr::Identifier { .. })
        {
            return false;
        }
        let Expr::Member {
            ref object,
            ref member,
            ..
        } = *right
        else {
            return false;
        };
        let Expr::Identifier {
            name: ref owner, ..
        } = **object
        else {
            return false;
        };
        let canonical = self.native_constructor_owner(owner);
        self.adt_variants
            .get(&canonical)
            .is_some_and(|variants| variants.contains(&format!("{canonical}.{member}")))
            && *family == Self::nominal_type(&canonical)
            && self.guard_covers_family(type_args, family)
    }

    /// A source sum retains its identity-only representation in a union.
    /// Built-in error sets and terminal payload adapters retain their own ABI.
    pub(super) fn register_error_identity(
        &mut self,
        name: &str,
        span: Span,
        ty: &CoreType,
        observed: bool,
    ) {
        let source_sum = |member: &CoreType| matches!(*member, CoreType::Generic { name: ref family, .. } if self.adt_variants.contains_key(family));
        let contains_sum = matches!(*ty, CoreType::Generic { name: ref family, ref type_args }
            if family == "GuardErrorContext" && type_args.iter().any(source_sum));
        if source_sum(ty) || (observed && contains_sum) {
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
