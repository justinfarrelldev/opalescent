//! A mutable callback parameter is an implicit output. Snapshot it at each
//! exit and project it at the call site with the pre-call actual arguments.
use super::{Edge, Output, TypeChecker};
use crate::ast::{AstNode, BorrowKind, Expr};

impl TypeChecker {
    /// Cover explicit returns, propagation and fallthrough. The unchanged
    /// formal on a path without a write preserves the caller's original value.
    pub(in crate::type_system::checker) fn record_writebacks(&mut self) {
        let Some(owner) = self.symbol_table.current_function_span() else {
            return;
        };
        let body = owner.start.offset;
        let graph = &mut self.context.output;
        let Some(parameters) = graph.writable.get(&body) else {
            return;
        };
        for (&index, slot) in parameters {
            if let Some(value) = graph.aliases.get(slot) {
                graph
                    .returned
                    .entry((body, Output::Writeback(index)))
                    .or_default()
                    .insert(value.clone());
            }
        }
    }

    /// Resolve the callee before changing any caller bindings. Imported and
    /// forwarded helpers are linked later, like ordinary callable returns.
    pub(super) fn apply_writebacks(&mut self, callee: &Expr, args: &[Expr]) {
        for (index, argument) in args.iter().enumerate() {
            let Expr::BorrowArgument {
                target,
                borrow_kind: BorrowKind::MutableRef,
                ..
            } = argument
            else {
                continue;
            };
            let Expr::Identifier { name, .. } = target.as_ref() else {
                continue;
            };
            let Some(symbol) = self.symbol_table.lookup(name) else {
                continue;
            };
            if !Self::carries_callable(&symbol.core_type) {
                continue;
            }
            let Some(factory) = self.output_argument(callee) else {
                continue;
            };
            let projection = Edge::ResultOf(
                Box::new(factory),
                callee.node_id().0,
                Output::Writeback(index),
            );
            self.context
                .output
                .aliases
                .insert(symbol.source_location.start.offset, projection);
        }
    }
}
