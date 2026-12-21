//! Lazy reads execute a parameterless initializer, independently of any
//! invocation of its result. Keep the two sites distinct even for `value()`.
use super::{BTreeSet, Graph, ImportedEffect, Span, TypeChecker};

/// Per-module initializer declarations and lexical uses.
#[derive(Clone, Debug, Default)]
pub(super) struct Accessors {
    /// Local bindings implemented by lazy accessor functions.
    pub(super) slots: BTreeSet<usize>,
    /// The enclosing initializer, not a lexical function or a capture scope.
    active: Option<Span>,
    /// Read sites receive distinct invocation IDs at link time.
    pub(super) reads: Vec<(usize, Read, Span)>,
}

#[derive(Clone, Debug)]
pub(super) enum Read {
    /// Binding offset in the reader's module.
    Local(usize),
    /// Canonical provider reference, or an unavailable proof.
    Imported(Result<ImportedEffect, String>),
}

impl Graph {
    /// Register even inferred declarations; forward callable equations still
    /// require an annotated binding and are tracked separately.
    pub(super) fn declare_accessor(&mut self, binding: &crate::ast::LetBinding) {
        let slot = binding.span.start.offset;
        self.lazy.slots.insert(slot);
        self.captures.module_bodies.insert(slot);
        self.names.insert(slot, binding.name.clone());
    }

    /// Set only while visiting the declaration's initializer expression.
    pub(in crate::type_system::checker) const fn initializer(&mut self, span: Option<Span>) {
        self.lazy.active = span;
    }
}

impl TypeChecker {
    /// Nested lambdas take precedence even while typing an initializer.
    pub(super) fn effect_owner(&self) -> Option<Span> {
        self.symbol_table
            .current_function_span()
            .or(self.context.output.lazy.active)
    }

    /// Reading a cache is a potential first invocation of its initializer.
    pub(in crate::type_system::checker) fn record_accessor_read(
        &mut self,
        name: &str,
        binding: Span,
        span: Span,
    ) {
        let Some(owner) = self.effect_owner() else {
            return;
        };
        let slot = binding.start.offset;
        let read = if self.context.output.lazy.slots.contains(&slot) {
            Read::Local(slot)
        } else {
            let Some(effect) =
                self.module_resolver
                    .imported_initializer(&self.current_module_path, name, binding)
            else {
                return;
            };
            Read::Imported(effect)
        };
        let id = owner.start.offset;
        if self.context.is_async {
            self.context.output.roots.insert(id);
        }
        self.context.output.lazy.reads.push((id, read, span));
    }
}
