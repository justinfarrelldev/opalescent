//! A mutable callback parameter is an implicit output. Snapshot it at each
//! exit and project it at the call site with the pre-call actual arguments.
use super::super::operation_flow::AMBIGUOUS;
use super::{BTreeMap, BTreeSet, Edge, Graph, Output, TypeChecker};
use crate::ast::{AstNode, BorrowKind, Expr};

/// A missing key is unvisited. None marks a query in progress or one
/// without a provable source. Restrict the cache to one graph snapshot.
type Projections = BTreeMap<(usize, usize), Option<BTreeSet<usize>>>;

impl Graph {
    /// Preserve the actual positions of every formal reaching a mutable
    /// exit. Resolve the callee, but never expand the caller's loop headers
    /// while mapping its arguments: the loop may not yet be closed.
    pub(super) fn writeback_sources(
        &self,
        factory: &Edge,
        index: usize,
    ) -> Option<BTreeSet<usize>> {
        self.project_writeback(factory, index, &mut Projections::new())
    }

    /// Compose nested helper outputs with their actual arguments, stopping
    /// at each function boundary. Recursive summaries without a resolved
    /// source cannot prove an exact field order.
    fn project_writeback(
        &self,
        factory: &Edge,
        index: usize,
        cache: &mut Projections,
    ) -> Option<BTreeSet<usize>> {
        let Edge::Local(body) = factory.resolve(self, &BTreeMap::new())? else {
            return None;
        };
        if let Some(result) = cache.get(&(body, index)) {
            return result.clone();
        }
        cache.insert((body, index), None);
        let result = self.reaching_formals(body, index, cache);
        cache.insert((body, index), result.clone());
        result
    }

    /// Within a single helper, both parameters can refer to the same earlier
    /// writeback. Traverse that shared predecessor only once, not once per path.
    fn reaching_formals(
        &self,
        body: usize,
        index: usize,
        cache: &mut Projections,
    ) -> Option<BTreeSet<usize>> {
        let formals = self.formals.get(&body)?;
        let mut pending: Vec<_> = self
            .returned
            .get(&(body, Output::Writeback(index)))?
            .iter()
            .collect();
        let mut headers = BTreeSet::new();
        let mut projected = BTreeSet::new();
        let mut sources = BTreeSet::new();
        while let Some(edge) = pending.pop() {
            match *edge {
                Edge::Alternatives(ref values) => pending.extend(values),
                Edge::Header(site, slot) => {
                    if headers.insert((site, slot)) {
                        pending.push(self.backedges.get(&(site, slot))?);
                    }
                }
                Edge::ResultOf(ref callee, call, Output::Writeback(position)) => {
                    if !projected.insert((call, position)) {
                        continue;
                    }
                    let arguments = self.arguments.get(&call)?;
                    for source in self.project_writeback(callee, position, cache)? {
                        pending.push(arguments.get(&source)?);
                    }
                }
                Edge::Formal(id) => {
                    let position = formals
                        .iter()
                        .find_map(|(&pos, &slot)| (slot == id).then_some(pos))?;
                    sources.insert(position);
                }
                _ => return None,
            }
        }
        (!sources.is_empty()).then_some(sources)
    }
}

/// Only a single agreed order can be used for named destructuring. An
/// unresolved provider cannot prove that it preserved the old pointee.
fn writeback_labels(
    sources: Option<BTreeSet<usize>>,
    labels: &BTreeMap<usize, Vec<String>>,
) -> Vec<String> {
    if labels.values().all(Vec::is_empty) {
        return Vec::new();
    }
    if let Some(sources) = sources {
        let mut orders = sources
            .iter()
            .map(|i| labels.get(i).map_or(&[][..], Vec::as_slice));
        if let Some(first) = orders.next() {
            if orders.all(|order| order == first) {
                return first.to_vec();
            }
        }
    }
    vec![AMBIGUOUS.to_owned()]
}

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
    pub(super) fn apply_writebacks(
        &mut self,
        callee: &Expr,
        args: &[Expr],
        labels: &BTreeMap<usize, Vec<String>>,
    ) {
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
            let slot = symbol.source_location.start.offset;
            let sources = self.context.output.writeback_sources(&factory, index);
            self.context
                .operations
                .labels
                .insert(slot, writeback_labels(sources, labels));
            let projection = Edge::ResultOf(
                Box::new(factory),
                callee.node_id().0,
                Output::Writeback(index),
            );
            self.context.output.aliases.insert(slot, projection);
        }
    }
}
