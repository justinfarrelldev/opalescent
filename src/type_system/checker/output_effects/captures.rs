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

/// A finite set of symbolic sources for each expression. Projecting a result
/// substitutes its actuals *once*, in the caller's namespace. A recursive
/// invocation cannot overwrite the environment of a deferred argument.
#[derive(Default)]
struct Origins(BTreeMap<Edge, BTreeSet<Edge>>);

impl Origins {
    /// Only formal slots and named or literal function bodies reach the leaves.
    fn values(&self, edge: &Edge) -> impl Iterator<Item = &Edge> {
        self.0.get(edge).into_iter().flatten()
    }

    /// Resolve the currently known local implementations of a callee.
    fn bodies(&self, edge: &Edge) -> impl Iterator<Item = usize> {
        self.values(edge).filter_map(|value| match *value {
            Edge::Local(body) => Some(body),
            _ => None,
        })
    }

    /// Project retained values back to their lexical parameter slots.
    fn slots(&self, edge: &Edge) -> impl Iterator<Item = usize> {
        self.values(edge).filter_map(|value| match *value {
            Edge::Formal(slot) => Some(slot),
            _ => None,
        })
    }

    /// Register every dependency, including a factory within an application.
    fn include(&mut self, edge: &Edge) {
        if self.0.contains_key(edge) {
            return;
        }
        let mut values = BTreeSet::new();
        match edge {
            Edge::Formal(_) | Edge::Local(_) => {
                values.insert(edge.clone());
            }
            Edge::Alternatives(options) => {
                for option in options {
                    self.include(option);
                }
            }
            Edge::ResultOf(factory, ..) => self.include(factory),
            _ => {}
        }
        self.0.insert(edge.clone(), values);
    }

    /// Evaluate a single equation. Captured outer formals retain their own
    /// identities; only a formal of this exact body maps to an actual.
    fn evaluate(&self, graph: &Graph, edge: &Edge) -> BTreeSet<Edge> {
        let mut result = BTreeSet::new();
        match edge {
            Edge::ResultOf(factory, site, position) => {
                for body in self.bodies(factory) {
                    for returned in graph.returned.get(&(body, *position)).into_iter().flatten() {
                        for source in self.values(returned) {
                            if let Edge::Formal(slot) = source {
                                if let Some((index, _)) = graph
                                    .formals
                                    .get(&body)
                                    .into_iter()
                                    .flatten()
                                    .find(|(_, id)| *id == slot)
                                {
                                    if let Some(actual) =
                                        graph.arguments.get(site).and_then(|args| args.get(index))
                                    {
                                        result.extend(self.values(actual).cloned());
                                    }
                                    continue;
                                }
                            }
                            result.insert(source.clone());
                        }
                    }
                }
            }
            Edge::Alternatives(options) => {
                for item in options {
                    result.extend(self.values(item).cloned());
                }
            }
            Edge::Header(site, slot) => {
                if let Some(value) = graph.backedges.get(&(*site, *slot)) {
                    result.extend(self.values(value).cloned());
                }
            }
            Edge::Forward(slot) => {
                if let Some(value) = graph.initializers.get(slot) {
                    result.extend(self.values(value).cloned());
                }
            }
            _ => {}
        }
        result
    }

    /// Iterate to the least fixed point. Each step adds a formal or local
    /// identity from this finite graph; no recursive call strings are built.
    fn solve(graph: &Graph) -> Self {
        let mut origins = Self::default();
        for edge in graph
            .captures
            .sources
            .iter()
            .chain(graph.captures.checks.iter().map(|check| &check.0))
            .chain(
                graph
                    .calls
                    .values()
                    .flat_map(|calls| calls.values().map(|call| &call.0)),
            )
            .chain(graph.returned.values().flatten())
            .chain(graph.arguments.values().flat_map(|args| args.values()))
            .chain(graph.backedges.values())
            .chain(graph.initializers.values())
        {
            origins.include(edge);
        }
        let equations = origins
            .0
            .keys()
            .filter(|edge| {
                matches!(
                    edge,
                    Edge::ResultOf(..)
                        | Edge::Header(..)
                        | Edge::Forward(_)
                        | Edge::Alternatives(_)
                )
            })
            .cloned()
            .collect::<Vec<_>>();
        loop {
            let mut changed = false;
            for edge in &equations {
                let additions = origins.evaluate(graph, edge);
                let values = origins.0.entry(edge.clone()).or_default();
                let previous = values.len();
                values.extend(additions);
                changed |= values.len() != previous;
            }
            if !changed {
                return origins;
            }
        }
    }
}

impl Graph {
    /// Compute the backward closure from retained formal slots to wrappers'
    /// corresponding source slots. This terminates on recursive helper cycles.
    pub(super) fn capture_diagnostics(&self) -> Vec<TypeError> {
        if self.captures.checks.is_empty() || self.captures.sources.is_empty() {
            return Vec::new();
        }
        let origins = Origins::solve(self);
        let mut pending = self
            .captures
            .sources
            .iter()
            .flat_map(|edge| origins.slots(edge))
            .collect::<Vec<_>>();
        let mut inputs = BTreeMap::<usize, BTreeSet<usize>>::new();
        for (&site, (callee, _)) in self.calls.values().flatten() {
            let Some(args) = self.arguments.get(&site) else {
                continue;
            };
            for body in origins.bodies(callee) {
                for (index, slot) in self.formals.get(&body).into_iter().flatten() {
                    if let Some(actual) = args.get(index) {
                        inputs
                            .entry(*slot)
                            .or_default()
                            .extend(origins.slots(actual));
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
                origins.bodies(callee).any(|body| {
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
