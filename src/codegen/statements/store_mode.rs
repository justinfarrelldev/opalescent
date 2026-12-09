//! Ownership mode for assignment stores, preserving existing RC behavior.
use crate::ast::Expr;
use crate::codegen::binding_store::{StoreMode, binding_requires_rc_cleanup};
use crate::codegen::context::CodegenContext;
use crate::type_system::types::CoreType;

/// Fresh array values and owned call results transfer ownership to bindings.
pub fn assignment_store_mode(
    codegen: &CodegenContext<'_>,
    value: &Expr,
    binding_type: &CoreType,
) -> StoreMode {
    match *crate::codegen::reuse::allocation_root(value) {
        Expr::Array { .. } | Expr::StringInterpolation { .. } => StoreMode::TakeOwned,
        Expr::Call { ref callee, .. } if reserve_call_returns_owned_alias(callee.as_ref()) => {
            StoreMode::TakeOwned
        }
        Expr::Call { .. } | Expr::Constructor { .. } | Expr::RecordUpdate { .. }
            if binding_requires_rc_cleanup(codegen, binding_type) =>
        {
            StoreMode::TakeOwned
        }
        _ => StoreMode::Retain,
    }
}

/// `reserve` noop paths return an owned alias, not a borrowed pointer.
fn reserve_call_returns_owned_alias(callee: &Expr) -> bool {
    matches!(*callee, Expr::Identifier { ref name, .. } if name == "reserve")
}
