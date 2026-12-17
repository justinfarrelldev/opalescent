//! Preserve mapper capture restrictions across generic wrappers without
//! forbidding synchronous helpers that only inspect callback arrays.
use super::{BTreeMap, BTreeSet, Edge, Expr, Graph, Span, TypeChecker, TypeError};
use crate::ast::AstNode;
use crate::type_system::checker::async_effects::invalid;

/// Capture requirements can originate in a dependency. Concrete arguments
/// are checked only in their own module, so their diagnostic spans stay local.
#[derive(Debug, Default, Clone)]
pub(super) struct Captures {
    /// Values retained by a mapper until its last child has finished.
    pub(super) sources: Vec<Edge>,
    /// Calls whose concrete type contains an unowned callback provider.
    pub(super) checks: Vec<(Edge, usize, Span)>,
}

impl TypeChecker {
    /// Once an operand is evaluated its callable result cannot be affected by
    /// writes from later arguments. Freeze even a known-empty alternative.
    pub(in crate::type_system::checker) fn freeze_operand(&mut self, expr: &Expr) {
        let edge = self
            .output_argument(expr)
            .unwrap_or_else(|| Edge::Alternatives(BTreeSet::new()));
        self.context.output.frozen.insert(expr.node_id().0, edge);
    }

    /// Register a possible generic capture before the limit is evaluated.
    pub(in crate::type_system::checker) fn record_mapper_capture(&mut self, source: &Expr) {
        if let Some(edge) = self.output_argument(source) {
            self.context.output.captures.sources.push(edge);
        }
    }

    /// Delay the check until all forward declarations and imports are linked.
    pub(in crate::type_system::checker) fn record_capture_constraint(
        &mut self,
        callee: &Expr,
        position: usize,
        span: Span,
    ) {
        if let Some(edge) = self.output_argument(callee) {
            self.context
                .output
                .captures
                .checks
                .push((edge, position, span));
        }
    }
}

impl Graph {
    /// Follow local aliases, branch joins and recursive loop equations once.
    fn capture_slots(&self, edge: &Edge, formal: bool) -> BTreeSet<usize> {
        let mut pending = vec![(edge.clone(), None::<super::Arguments>)];
        let mut seen = BTreeSet::new();
        let mut slots = BTreeSet::new();
        while let Some((next, environment)) = pending.pop() {
            if !seen.insert((next.clone(), environment.clone())) {
                continue;
            }
            match next {
                Edge::Formal(slot) if formal => {
                    slots.insert(slot);
                }
                Edge::Local(body) if !formal => {
                    slots.insert(body);
                }
                Edge::Alternatives(edges) => {
                    pending.extend(
                        edges
                            .into_iter()
                            .map(|alternative| (alternative, environment.clone())),
                    );
                }
                Edge::Header(site, slot) => {
                    if let Some(value) = self.backedges.get(&(site, slot)) {
                        pending.push((value.clone(), environment));
                    }
                }
                Edge::Forward(slot) => {
                    if let Some(value) = self.initializers.get(&slot) {
                        pending.push((value.clone(), environment));
                    }
                }
                Edge::ResultOf(factory, site, position) => {
                    // The outer formals are symbolic values, not missing actuals.
                    // Each nested application substitutes only its own parameters.
                    let identities = environment.unwrap_or_else(|| {
                        self.formals
                            .values()
                            .flat_map(|params| params.values())
                            .map(|&id| (id, Edge::Formal(id)))
                            .collect()
                    });
                    pending.extend(
                        self.project(*factory, (site, position), identities, Vec::new())
                            .into_iter()
                            .map(|(value, captured, _)| (value, Some(captured))),
                    );
                }
                _ => {}
            }
        }
        slots
    }

    /// Compute the backward closure from retained formal slots to wrappers'
    /// corresponding source slots. This terminates on recursive helper cycles.
    pub(super) fn capture_diagnostics(&self) -> Vec<TypeError> {
        if self.captures.checks.is_empty() {
            return Vec::new();
        }
        let mut pending = self
            .captures
            .sources
            .iter()
            .flat_map(|edge| self.capture_slots(edge, true))
            .collect::<Vec<_>>();
        let mut inputs = BTreeMap::<usize, BTreeSet<usize>>::new();
        for (&site, (callee, _)) in self.calls.values().flatten() {
            let Some(args) = self.arguments.get(&site) else {
                continue;
            };
            for body in self.capture_slots(callee, false) {
                for (index, slot) in self.formals.get(&body).into_iter().flatten() {
                    if let Some(actual) = args.get(index) {
                        inputs
                            .entry(*slot)
                            .or_default()
                            .extend(self.capture_slots(actual, true));
                    }
                }
            }
        }
        let mut required = BTreeSet::new();
        while let Some(slot) = pending.pop() {
            if required.insert(slot) {
                pending.extend(inputs.remove(&slot).into_iter().flatten());
            }
        }
        self.captures
            .checks
            .iter()
            .filter(|&(callee, index, _)| {
                self.capture_slots(callee, false).into_iter().any(|body| {
                    self.formals
                        .get(&body)
                        .and_then(|slots| slots.get(index))
                        .is_some_and(|slot| required.contains(slot))
                })
            })
            .map(|(_, _, span)| invalid(*span, TypeChecker::RAW_CALLBACK_CAPTURE))
            .collect()
    }
}
