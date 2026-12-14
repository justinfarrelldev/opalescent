//! Conservative allocation provenance for simultaneous second-class borrows.

extern crate alloc;

use crate::ast::{Expr, LetBinding, StringPart};
use crate::type_system::checker::TypeChecker;
use crate::type_system::heap_class::{HeapClass, classify_core_type};
use crate::type_system::types::CoreType;
use alloc::{collections::BTreeMap, string::String, vec::Vec};

/// A binding is identified by its lexical declaration, not its display name.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct BindingIdentity {
    /// Declaration name, kept to disambiguate synthesized spans.
    name: String,
    /// Byte offset of the declaration in this checked module.
    offset: usize,
}

/// Only proven fresh allocations and transparent aliases have a known origin.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct RcProvenance {
    /// Known allocations for initialized bindings; absent means unknown.
    origins: BTreeMap<BindingIdentity, usize>,
    /// Next distinct allocation site identity ordered by checker visitation.
    next_origin: usize,
    /// Per-scope declarations to forget at lexical exit.
    scopes: Vec<Vec<BindingIdentity>>,
}

impl RcProvenance {
    /// Track the lexical lifetime of allocations and alias bindings.
    pub(super) fn enter_scope(&mut self) {
        self.scopes.push(Vec::new());
    }

    /// Remove local identities without undoing effects on outer bindings.
    pub(super) fn exit_scope(&mut self) {
        if let Some(bindings) = self.scopes.pop() {
            for binding in bindings {
                self.origins.remove(&binding);
            }
        }
    }
}

impl TypeChecker {
    /// Record a fresh allocation or copy an existing allocation identity.
    pub(in crate::type_system::checker) fn record_rc_origin(
        &mut self,
        binding: &LetBinding,
        core_type: &CoreType,
        initializer: Option<&Expr>,
    ) {
        if !self.borrows_heap_payload(core_type) {
            return;
        }
        let Some(mut expr) = initializer else { return };
        while let Expr::Parenthesized {
            expr: ref inner, ..
        }
        | Expr::Constrain {
            value: ref inner, ..
        } = *expr
        {
            expr = inner;
        }
        let origin = if let Expr::Identifier { ref name, .. } = *expr {
            self.rc_origin(name)
        } else if allocates_fresh_payload(expr) {
            let identity = self.ownership.rc_provenance.next_origin;
            self.ownership.rc_provenance.next_origin = identity.saturating_add(1);
            Some(identity)
        } else {
            None
        };
        if let Some(origin) = origin {
            let key = BindingIdentity {
                name: binding.name.clone(),
                offset: binding.span.start.offset,
            };
            let flow = &mut self.ownership.rc_provenance;
            if let Some(scope) = flow.scopes.last_mut() {
                scope.push(key.clone());
            }
            flow.origins.insert(key, origin);
        }
    }

    /// An overwrite or a mutable call can replace the value a binding denotes.
    /// Forget rather than restoring an outer origin at a control-flow merge.
    pub(in crate::type_system::checker) fn forget_rc_origin(&mut self, target: &Expr) {
        if let Expr::Identifier { ref name, .. } = *target {
            if let Some(key) = self.rc_binding_identity(name) {
                self.ownership.rc_provenance.origins.remove(&key);
            }
        }
    }

    /// Each loop iteration can see the result of assignments later in the body.
    /// Origins allocated inside the loop are recovered as its body is checked.
    pub(in crate::type_system::checker) fn forget_rc_origins_at_backedge(&mut self) {
        self.ownership.rc_provenance.origins.clear();
    }

    /// Allow different nominal/scalar storage and distinct proven allocations;
    /// an unknown origin may overlap any compatible managed payload.
    pub(super) fn rc_borrows_may_overlap(&self, first: &str, second: &str) -> bool {
        let (Some(left), Some(right)) = (
            self.symbol_table.lookup(first),
            self.symbol_table.lookup(second),
        ) else {
            return false;
        };
        if !self.borrows_heap_payload(&left.core_type)
            || !self.borrows_heap_payload(&right.core_type)
        {
            return false;
        }
        let generic = matches!(left.core_type, CoreType::Variable(_))
            || matches!(right.core_type, CoreType::Variable(_));
        if !generic
            && !self.types_compatible(&left.core_type, &right.core_type)
            && !self.types_compatible(&right.core_type, &left.core_type)
        {
            return false;
        }
        !matches!((self.rc_origin(first), self.rc_origin(second)), (Some(a), Some(b)) if a != b)
    }

    /// Recognize compiler-owned managed nominal data, not native World/affine handles.
    fn borrows_heap_payload(&self, core_type: &CoreType) -> bool {
        if classify_core_type(core_type) == HeapClass::ReferenceCounted
            || matches!(*core_type, CoreType::Variable(_))
        {
            return true;
        }
        matches!(*core_type, CoreType::Generic { ref name, .. }
            if !self.is_native_world_nominal(name)
                && classify_core_type(core_type) == HeapClass::InlineValue
                && (self.adt_fields.contains_key(name) || self.adt_variants.contains_key(name)))
    }

    /// Read a proven allocation identity using the currently visible declaration.
    fn rc_origin(&self, name: &str) -> Option<usize> {
        self.ownership
            .rc_provenance
            .origins
            .get(&self.rc_binding_identity(name)?)
            .copied()
    }

    /// Resolve a name to the actual visible declaration, including shadowing.
    fn rc_binding_identity(&self, name: &str) -> Option<BindingIdentity> {
        let symbol = self.symbol_table.lookup(name)?;
        Some(BindingIdentity {
            name: symbol.name.clone(),
            offset: symbol.source_location.start.offset,
        })
    }
}

/// Constructors produce a new owner even when a dead, unaliased allocation is recycled.
fn allocates_fresh_payload(expr: &Expr) -> bool {
    match *expr {
        Expr::Array { .. } | Expr::Constructor { .. } | Expr::RecordUpdate { .. } => true,
        Expr::StringInterpolation { ref parts, .. } => parts
            .iter()
            .any(|part| matches!(part, &StringPart::Expression(_))),
        _ => false,
    }
}
