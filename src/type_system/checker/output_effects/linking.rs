//! Link the symbolic invocation graph for diagnostics and helper reachability. An
//! imported body and each of its call sites keep separate identities even
//! when two sources have identical offsets. Never copy a dependency's roots:
//! callers only reach private helpers through exported values.
use super::{BTreeMap, BTreeSet, Edge, Graph, ModuleResolver, TypeChecker, TypeError};

/// Dense IDs are private to one diagnostic traversal. Source spans and
/// argument/result ordinals are not identities and must not be relocated.
#[derive(Default)]
struct Linker {
    /// Source module and local identity to traversal identity.
    ids: BTreeMap<String, BTreeMap<usize, usize>>,
    /// Next unique identity, shared across the dependency closure.
    next: usize,
    /// Modules reached by references in already linked bodies.
    pending: BTreeSet<String>,
    /// Public aliases can themselves refer to imported values.
    expanding: BTreeSet<(String, usize)>,
}

impl Linker {
    /// Intern each source identity once, including forward references.
    fn id(&mut self, module: &str, source: usize) -> usize {
        let table = self.ids.entry(module.to_owned()).or_default();
        *table.entry(source).or_insert_with(|| {
            let id = self.next;
            self.next = self.next.checked_add(1).expect("effect graph too large");
            id
        })
    }

    /// Resolve each import in the defining module, not the caller's scope.
    fn edge(&mut self, resolver: &ModuleResolver, module: &str, edge: &Edge) -> Edge {
        match edge {
            // A traversal-local index has no meaning in an exported graph.
            Edge::Frozen(_) | Edge::Activated(_) => {
                Edge::Unverified(format!("{module}::invalid traversal identity"))
            }
            Edge::Pair(fields) => Edge::Pair(Box::new([
                self.edge(resolver, module, &fields[0]),
                self.edge(resolver, module, &fields[1]),
            ])),
            Edge::Admission(work) => Edge::Admission(Box::new(self.edge(resolver, module, work))),
            Edge::Local(node) => Edge::Local(self.id(module, *node)),
            Edge::Formal(slot) => Edge::Formal(self.id(module, *slot)),
            Edge::Forward(slot) => Edge::Forward(self.id(module, *slot)),
            Edge::Header(site, slot) => {
                Edge::Header(self.id(module, *site), self.id(module, *slot))
            }
            Edge::ResultOf(factory, site, index) => Edge::ResultOf(
                Box::new(self.edge(resolver, module, factory)),
                self.id(module, *site),
                *index,
            ),
            Edge::Alternatives(options) => {
                Edge::alternatives(options.iter().map(|item| self.edge(resolver, module, item)))
            }
            Edge::Acquisition(_)
            | Edge::Sink(_)
            | Edge::Unverified(_)
            | Edge::ColdNative(_)
            | Edge::Native(_)
            | Edge::Uninterruptible(..) => edge.clone(),
            Edge::Foreign(import) => {
                let provider = &import.provider;
                let unknown = || Edge::Unverified(format!("{provider}::{}", import.export));
                let Some(graph) = resolver
                    .effects(provider)
                    .filter(|g| g.revision == import.revision)
                else {
                    return unknown();
                };
                let key = (provider.clone(), import.slot);
                if !self.expanding.insert(key.clone()) {
                    return unknown();
                }
                self.pending.insert(provider.clone());
                let linked = graph
                    .bindings
                    .get(&import.slot)
                    .map(|body| Edge::Local(self.id(provider, *body)))
                    .or_else(|| {
                        graph
                            .aliases
                            .get(&import.slot)
                            .map(|alias| self.edge(resolver, provider, alias))
                    });
                self.expanding.remove(&key);
                linked.unwrap_or_else(unknown)
            }
        }
    }

    /// Rebase capture and discard constraints together with their producers.
    fn link_captures(
        &mut self,
        resolver: &ModuleResolver,
        module: &str,
        source: &Graph,
        target: &mut Graph,
    ) {
        for &body in &source.captures.module_bodies {
            target.captures.module_bodies.insert(self.id(module, body));
        }
        for &body in &source.captures.nested {
            target.captures.nested.insert(self.id(module, body));
        }
        for (&body, checks) in &source.captures.discards {
            let discards = checks
                .iter()
                .map(|&(span, ref edge)| (span, self.edge(resolver, module, edge)))
                .collect();
            let owner = self.id(module, body);
            if !module.is_empty() {
                target.captures.imported_discards.insert(owner);
            }
            target.captures.discards.insert(owner, discards);
        }
        for (&body, edges) in &source.captures.sources {
            let sources = edges
                .iter()
                .map(|edge| self.edge(resolver, module, edge))
                .collect();
            target
                .captures
                .sources
                .insert(self.id(module, body), sources);
        }
        for (&(site, index), check) in &source.captures.checks {
            let linked = self.id(module, site);
            if !module.is_empty() {
                target.captures.imported.insert(linked);
            }
            target.captures.checks.insert(
                (linked, index),
                super::captures::Constraint {
                    callee: self.edge(resolver, module, &check.callee),
                    ..check.clone()
                },
            );
        }
    }

    /// Copy the executable equations, leaving lexical lookup tables behind.
    fn include(
        &mut self,
        resolver: &ModuleResolver,
        module: &str,
        source: &Graph,
        target: &mut Graph,
    ) {
        self.link_captures(resolver, module, source, target);
        for (&body, sites) in &source.workers.bodies {
            let calls = sites.iter().map(|&site| self.id(module, site)).collect();
            target.workers.bodies.insert(self.id(module, body), calls);
        }
        for &body in &source.workers.process_cleanup {
            target.workers.process_cleanup.insert(self.id(module, body));
        }
        for (&site, name) in &source.workers.direct {
            target
                .workers
                .direct
                .insert(self.id(module, site), name.clone());
        }
        for &site in &source.workers.leaves {
            target.workers.leaves.insert(self.id(module, site));
        }
        self.link_submissions(module, source, target);
        for (&node, name) in &source.names {
            target.names.insert(self.id(module, node), name.clone());
        }
        for &site in &source.protected_calls {
            target.protected_calls.insert(self.id(module, site));
        }
        for (&node, sink) in &source.sinks {
            target.sinks.insert(self.id(module, node), sink.clone());
        }
        for (&node, slots) in &source.formals {
            let formals = slots
                .iter()
                .map(|(&index, &slot)| (index, self.id(module, slot)))
                .collect();
            target.formals.insert(self.id(module, node), formals);
        }
        for (&slot, edge) in &source.initializers {
            target
                .initializers
                .insert(self.id(module, slot), self.edge(resolver, module, edge));
        }
        for (&(site, slot), edge) in &source.backedges {
            target.backedges.insert(
                (self.id(module, site), self.id(module, slot)),
                self.edge(resolver, module, edge),
            );
        }
        for (&(node, index), results) in &source.returned {
            let edges = results
                .iter()
                .map(|item| self.edge(resolver, module, item))
                .collect();
            target
                .returned
                .insert((self.id(module, node), index), edges);
        }
        for (&site, args) in &source.arguments {
            let values = args
                .iter()
                .map(|(&index, edge)| (index, self.edge(resolver, module, edge)))
                .collect();
            target.arguments.insert(self.id(module, site), values);
        }
        for (&node, calls) in &source.calls {
            let outgoing = calls
                .iter()
                .map(|(&site, (edge, span))| {
                    // The scheduler may expand a provider's lazy callable
                    // alias. A worker cannot perform the cache read required
                    // to reach that same function in the generated image.
                    if let Edge::Foreign(import) = edge {
                        let direct = resolver.effects(&import.provider).is_some_and(|graph| {
                            graph.revision == import.revision
                                && graph.bindings.contains_key(&import.slot)
                        });
                        if !direct {
                            target.workers.direct.remove(&self.id(module, site));
                        }
                    }
                    if module.is_empty() {
                        target
                            .captures
                            .local_calls
                            .insert(self.id(module, site), *span);
                    }
                    (
                        self.id(module, site),
                        (self.edge(resolver, module, edge), *span),
                    )
                })
                .collect();
            target.calls.insert(self.id(module, node), outgoing);
        }
        self.link_reads(resolver, module, source, target);
        self.link_deadlines(resolver, module, source, target);
    }

    /// Imported factories retain the exact target and activation site, even
    /// when no scheduler root in the provider observes their result.
    fn link_submissions(&mut self, module: &str, source: &Graph, target: &mut Graph) {
        for (&site, name) in &source.workers.legacy {
            target
                .workers
                .legacy
                .insert(self.id(module, site), name.clone());
        }
        for (&owner, sites) in &source.workers.unknown_native {
            let linked = sites
                .iter()
                .map(|(&site, name)| (self.id(module, site), name.clone()))
                .collect();
            target
                .workers
                .unknown_native
                .insert(self.id(module, owner), linked);
        }
        for (&site, name) in &source.workers.isolated {
            target
                .workers
                .isolated
                .insert(self.id(module, site), name.clone());
        }
        for (&site, &factory) in &source.workers.blocking {
            target
                .workers
                .blocking
                .insert(self.id(module, site), self.id(module, factory));
        }
        for (&site, &(owner, span)) in &source.workers.checks {
            if module.is_empty() || source.workers.blocking.contains_key(&site) {
                let span = if module.is_empty() { span } else { None };
                target
                    .workers
                    .checks
                    .insert(self.id(module, site), (self.id(module, owner), span));
            }
        }
    }

    /// Retain operation identities even when this provider isn't an entry point.
    fn link_deadlines(
        &mut self,
        resolver: &ModuleResolver,
        module: &str,
        source: &Graph,
        target: &mut Graph,
    ) {
        for &node in &source.deadlines.bodies {
            target.deadlines.bodies.insert(self.id(module, node));
        }
        for (&node, operands) in &source.deadlines.activations {
            let edges = operands
                .iter()
                .map(|&(span, ref edge)| (span, self.edge(resolver, module, edge)))
                .collect();
            target
                .deadlines
                .activations
                .insert(self.id(module, node), edges);
        }
        for (&owner, checks) in &source.deadlines.checks {
            if !module.is_empty() {
                target.deadlines.imported.insert(self.id(module, owner));
            }
            let linked = checks
                .iter()
                .map(|(span, edge)| (*span, self.edge(resolver, module, edge)))
                .collect();
            target
                .deadlines
                .checks
                .insert(self.id(module, owner), linked);
        }
    }

    /// Reserve a fresh call identity for the zero-argument initializer, not
    /// the source node that may itself be invoked with callback arguments.
    fn link_reads(
        &mut self,
        resolver: &ModuleResolver,
        module: &str,
        source: &Graph,
        target: &mut Graph,
    ) {
        for &(owner, ref read, span) in &source.lazy.reads {
            use super::lazy::Read;
            let edge = match *read {
                Read::Local(slot) => Edge::Local(self.id(module, slot)),
                Read::Imported(Err(ref name)) => Edge::Unverified(name.clone()),
                Read::Imported(Ok(ref import)) => {
                    let provider = &import.provider;
                    match resolver
                        .effects(provider)
                        .filter(|g| g.revision == import.revision)
                    {
                        Some(graph) if graph.lazy.slots.contains(&import.slot) => {
                            self.pending.insert(provider.clone());
                            Edge::Local(self.id(provider, import.slot))
                        }
                        Some(_) => continue,
                        None => Edge::Unverified(format!("{provider}::{}", import.export)),
                    }
                }
            };
            if let Edge::Local(slot) = edge {
                target.lazy.slots.insert(slot);
            }
            let site = self.next;
            self.next = self.next.checked_add(1).expect("effect graph too large");
            target
                .calls
                .entry(self.id(module, owner))
                .or_default()
                .insert(site, (edge, span));
        }
    }
}

impl Graph {
    /// Keep formal equations intact, excluding compilation-local reachability.
    pub(in crate::type_system) fn for_export(&self) -> Self {
        let mut graph = self.clone();
        graph.scheduled.clear();
        graph
    }

    /// Diagnose only roots in this module, including shared providers once.
    /// Translate the reached body IDs back while the linker's mapping lives.
    pub(in crate::type_system::checker) fn diagnostics(
        &mut self,
        resolver: &ModuleResolver,
    ) -> Vec<super::TypeError> {
        self.scheduled.clear();
        if self.roots.is_empty()
            && self.workers.checks.is_empty()
            && self.captures.checks.is_empty()
            && self.calls.is_empty()
        {
            return Vec::new();
        }
        let (mut graph, linker) = self.link(resolver);
        let mut reached = BTreeSet::new();
        let mut errors = graph.root_diagnostics(&mut reached);
        errors.extend(graph.capture_diagnostics());
        errors.extend(graph.worker_diagnostics(&mut reached, &BTreeMap::new()));
        for (module, ids) in linker.ids {
            let names = ids
                .into_values()
                // Only module declarations are addressed by export name.
                // A reached lexical lambda can shadow an unrelated helper.
                .filter(|id| reached.contains(id) && graph.captures.module_bodies.contains(id))
                .filter_map(|id| graph.names.remove(&id))
                .collect::<BTreeSet<_>>();
            if !names.is_empty() {
                self.scheduled.insert(module, names);
            }
        }
        errors
    }

    /// Link reachable providers and retain the original identities of relocated sites.
    fn link(&self, resolver: &ModuleResolver) -> (Self, Linker) {
        let mut linker = Linker::default();
        let mut graph = Self::default();
        linker.include(resolver, "", self, &mut graph);
        graph
            .roots
            .extend(self.roots.iter().map(|&node| linker.id("", node)));
        let mut seen = BTreeSet::new();
        while let Some(module) = linker.pending.pop_first() {
            if seen.insert(module.clone()) {
                if let Some(provider) = resolver.effects(&module) {
                    linker.include(resolver, &module, provider, &mut graph);
                }
            }
        }
        graph.detach_blocking();
        (graph, linker)
    }
}

impl TypeChecker {
    /// Recheck worker proofs against the native artifact's import replacements.
    /// An import name is meaningful only in the module that invokes it.
    pub(crate) fn native_worker_double_diagnostics(
        &self,
        is_doubled: impl Fn(&str, &str) -> bool,
    ) -> Vec<TypeError> {
        let source = &self.context.output;
        if source.workers.checks.is_empty() {
            return Vec::new();
        }
        let (graph, linker) = source.link(&self.module_resolver);
        let mut doubled = BTreeMap::new();
        for (module, ids) in linker.ids {
            let module = if module.is_empty() {
                &self.current_module_path
            } else {
                &module
            };
            for site in ids.into_values() {
                if let Some(binding) = graph
                    .workers
                    .direct
                    .get(&site)
                    .and_then(Option::as_deref)
                    .filter(|binding| is_doubled(module, binding))
                {
                    doubled.insert(site, binding);
                }
            }
        }
        graph.worker_diagnostics(&mut BTreeSet::new(), &doubled)
    }
}
