//! Assignment transfers an existing owner, acquiring one only for reads.
use crate::ast::Expr;
use crate::codegen::binding_store::{Ownership, StoreMode, result_ownership};
use crate::codegen::context::CodegenContext;
use crate::codegen::expressions::CodegenEnv;
use crate::type_system::types::CoreType;

/// An owned alias and a freshly allocated result have the same store contract.
pub fn assignment_store_mode(
    codegen: &CodegenContext<'_>,
    env: &CodegenEnv<'_>,
    value: &Expr,
    binding_type: &CoreType,
) -> StoreMode {
    match result_ownership(codegen, env, value, binding_type) {
        Ownership::Borrowed => StoreMode::Retain,
        Ownership::Trivial | Ownership::Static | Ownership::Owned => StoreMode::TakeOwned,
    }
}
