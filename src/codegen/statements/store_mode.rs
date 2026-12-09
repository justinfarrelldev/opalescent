//! Ownership mode for assignment stores, preserving existing RC behavior.
use crate::ast::Expr;
use crate::codegen::binding_store::{
    StoreMode, binding_requires_rc_cleanup, value_expr_is_borrowed,
};
use crate::codegen::context::CodegenContext;
use crate::codegen::expressions::CodegenEnv;
use crate::type_system::types::CoreType;

/// Fresh array values and owned call results transfer ownership to bindings.
pub fn assignment_store_mode(
    codegen: &CodegenContext<'_>,
    env: &CodegenEnv<'_>,
    value: &Expr,
    binding_type: &CoreType,
) -> StoreMode {
    match *crate::codegen::reuse::allocation_root(value) {
        Expr::Array { .. } | Expr::StringInterpolation { .. } => StoreMode::TakeOwned,
        Expr::Call { ref callee, .. } if reserve_call_returns_owned_alias(callee.as_ref()) => {
            StoreMode::TakeOwned
        }
        Expr::Call { .. }
        | Expr::Constructor { .. }
        | Expr::RecordUpdate { .. }
        | Expr::Index { .. }
        | Expr::Propagate { .. }
        | Expr::Identifier { .. }
            if binding_requires_rc_cleanup(codegen, binding_type)
                && !value_expr_is_borrowed(env, value) =>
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
