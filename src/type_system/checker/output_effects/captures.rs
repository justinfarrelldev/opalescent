//! Track concrete callback providers through generic wrappers without mixing
//! transform arguments from different calls of the same mapper owner.
use super::{BTreeMap, BTreeSet, Edge, Expr, Graph, Span, TypeChecker, TypeError};
use crate::ast::AstNode;
use crate::type_system::checker::async_effects::invalid;

/// Capture sources travel with dependency summaries. Only checks from the
/// current module produce diagnostics, keeping their spans local.
#[derive(Debug, Default, Clone)]
pub(super) struct Captures {
    /// Only module-level bodies lack a defining lexical invocation. Local
    /// lambdas have captures even when bound to a diagnostic display name.
    pub(super) module_bodies: BTreeSet<usize>,
    /// Mapper inputs by the body that executes the mapping operation.
    pub(super) sources: BTreeMap<usize, Vec<Edge>>,
    /// Each concrete argument whose type contains a raw callback provider.
    pub(super) checks: BTreeMap<(usize, usize), (Edge, Span)>,
}

impl TypeChecker {
    /// Later arguments cannot mutate the result of an evaluated operand.
    pub(in crate::type_system::checker) fn freeze_operand(&mut self, expr: &Expr) {
        let edge = self
            .output_argument(expr)
            .unwrap_or_else(|| Edge::Alternatives(BTreeSet::new()));
        self.context.output.frozen.insert(expr.node_id().0, edge);
    }

    /// Register a possible generic capture before the limit is evaluated.
    pub(in crate::type_system::checker) fn record_mapper_capture(&mut self, source: &Expr) {
        if let (Some(owner), Some(edge)) = (
            self.symbol_table.current_function_span(),
            self.output_argument(source),
        ) {
            self.context
                .output
                .captures
                .sources
                .entry(owner.start.offset)
                .or_default()
                .push(edge);
        }
    }

    /// Delay the check until forward declarations and imports are linked.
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
                .insert((callee.node_id().0, position), (edge, span));
        }
    }
}

/// A callable can participate both as a transform and as a retained value.
/// Only retaining the latter constitutes a violation, not invoking it.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Origin {
    /// Callable body and the lexical environment in which it was created.
    Body(usize, usize),
    /// Concrete argument identified by call site and position.
    Provider(usize, usize),
}

/// Actuals are frozen leaves, not expressions that a recursive call could
/// re-evaluate after rebinding the original arguments.
type Values = BTreeSet<Origin>;
/// Lexical slots in one abstract invocation, including outer captures.
type Bindings = BTreeMap<usize, Values>;

/// Demand-driven equations. Both the leaves and the lexical slots come from
/// finite program identities. Recursion never constructs a call string.
#[derive(Default)]
struct Origins {
    /// Projected values keyed by invocation, including recursive results.
    equations: BTreeMap<(Bindings, Edge), Values>,
    /// Intern by direct and transitively reachable leaves per slot, not by a
    /// chain of enclosing contexts. Recursive closure construction converges.
    environments: BTreeMap<(Bindings, Bindings), usize>,
    /// Finite summaries of the bindings reachable from each environment.
    reachable: Vec<Bindings>,
    /// Full closure values for each ID. Merge nested alternatives rather than
    /// dropping provider provenance when two abstract environments coincide.
    captures: Vec<Bindings>,
    /// Bodies reached with these exact arguments.
    invocations: BTreeSet<(usize, Bindings)>,
    /// New equation, invocation, or leaf discovered on this pass.
    changed: bool,
}

impl Origins {
    /// Freeze the defining environment. Nested closure IDs are erased only
    /// in the interning key; the stored bindings retain the callable edges.
    fn environment(&mut self, bindings: &Bindings) -> usize {
        let mut direct = Bindings::new();
        let mut reachable = Bindings::new();
        for (&slot, values) in bindings {
            for &value in values {
                let leaf = match value {
                    Origin::Body(body, context) => {
                        for (&outer, origins) in &self.reachable[context] {
                            reachable.entry(outer).or_default().extend(origins);
                        }
                        Origin::Body(body, 0)
                    }
                    provider @ Origin::Provider(..) => provider,
                };
                direct.entry(slot).or_default().insert(leaf);
                reachable.entry(slot).or_default().insert(leaf);
            }
        }
        let id = *self
            .environments
            .entry((direct, reachable.clone()))
            .or_insert_with(|| {
                let next = self.captures.len();
                self.captures.push(Bindings::new());
                self.reachable.push(reachable);
                next
            });
        for (&slot, values) in bindings {
            let known = self.captures[id].entry(slot).or_default();
            let previous = known.len();
            known.extend(values);
            self.changed |= previous != known.len();
        }
        id
    }

    /// Read the current solution and schedule unseen projections.
    fn demand(&mut self, bindings: &Bindings, edge: &Edge) -> Values {
        match *edge {
            Edge::Formal(slot) => bindings.get(&slot).cloned().unwrap_or_default(),
            Edge::Local(body) => Values::from([Origin::Body(body, self.environment(bindings))]),
            _ => self
                .equations
                .entry((bindings.clone(), edge.clone()))
                .or_insert_with(|| {
                    self.changed = true;
                    Values::new()
                })
                .clone(),
        }
    }

    /// Bind parameters simultaneously in the defining scope. Argument
    /// expressions still evaluate in the caller, including recursive actuals.
    fn invoke(
        &mut self,
        graph: &Graph,
        bindings: &Bindings,
        callee: &Edge,
        site: usize,
    ) -> Vec<(usize, Bindings)> {
        let mut calls = Vec::new();
        for target in self.demand(bindings, callee) {
            let Origin::Body(body, context) = target else {
                continue;
            };
            let mut next = if graph.captures.module_bodies.contains(&body) {
                Bindings::new()
            } else {
                self.captures[context].clone()
            };
            for (&index, &slot) in graph.formals.get(&body).into_iter().flatten() {
                let mut actual = graph
                    .arguments
                    .get(&site)
                    .and_then(|args| args.get(&index))
                    .map(|edge| self.demand(bindings, edge))
                    .unwrap_or_default();
                if graph.captures.checks.contains_key(&(site, index)) {
                    actual.insert(Origin::Provider(site, index));
                }
                next.insert(slot, actual);
            }
            calls.push((body, next));
        }
        calls
    }

    /// Project only the selected return ordinal or mutable writeback.
    fn evaluate(&mut self, graph: &Graph, bindings: &Bindings, edge: &Edge) -> Values {
        let mut result = Values::new();
        match edge {
            Edge::ResultOf(factory, site, position) => {
                for (body, invocation) in self.invoke(graph, bindings, factory, *site) {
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
            _ => {}
        }
        result
    }

    /// Follow calls even when the mapper owner returns void. Never pool the
    /// possible targets of a formal across independent invocations.
    fn execute(&mut self, graph: &Graph, bindings: &Bindings, callee: &Edge, site: usize) {
        for call in self.invoke(graph, bindings, callee, site) {
            self.changed |= self.invocations.insert(call);
        }
    }

    /// Evaluating an equation can discover more equations. Visit only the
    /// keys present at the beginning of this pass, not the growing table.
    fn projection_pass(&mut self, graph: &Graph) {
        let snapshot: Vec<_> = self.equations.keys().cloned().collect();
        for key in snapshot {
            let additions = self.evaluate(graph, &key.0, &key.1);
            let values = self.equations.entry(key).or_default();
            let previous = values.len();
            values.extend(additions);
            self.changed |= previous != values.len();
        }
    }

    /// Iterate to the least fixed point, including new projection demands
    /// discovered when a previously unknown higher-order callee resolves.
    fn retained(mut self, graph: &Graph) -> BTreeSet<(usize, usize)> {
        let mut retained = BTreeSet::new();
        // Ordinary nongeneric callers can supply a transform, and invoking
        // a returned closure may require no arguments or checks of its own.
        self.invocations
            .extend(graph.calls.keys().map(|&owner| (owner, Bindings::new())));
        loop {
            self.changed = false;
            for (&(site, _), (callee, _)) in &graph.captures.checks {
                self.execute(graph, &Bindings::new(), callee, site);
            }
            for (body, bindings) in self.invocations.clone() {
                for edge in graph.captures.sources.get(&body).into_iter().flatten() {
                    for value in self.demand(&bindings, edge) {
                        if let Origin::Provider(site, index) = value {
                            retained.insert((site, index));
                        }
                    }
                }
                for (&site, (callee, _)) in graph.calls.get(&body).into_iter().flatten() {
                    self.execute(graph, &bindings, callee, site);
                }
            }
            self.projection_pass(graph);
            if !self.changed {
                return retained;
            }
        }
    }
}

impl Graph {
    /// Report each unowned provider once, at its original concrete argument.
    pub(super) fn capture_diagnostics(&self) -> Vec<TypeError> {
        if self.captures.checks.is_empty() || self.captures.sources.is_empty() {
            return Vec::new();
        }
        Origins::default()
            .retained(self)
            .into_iter()
            .map(|key| {
                invalid(
                    self.captures.checks[&key].1,
                    TypeChecker::RAW_CALLBACK_CAPTURE,
                )
            })
            .collect()
    }
}
