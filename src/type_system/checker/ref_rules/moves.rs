//! Ownership transfers cannot invalidate the storage held by a lexical close.
use super::{AstNode, CoreType, Expr, TypeChecker, TypeError};

impl TypeChecker {
    /// Protect the current declaration, not subsequent shadows of the same name.
    pub(in crate::type_system::checker) fn protect_close_owner(&mut self, name: &str) {
        if let Some(owner) = self.ownership.owners.get_mut(name) {
            owner.scoped_close = true;
        }
    }

    /// Consume an affine owner when it is passed to an owned parameter.
    pub(super) fn move_affine_argument(
        &mut self,
        argument: &Expr,
        parameter_type: &CoreType,
    ) -> Result<(), TypeError> {
        let Expr::Identifier { ref name, span, .. } = *argument else {
            return Err(Self::affine_escape_error(
                "<expression>",
                &parameter_type.to_string(),
                "move through a non-binding expression",
                argument.span(),
            ));
        };
        if self.is_ref_param(name) {
            return Err(Self::borrow_escape_error(
                name,
                "be moved into an owned parameter",
                span,
            ));
        }
        self.ensure_owner_not_moved(name, span)?;
        let Some(owner) = self.ownership.owners.get_mut(name) else {
            return Ok(());
        };
        if owner.scoped_close {
            return Err(Self::affine_escape_error(
                name,
                &owner.type_name,
                "move while a scoped close is registered; borrow it instead",
                span,
            ));
        }
        owner.moved_at = Some(span);
        Ok(())
    }
}
