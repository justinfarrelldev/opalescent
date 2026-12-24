//! Transient type-checking context stacks.

extern crate alloc;

use super::{ActiveGuardErrorBinding, ReturnLabelMode, affine_aggregates, using_cleanup};
use crate::type_system::types::CoreType;
use alloc::vec::Vec;

/// Ad-hoc context stacks pushed and popped while descending nested constructs.
#[derive(Default, Clone)]
pub(super) struct TypeCheckContext {
    /// Lexical task-group admission and observation signatures.
    pub(super) groups: super::groups::Groups,
    /// Lexical state before the first source revision shadowed any builtins.
    pub(super) baseline: Option<Box<super::module_checking::LexicalBaseline>>,
    /// Resolved synchronous effects reachable from async execution.
    pub(super) output: super::output_effects::Graph,
    /// Whether the innermost callable may suspend.
    pub(super) is_async: bool,
    /// Checked member packets for this module revision, including nested bodies.
    pub(super) batch_layouts: crate::type_system::async_types::batches::Layouts,
    /// Symbol-resolved promise ownership facts for this activation.
    pub(super) operations: super::operation_flow::Facts,
    /// Nesting depth of guard `else` handlers currently being type checked.
    pub(super) guard_else_depth: usize,
    /// Stack tracking the error types handled by active guard else branches.
    pub(super) guard_error_stack: Vec<Vec<CoreType>>,
    /// Stack of guard success bindings intentionally hidden while typing the active error clause.
    pub(super) pending_guard_success_bindings: Vec<String>,
    /// Guard identities and their lexical aliases, keyed by binding origin.
    pub(super) error_identities: alloc::collections::BTreeSet<(usize, String)>,
    /// Stack of active guard error binding metadata currently in scope.
    pub(super) active_guard_error_bindings: Vec<ActiveGuardErrorBinding>,
    /// Enclosing callable result shape, including returns inside expression arms.
    pub(super) return_contexts: Vec<(ReturnLabelMode, Vec<CoreType>)>,
    /// Stack of inferred break payload types for nested loop analysis.
    pub(super) loop_break_type_stack: Vec<Option<Vec<CoreType>>>,
    /// Pending cleanup obligations introduced by active `using` bindings.
    pub(super) using_cleanup_obligations: Vec<using_cleanup::UsingCleanupObligation>,
    /// Pending aggregate retarget commit that must be observed immediately.
    pub(super) pending_affine_aggregate_commit: Option<affine_aggregates::PendingAggregateCommit>,
}
