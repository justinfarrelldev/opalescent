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

/// An invocation freezes actuals as leaves, not expressions that could be
/// re-evaluated under a recursive binding of the same formal.
type Bindings = BTreeMap<usize, BTreeSet<Edge>>;

/// Each projection has separate equations for distinct argument origins.
/// In particular, two calls with different transform functions do not merge.
#[derive(Default)]
struct Origins {
    /// Lazily requested result equations, partitioned by actual arguments.
    equations: BTreeMap<Bindings, BTreeMap<Edge, BTreeSet<Edge>>>,
    /// Possible implementations when a mapper invokes an outer formal whose
    /// enclosing call is not itself part of the result expression.
    targets: BTreeMap<usize, BTreeSet<usize>>,
}

impl Origins {
    /// Only formal slots and named or literal function bodies reach the leaves.
    fn values(&self, edge: &Edge) -> impl Iterator<Item = &Edge> {
        self.equations
            .get(&Bindings::new())
            .and_then(|values| values.get(edge))
            .into_iter()
            .flatten()
    }

    /// Resolve the currently known local implementations of a callee.
    fn bodies(&self, edge: &Edge) -> impl Iterator<Item = usize> {
        self.values(edge)
            .flat_map(|value| self.implementations(value))
    }

    /// Only callable targets travel across invocation boundaries here; raw
    /// data origins remain symbolic until the specific call substitutes them.
    fn implementations(&self, value: &Edge) -> BTreeSet<usize> {
        match *value {
            Edge::Local(body) => BTreeSet::from([body]),
            Edge::Formal(slot) => self.targets.get(&slot).cloned().unwrap_or_default(),
            _ => BTreeSet::new(),
        }
    }

    /// Propagate named functions through actual-to-formal bindings, including
    /// wrappers which execute a mapper without returning its result.
    fn propagate_targets(&mut self, graph: &Graph) -> bool {
        let mut pending = BTreeMap::<usize, BTreeSet<usize>>::new();
        for (&site, (callee, _)) in graph.calls.values().flatten() {
            let Some(args) = graph.arguments.get(&site) else {
                continue;
            };
            for body in self.bodies(callee) {
                for (index, slot) in graph.formals.get(&body).into_iter().flatten() {
                    if let Some(arg) = args.get(index) {
                        pending.entry(*slot).or_default().extend(self.bodies(arg));
                    }
                }
            }
        }
        let mut changed = false;
        for (slot, additions) in pending {
            let targets = self.targets.entry(slot).or_default();
            let previous = targets.len();
            targets.extend(additions);
            changed |= targets.len() != previous;
        }
        changed
    }

    /// Project retained values back to their lexical parameter slots.
    fn slots(&self, edge: &Edge) -> impl Iterator<Item = usize> {
        self.values(edge).filter_map(|value| match *value {
            Edge::Formal(slot) => Some(slot),
            _ => None,
        })
    }

    /// Read the current approximation and schedule any unseen equation.
    fn demand(&mut self, bindings: &Bindings, edge: &Edge) -> BTreeSet<Edge> {
        if let Edge::Formal(slot) = edge {
            if let Some(actual) = bindings.get(slot) {
                return actual.clone();
            }
        }
        if matches!(edge, Edge::Formal(_) | Edge::Local(_)) {
            return BTreeSet::from([edge.clone()]);
        }
        self.equations
            .entry(bindings.clone())
            .or_default()
            .entry(edge.clone())
            .or_default()
            .clone()
    }

    /// Evaluate a single equation. Captured outer formals retain their own
    /// identities; only a formal of this exact body maps to an actual.
    fn evaluate(&mut self, graph: &Graph, bindings: &Bindings, edge: &Edge) -> BTreeSet<Edge> {
        let mut result = BTreeSet::new();
        match edge {
            Edge::ResultOf(factory, site, position) => {
                let bodies = self
                    .demand(bindings, factory)
                    .iter()
                    .flat_map(|value| self.implementations(value))
                    .collect::<BTreeSet<_>>();
                for body in bodies {
                    let mut invocation = bindings.clone();
                    for (index, slot) in graph.formals.get(&body).into_iter().flatten() {
                        let actual = graph.arguments.get(site).and_then(|args| args.get(index));
                        let values = actual
                            .map(|arg| self.demand(bindings, arg))
                            .unwrap_or_default();
                        invocation.insert(*slot, values);
                    }
                    for returned in graph.returned.get(&(body, *position)).into_iter().flatten() {
                        result.extend(self.demand(&invocation, returned));
                    }
                }
            }
            Edge::Alternatives(options) => {
                for item in options {
                    result.extend(self.demand(bindings, item));
                }
            }
            Edge::Header(site, slot) => {
                if let Some(value) = graph.backedges.get(&(*site, *slot)) {
                    result.extend(self.demand(bindings, value));
                }
            }
            Edge::Forward(slot) => {
                if let Some(value) = graph.initializers.get(slot) {
                    result.extend(self.demand(bindings, value));
                }
            }
            Edge::Local(_) | Edge::Formal(_) => {
                result.extend(self.demand(bindings, edge));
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
            origins
                .equations
                .entry(Bindings::new())
                .or_default()
                .entry(edge.clone())
                .or_default();
        }
        loop {
            let equations = origins
                .equations
                .iter()
                .map(|(bindings, edges)| {
                    (bindings.clone(), edges.keys().cloned().collect::<Vec<_>>())
                })
                .collect::<Vec<_>>();
            let mut changed = origins.propagate_targets(graph);
            for (bindings, edges) in &equations {
                for edge in edges {
                    let additions = origins.evaluate(graph, bindings, edge);
                    let values = origins
                        .equations
                        .entry(bindings.clone())
                        .or_default()
                        .entry(edge.clone())
                        .or_default();
                    let previous = values.len();
                    values.extend(additions);
                    changed |= values.len() != previous;
                }
            }
            if !changed
                && equations.len() == origins.equations.len()
                && equations
                    .iter()
                    .all(|(bindings, edges)| origins.equations[bindings].len() == edges.len())
            {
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
