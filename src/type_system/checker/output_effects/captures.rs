//! Track concrete callback providers through generic wrappers without mixing
//! transform arguments from different calls of the same mapper owner.
use super::{BTreeMap, BTreeSet, Edge, Expr, Graph, Span, TypeChecker, TypeError};
use crate::ast::AstNode;
use crate::type_system::{async_types, types::CoreType};

/// A concrete argument can have multiple independent raw callback fields.
/// Arrays pass through their element's paths; only Pair selects an ordinal.
#[derive(Clone, Debug)]
pub(super) struct Constraint {
    /// Called helper before substituting actual arguments.
    pub(super) callee: Edge,
    /// Source argument for diagnostics in the defining module.
    pub(super) span: Span,
    /// Field ordinals, outermost first, for each provider in this argument.
    pub(super) paths: Vec<Vec<usize>>,
}
use crate::type_system::checker::async_effects::invalid;

/// Capture constraints travel with dependency summaries. Blame a triggering
/// local invocation when the provider itself belongs to another module.
#[derive(Debug, Default, Clone)]
pub(super) struct Captures {
    /// Only module-level bodies lack a defining lexical invocation. Local
    /// lambdas have captures even when bound to a diagnostic display name.
    pub(super) module_bodies: BTreeSet<usize>,
    /// Calls in the diagnostic module, before crossing a dependency boundary.
    pub(super) local_calls: BTreeMap<usize, Span>,
    /// Provider constraints originating outside the diagnostic module.
    pub(super) imported: BTreeSet<usize>,
    /// Async constructors that own a promise argument until activation.
    pub(super) nested: BTreeSet<usize>,
    /// Linked discard owners whose source positions belong to a dependency.
    pub(super) imported_discards: BTreeSet<usize>,
    /// Explicit discards, grouped by the body executing them.
    pub(super) discards: BTreeMap<usize, Vec<(Span, Edge)>>,
    /// Mapper inputs by the body that executes the mapping operation.
    pub(super) sources: BTreeMap<usize, Vec<Edge>>,
    /// Each concrete argument whose type contains a raw callback provider.
    pub(super) checks: BTreeMap<(usize, usize), Constraint>,
}

impl TypeChecker {
    /// Test harness callbacks execute independently of ordinary call edges.
    pub(in crate::type_system::checker) fn register_native_capture_root(&mut self, span: Span) {
        self.context
            .output
            .captures
            .module_bodies
            .insert(span.start.offset);
    }

    /// Later arguments cannot mutate the result of an evaluated operand.
    pub(in crate::type_system::checker) fn freeze_operand(&mut self, expr: &Expr) {
        let edge = self
            .output_argument(expr)
            .unwrap_or_else(|| Edge::Alternatives(BTreeSet::new()));
        self.context.output.frozen.insert(expr.node_id().0, edge);
    }

    /// A synchronous factory forwards a cold owner without adding a layer.
    /// Delay the discard decision until its actual producer is known.
    pub(in crate::type_system::checker) fn record_discard(&mut self, operand: &Expr, span: Span) {
        if let (Some(owner), Some(edge)) = (self.effect_owner(), self.output_argument(operand)) {
            self.context
                .output
                .captures
                .discards
                .entry(owner.start.offset)
                .or_default()
                .push((span, edge));
        }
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

    /// Leave opaque aggregates intact, but distinguish callback-bearing
    /// product fields from their non-retained siblings, including nested zips.
    fn provider_paths(&self, ty: &CoreType, span: Span) -> Vec<Vec<usize>> {
        let mut paths = Vec::new();
        let mut pending = vec![(ty, Vec::new())];
        while let Some((value, path)) = pending.pop() {
            match *value {
                CoreType::Array(ref element) => pending.push((element, path)),
                CoreType::Generic {
                    ref name,
                    ref type_args,
                } if name == "Pair" => {
                    for (index, field) in type_args.iter().enumerate() {
                        let mut selected = path.clone();
                        selected.push(index);
                        pending.push((field, selected));
                    }
                }
                CoreType::Function { .. } if !async_types::is_async_callable(value) => {
                    paths.push(path);
                }
                _ if self.check_async_capture_shape(value, span).is_err() => paths.push(path),
                _ => {}
            }
        }
        paths
    }

    /// Delay the check until forward declarations and imports are linked.
    pub(in crate::type_system::checker) fn record_capture_constraint(
        &mut self,
        callee: &Expr,
        position: usize,
        span: Span,
        ty: &CoreType,
    ) {
        if let Some(edge) = self.output_argument(callee) {
            let paths = self.provider_paths(ty, span);
            self.context.output.captures.checks.insert(
                (callee.node_id().0, position),
                Constraint {
                    callee: edge,
                    span,
                    paths,
                },
            );
        }
    }
}

/// A callable can participate both as a transform and as a retained value.
/// Only retaining the latter constitutes a violation, not invoking it.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Origin {
    /// A constructed async body. Its returned value exists only after await.
    Cold(usize, usize),
    /// Callable body and the lexical environment in which it was created.
    Body(usize, usize),
    /// Zipped element expressions and the environment that constructed them.
    Pair(usize, usize),
    /// Summary-only marker for a factory call on a nested capture path.
    Factory(usize),
    /// Call site, argument, provider path and number of fields consumed.
    Provider(usize, usize, usize, usize),
}

/// Actuals are frozen leaves, not expressions that a recursive call could
/// re-evaluate after rebinding the original arguments.
type Values = BTreeSet<Origin>;
/// Lexical slots in one abstract invocation, including outer captures.
type Slots = BTreeMap<usize, Values>;

#[derive(Clone, Default, PartialEq, Eq, PartialOrd, Ord)]
/// A finite invocation identity. No unbounded stack of caller IDs is retained.
struct Bindings {
    /// Interned, cycle-free projection path to the closure factory.
    site: Option<usize>,
    /// Last caller in this module for dependency diagnostics.
    local: Option<usize>,
    /// Lexical values visible in this body.
    slots: Slots,
}

/// Demand-driven equations. Both the leaves and the lexical slots come from
/// finite program identities. Ordinary invocation traversal is path independent.
#[derive(Default)]
struct Origins {
    /// Product expressions are finite program identities, like closure bodies.
    pairs: Vec<[Edge; 2]>,
    /// Reverse lookup for canonical field-expression IDs.
    pair_ids: BTreeMap<[Edge; 2], usize>,
    /// Bodies with identical linked return equations have a single continuation.
    /// Lexical slots and actual inputs still participate in equation identity.
    representatives: BTreeMap<usize, usize>,
    /// Projection ancestors (parent, body). All recursive edges to an active
    /// body share its entry, regardless of the number of recursive sites.
    paths: Vec<(Option<usize>, usize)>,
    /// Acyclic applications retain both call site and selected callee.
    path_ids: BTreeMap<(Option<usize>, usize, usize), usize>,
    /// Projected values keyed by invocation, including recursive results.
    equations: BTreeMap<(Bindings, Edge), Values>,
    /// Keep exact nested identities on acyclic paths. Summarize only a
    /// recursive capture, retaining its reachable origins by argument slot.
    environments: BTreeMap<(Bindings, BTreeMap<usize, Slots>), usize>,
    /// Finite summaries of the bindings reachable from each environment.
    reachable: Vec<Slots>,
    /// Full closure values for each ID. Merge nested alternatives rather than
    /// dropping provider provenance when two abstract environments coincide.
    captures: Vec<Bindings>,
    /// Bodies reached with these exact arguments.
    invocations: BTreeSet<(usize, Bindings)>,
    /// New equation, invocation, or leaf discovered on this pass.
    changed: bool,
}

impl Origins {
    /// Compare all result positions, including mutable writebacks. Use linked
    /// identities so distinct lexical captures never compare equal by spelling.
    fn new(graph: &Graph) -> Self {
        let mut summaries = BTreeMap::new();
        for (&(body, position), edges) in &graph.returned {
            summaries
                .entry(body)
                .or_insert_with(Vec::new)
                .push((position, edges));
        }
        let mut classes = BTreeMap::new();
        let representatives = summaries
            .into_iter()
            .map(|(body, summary)| (body, *classes.entry(summary).or_insert(body)))
            .collect();
        Self {
            representatives,
            ..Self::default()
        }
    }

    /// Distinguish calls through the same forwarding helper without widening
    /// unrelated nested applications of its internal factory call.
    fn projection_path(&mut self, parent: Option<usize>, site: usize, body: usize) -> usize {
        let body = self.representatives.get(&body).copied().unwrap_or(body);
        let mut cursor = parent;
        while let Some(id) = cursor {
            let (previous, active) = self.paths[id];
            if active == body {
                return id;
            }
            cursor = previous;
        }
        *self
            .path_ids
            .entry((parent, site, body))
            .or_insert_with(|| {
                let id = self.paths.len();
                self.paths.push((parent, body));
                id
            })
    }

    /// A repeated factory path closes a recursive context path. Never grow
    /// the interning key across this edge, but keep the full callable edges
    /// in the stored environment for subsequent invocation.
    fn environment(&mut self, bindings: &Bindings) -> usize {
        let mut direct = Bindings {
            site: bindings.site,
            local: bindings.local,
            slots: Slots::new(),
        };
        let mut nested = BTreeMap::<usize, Slots>::new();
        let mut reachable = Slots::new();
        for (&slot, values) in &bindings.slots {
            for &value in values {
                let mut key = value;
                let leaf = match value {
                    Origin::Body(body, context)
                    | Origin::Pair(body, context)
                    | Origin::Cold(body, context) => {
                        let summary = match value {
                            Origin::Pair(..) => Origin::Pair(body, 0),
                            Origin::Cold(..) => Origin::Cold(body, 0),
                            _ => Origin::Body(body, 0),
                        };
                        let recursive = bindings.site.is_some_and(|site| {
                            self.reachable[context]
                                .values()
                                .any(|leaves| leaves.contains(&Origin::Factory(site)))
                        });
                        if recursive {
                            key = summary;
                        }
                        for (&outer, origins) in &self.reachable[context] {
                            if recursive {
                                nested
                                    .entry(slot)
                                    .or_default()
                                    .entry(outer)
                                    .or_default()
                                    .extend(origins);
                            }
                            reachable.entry(outer).or_default().extend(origins);
                        }
                        summary
                    }
                    provider @ (Origin::Provider(..) | Origin::Factory(_)) => provider,
                };
                direct.slots.entry(slot).or_default().insert(key);
                reachable.entry(slot).or_default().insert(leaf);
            }
        }
        if let Some(site) = bindings.site {
            reachable
                .entry(site)
                .or_default()
                .insert(Origin::Factory(site));
        }
        let id = *self
            .environments
            .entry((direct, nested))
            .or_insert_with(|| {
                let next = self.captures.len();
                self.captures.push(Bindings {
                    site: bindings.site,
                    ..Bindings::default()
                });
                self.reachable.push(reachable);
                next
            });
        for (&slot, values) in &bindings.slots {
            let known = self.captures[id].slots.entry(slot).or_default();
            let previous = known.len();
            known.extend(values);
            self.changed |= previous != known.len();
        }
        id
    }

    /// Project from the producer's lexical slots and recursive factory path,
    /// retaining only the observer's local diagnostic attribution.
    fn restore(&self, context: usize, observer: &Bindings) -> Bindings {
        Bindings {
            local: observer.local,
            ..self.captures[context].clone()
        }
    }

    /// Read the current solution and schedule unseen projections.
    fn demand(&mut self, bindings: &Bindings, edge: &Edge) -> Values {
        match *edge {
            Edge::Formal(slot) => bindings.slots.get(&slot).cloned().unwrap_or_default(),
            Edge::Local(body) => Values::from([Origin::Body(body, self.environment(bindings))]),
            Edge::Pair(ref fields) => {
                let id = *self.pair_ids.entry((**fields).clone()).or_insert_with(|| {
                    let id = self.pairs.len();
                    self.pairs.push((**fields).clone());
                    id
                });
                Values::from([Origin::Pair(id, self.environment(bindings))])
            }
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
        projection_parent: Option<usize>,
    ) -> Vec<(usize, Bindings)> {
        let mut calls = Vec::new();
        for target in self.demand(bindings, callee) {
            let Origin::Body(body, context) = target else {
                continue;
            };
            let mut next = if graph.captures.module_bodies.contains(&body) {
                Slots::new()
            } else {
                self.captures[context].slots.clone()
            };
            let local = graph
                .captures
                .local_calls
                .contains_key(&site)
                .then_some(site)
                .or(bindings.local);
            for (&index, &slot) in graph.formals.get(&body).into_iter().flatten() {
                let mut actual = graph
                    .arguments
                    .get(&site)
                    .and_then(|args| args.get(&index))
                    .map(|edge| self.demand(bindings, edge))
                    .unwrap_or_default();
                if let Some(check) = graph.captures.checks.get(&(site, index)) {
                    actual.extend(
                        (0..check.paths.len()).map(|path| Origin::Provider(site, index, path, 0)),
                    );
                }
                next.insert(slot, actual);
            }
            calls.push((
                body,
                Bindings {
                    site: Some(self.projection_path(projection_parent, site, body)),
                    local,
                    slots: next,
                },
            ));
        }
        calls
    }

    /// Project only the selected return ordinal or mutable writeback.
    fn evaluate(&mut self, graph: &Graph, bindings: &Bindings, edge: &Edge) -> Values {
        let mut result = Values::new();
        match edge {
            // Discarding a request drops the cold job and all its captures.
            Edge::Admission(_, work) => result.extend(self.demand(bindings, work)),
            Edge::ResultOf(receiver, _, super::Output::Field(index)) => {
                // The receiver can have crossed a factory call since zip.
                // Resolve the selected field against its original slots.
                for value in self.demand(bindings, receiver) {
                    if let Origin::Provider(site, arg, path, depth) = value {
                        let fields = &graph.captures.checks[&(site, arg)].paths[path];
                        if fields.get(depth) == Some(index) {
                            result.insert(Origin::Provider(
                                site,
                                arg,
                                path,
                                depth.saturating_add(1),
                            ));
                        }
                    } else if let Origin::Pair(id, context) = value {
                        let field = self.pairs[id][*index].clone();
                        let captured = self.restore(context, bindings);
                        result.extend(self.demand(&captured, &field));
                    }
                }
            }
            Edge::ResultOf(operation, _, super::Output::Awaited(field)) => {
                for value in self.demand(bindings, operation) {
                    if let Origin::Cold(body, context) = value {
                        let captured = self.restore(context, bindings);
                        let key = (body, super::Output::Result(*field));
                        for returned in graph.returned.get(&key).into_iter().flatten() {
                            result.extend(self.demand(&captured, returned));
                        }
                    } else {
                        result.insert(value);
                    }
                }
            }
            Edge::ResultOf(factory, site, position) => {
                for (body, invocation) in
                    self.invoke(graph, bindings, factory, *site, bindings.site)
                {
                    if graph.deadlines.bodies.contains(&body)
                        && matches!(*position, super::Output::Result(_))
                    {
                        result.insert(Origin::Cold(body, self.environment(&invocation)));
                        continue;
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
            _ => {}
        }
        result
    }

    /// Follow calls even when the mapper owner returns void. Never pool the
    /// possible targets of a formal across independent invocations.
    fn execute(&mut self, graph: &Graph, bindings: &Bindings, callee: &Edge, site: usize) {
        for call in self.invoke(graph, bindings, callee, site, None) {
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
    fn retained(
        mut self,
        graph: &Graph,
        violations: &mut BTreeMap<usize, Span>,
    ) -> BTreeSet<(usize, usize, Option<usize>)> {
        let mut retained = BTreeSet::new();
        // Ordinary nongeneric callers can supply a transform, and invoking
        // a returned closure may require no arguments or checks of its own.
        self.invocations.extend(
            graph
                .captures
                .module_bodies
                .iter()
                .map(|&owner| (owner, Bindings::default())),
        );
        let owned_sites = graph
            .calls
            .values()
            .flat_map(|calls| calls.keys().copied())
            .collect::<BTreeSet<_>>();
        loop {
            self.changed = false;
            for (&(site, _), check) in &graph.captures.checks {
                // Only ownerless initializers need a synthetic invocation.
                if !owned_sites.contains(&site) {
                    self.execute(graph, &Bindings::default(), &check.callee, site);
                }
            }
            for (body, bindings) in self.invocations.clone() {
                for &(span, ref edge) in graph.captures.discards.get(&body).into_iter().flatten() {
                    if self.demand(&bindings, edge).into_iter().any(|value| matches!(value, Origin::Cold(producer, _) if graph.captures.nested.contains(&producer))) {
                        let blame = if graph.captures.imported_discards.contains(&body) {
                            bindings
                                .local
                                .and_then(|site| graph.captures.local_calls.get(&site).copied())
                        } else {
                            Some(span)
                        };
                        if let Some(location) = blame {
                            violations.insert(location.start.offset, location);
                        }
                    }
                }
                for edge in graph.captures.sources.get(&body).into_iter().flatten() {
                    for value in self.demand(&bindings, edge) {
                        if let Origin::Provider(site, index, ..) = value {
                            // The call that executes a returned closure, not the
                            // earlier factory call, triggers the retention.
                            let caller = if graph.captures.imported.contains(&site) {
                                bindings.local
                            } else {
                                None
                            };
                            retained.insert((site, index, caller));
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

#[cfg(test)]
#[path = "capture_tests.rs"]
mod tests;

impl Graph {
    /// Report each unowned provider once, at its original concrete argument.
    pub(super) fn capture_diagnostics(&self) -> Vec<TypeError> {
        if (self.captures.checks.is_empty() || self.captures.sources.is_empty())
            && (self.captures.discards.is_empty() || self.captures.nested.is_empty())
        {
            return Vec::new();
        }
        let mut violations = BTreeMap::new();
        Origins::new(self)
            .retained(self, &mut violations)
            .into_iter()
            .filter_map(|(site, index, caller)| {
                let span = if self.captures.imported.contains(&site) {
                    self.captures.local_calls[&caller?]
                } else {
                    self.captures.checks[&(site, index)].span
                };
                Some(invalid(span, TypeChecker::RAW_CALLBACK_CAPTURE))
            })
            .chain(violations.into_values().map(|span| invalid(span, "discard_promise cannot erase a nested promise; await the enclosing operation or discard the argument before constructing it")))
            .collect()
    }
}
