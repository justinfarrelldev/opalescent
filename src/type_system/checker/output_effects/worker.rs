//! A synchronous function may run on a worker only when every read is local
//! and every invocation resolves to another certified body or native leaf.
//! Missing evidence (including indirect calls) is not evidence of purity.
use super::super::operation_flow::Body;
use super::alloc::collections::btree_map::Entry;
use super::{
    AstNode, BTreeMap, BTreeSet, Edge, Environment, Expr, Graph, Invocation, Span, TypeError,
    VecDeque,
};
use crate::ast::{BorrowKind, LambdaBody, Parameter, Stmt, StringPart, UnaryOp};

/// Source sites are relocated alongside ordinary effect edges at link time.
#[derive(Clone, Debug, Default)]
pub(super) struct Workers {
    /// Structurally closed bodies and all calls that still require proof.
    pub(super) bodies: BTreeMap<usize, BTreeSet<usize>>,
    /// Defer lowering is certified for process bodies, not in-process workers.
    pub(super) process_cleanup: BTreeSet<usize>,
    /// Direct calls only; a nonlocal call retains its binding name in the caller.
    pub(super) direct: BTreeMap<usize, Option<String>>,
    /// Resolved standard calls with domain-local implementations.
    pub(super) leaves: BTreeSet<usize>,
    /// Legacy bindings with isolated storage but no trusted stop contract.
    pub(super) legacy: BTreeMap<usize, String>,
    /// Inner target site to outer factory site. Arguments remain scheduler calls.
    pub(super) blocking: BTreeMap<usize, usize>,
    /// The isolated target sites (a subset of detached submissions) and their source names.
    pub(super) isolated: BTreeMap<usize, String>,
    /// Native calls without a trusted no-spawn contract, indexed by caller and site.
    pub(super) unknown_native: BTreeMap<usize, BTreeMap<usize, String>>,
    /// A nested process boundary, indexed by the body that constructs it.
    launches: BTreeMap<usize, String>,
    /// After linking, submissions are no longer synchronous scheduler edges.
    targets: BTreeMap<usize, Edge>,
    /// Linked witness indexed by the cold factory, not the worker's callee.
    pub(super) uninterruptible: BTreeMap<usize, Vec<String>>,
    /// Submission site to caller body and (for local checks only) diagnostic span.
    pub(super) checks: BTreeMap<usize, (usize, Option<Span>)>,
}

impl Edge {
    /// Remember the resolved native value without inventing a scheduler effect.
    pub(super) fn native_value(export: &str) -> Self {
        if super::blocking(export).is_some() {
            Self::Sink(export.to_owned())
        } else {
            Self::Native(export.to_owned())
        }
    }
}

impl Workers {
    /// Native leaves with both a closed worker ABI and a no-spawn contract.
    fn trusted_leaf(export: &str) -> bool {
        matches!(
            export,
            "string_to_int64" | "bytes_count" | "share_bytes" | "yield_now"
        )
    }

    /// Called only after ruling out user bindings and provider aliases.
    pub(super) fn native(&mut self, owner: usize, site: usize, export: &str) -> bool {
        // These native implementations are trusted not to spawn, regardless
        // of whether each one has a cooperative cancellation contract.
        if export == "sleep_ms_sync" {
            self.legacy.insert(site, export.to_owned());
        } else if Self::trusted_leaf(export) {
            self.leaves.insert(site);
        } else {
            self.unknown_native
                .entry(owner)
                .or_default()
                .insert(site, export.to_owned());
        }
        self.blocking.contains_key(&site)
    }
}

/// Lexical scopes are restored even for an empty nested block. A binding
/// is unavailable in its own initializer, which might read a module value.
#[derive(Default)]
struct Closed {
    /// Parameters and locals in declaration order.
    locals: Vec<String>,
    /// Calls must be proved separately against resolved identities.
    calls: BTreeSet<usize>,
    /// Includes a deferred call whose operands and target must be closed too.
    deferred: bool,
}

impl Closed {
    /// Only forms whose complete effects are enumerated here can dispatch.
    fn expression(&mut self, expr: &Expr) -> bool {
        match expr {
            Expr::Literal { .. } => true,
            Expr::Identifier { name, .. } => self.locals.contains(name),
            Expr::Binary { left, right, .. } => self.expression(left) && self.expression(right),
            Expr::Parenthesized { expr, .. }
            | Expr::Propagate {
                call: expr,
                cause: None,
                ..
            }
            | Expr::Unary {
                operator: UnaryOp::Negate | UnaryOp::Not | UnaryOp::Await,
                operand: expr,
                ..
            } => self.expression(expr),
            Expr::Propagate {
                call,
                cause: Some(cause),
                ..
            } => self.expression(cause) && self.expression(call),
            Expr::StringInterpolation { parts, .. } => parts.iter().all(|part| match part {
                StringPart::Literal(_) => true,
                StringPart::Expression(value) => self.expression(value),
            }),
            Expr::Call { callee, args, .. } => {
                let callee = callee.direct_callee();
                let Expr::Identifier { name, .. } = callee else {
                    return false;
                };
                self.calls.insert(callee.node_id().0);
                !self.locals.contains(name) && args.iter().all(|arg| self.expression(arg))
            }
            _ => false,
        }
    }

    /// Never promote a loop-local declaration to the containing function.
    fn block(&mut self, statements: &[Stmt]) -> bool {
        let depth = self.locals.len();
        let closed = statements.iter().all(|stmt| self.statement(stmt));
        self.locals.truncate(depth);
        closed
    }

    /// Assignments may affect only an already initialized local slot.
    fn statement(&mut self, stmt: &Stmt) -> bool {
        match stmt {
            Stmt::Let {
                binding,
                initializer: Some(value),
                ..
            } => {
                let closed = self.expression(value);
                self.locals.push(binding.name.clone());
                closed
            }
            Stmt::Assignment { target, value, .. } => {
                matches!(target, Expr::Identifier { name, .. } if self.locals.contains(name))
                    && self.expression(value)
            }
            Stmt::Expression { expr, .. } => self.expression(expr),
            Stmt::Defer { expr, .. } => {
                self.deferred = true;
                self.expression(expr)
            }
            Stmt::Block { statements, .. } => self.block(statements),
            Stmt::If {
                condition,
                then_branch,
                else_branch,
                ..
            } => {
                self.expression(condition)
                    && self.block(core::slice::from_ref(then_branch.as_ref()))
                    && else_branch
                        .as_deref()
                        .is_none_or(|branch| self.block(core::slice::from_ref(branch)))
            }
            Stmt::While {
                condition, body, ..
            } => self.expression(condition) && self.statement(body),
            Stmt::Return { values, .. } => values.iter().all(|value| self.expression(&value.value)),
            _ => false,
        }
    }
}

/// Render the execution witness at the submission, not in an imported source.
fn process_error(path: &[String], reason: &str) -> String {
    format!(
        "cannot verify worker isolation: {}; {reason}",
        path.join(" -> ")
    )
}

/// A managed global must be made an explicit owned input on the caller domain.
fn parent_state_error(path: &[String]) -> String {
    process_error(
        path,
        "reads parent state; pass a closed immutable value instead",
    )
}

impl Graph {
    /// The thunk resolves a declaration, not a lexical function slot. A
    /// module lambda also has an alias equation, but only its declaration
    /// binding points directly to the corresponding module body.
    pub(in crate::type_system::checker) fn worker_target(
        &self,
        symbol: &crate::type_system::symbol_table::SymbolInfo,
    ) -> bool {
        let slot = symbol.source_location.start.offset;
        if symbol.is_mutable {
            return false;
        }
        if let Some(node) = self.bindings.get(&slot) {
            return self.captures.module_bodies.contains(node)
                && self.names.get(node) == Some(&symbol.name);
        }
        // Imported declarations can themselves be public `let` functions.
        // Their provider identity is checked by worker_closure after linking.
        !self.aliases.contains_key(&slot) && !self.lazy.slots.contains(&slot)
    }

    /// An immutable module declaration cannot change on a loop backedge.
    /// Its symbolic alias may nevertheless be wrapped in a loop header by
    /// another callback. Preserve the actual callee for this direct call.
    pub(super) fn record_direct_target(
        &mut self,
        symbol: &crate::type_system::symbol_table::SymbolInfo,
        owner: usize,
        site: usize,
        span: Span,
    ) -> bool {
        if !self.worker_target(symbol) {
            return false;
        }
        let target = self
            .bindings
            .get(&symbol.source_location.start.offset)
            .copied();
        self.workers
            .direct
            .insert(site, target.is_none().then(|| symbol.name.clone()));
        let Some(target) = target else {
            return false;
        };
        self.calls
            .entry(owner)
            .or_default()
            .insert(site, (Edge::Local(target), span));
        true
    }

    /// Record the caller separately from the target: arguments execute on
    /// the caller, so their effects are not worker dependencies.
    pub(in crate::type_system::checker) fn worker_call(
        &mut self,
        owner: usize,
        site: usize,
        span: Span,
    ) {
        self.workers.checks.insert(site, (owner, Some(span)));
    }

    /// Only top-level functions have a capture-free calling convention.
    pub(in crate::type_system::checker) fn worker_body(
        &mut self,
        owner: usize,
        parameters: &[Parameter],
        body: Body<'_>,
    ) {
        if !self.captures.module_bodies.contains(&owner)
            || parameters
                .iter()
                .any(|p| p.borrow_kind != BorrowKind::Owned)
        {
            return;
        }
        let mut proof = Closed::default();
        proof
            .locals
            .extend(parameters.iter().map(|p| p.name.clone()));
        let closed = match body {
            Body::Statement(stmt) => proof.statement(stmt),
            Body::Lambda(LambdaBody::Block(statements), _) => proof.block(statements),
            Body::Lambda(LambdaBody::Expression(value), _) => proof.expression(value),
        };
        if closed {
            self.workers.bodies.insert(owner, proof.calls);
            if proof.deferred {
                self.workers.process_cleanup.insert(owner);
            }
        }
    }

    /// Mark only the selected function. Do not exempt its operand expressions.
    pub(in crate::type_system::checker) fn blocking_submission(
        &mut self,
        target: &Expr,
        consumer: &Expr,
    ) {
        self.workers.blocking.insert(
            target.direct_callee().node_id().0,
            consumer.direct_callee().node_id().0,
        );
    }

    /// Keep process creation separate from an in-process blocking submission.
    pub(in crate::type_system::checker) fn isolated_submission(
        &mut self,
        target: &Expr,
        operand: &Expr,
    ) {
        self.blocking_submission(target, operand);
        if let Expr::Identifier { name, .. } = target {
            self.workers
                .isolated
                .insert(target.node_id().0, name.clone());
        }
    }

    /// Isolate execution edges after provider resolution. Preserve each stop
    /// witness on the factory so deadlines follow returned operations, not
    /// the act of constructing (or discarding) a cold submission.
    pub(super) fn detach_blocking(&mut self) {
        for (&target, &factory) in &self.workers.blocking {
            let Some(&(owner, _)) = self.workers.checks.get(&target) else {
                continue;
            };
            if let Some((edge, _)) = self
                .calls
                .get_mut(&owner)
                .and_then(|calls| calls.remove(&target))
            {
                self.workers.targets.insert(target, edge);
            }
            if let Some(name) = self.workers.isolated.get(&target) {
                self.workers
                    .launches
                    .entry(owner)
                    .or_insert_with(|| name.clone());
            } else if let Some(path) = self.stop_witness(target) {
                self.workers.uninterruptible.insert(factory, path);
            }
        }
    }

    /// Worker proof separately rejects indirect calls. Walk the same direct
    /// graph here, retaining just one predecessor per reachable function.
    fn stop_witness(&self, root: usize) -> Option<Vec<String>> {
        let mut pending = vec![(root, None)];
        let mut parents = BTreeMap::new();
        while let Some((site, caller)) = pending.pop() {
            if let Some(leaf) = self.workers.legacy.get(&site) {
                let mut path = self.worker_path(caller, &parents);
                path.push(leaf.clone());
                return Some(path);
            }
            let edge = self
                .workers
                .targets
                .get(&site)
                .or_else(|| self.calls.get(&caller?)?.get(&site).map(|(edge, _)| edge));
            if let Some(&Edge::Local(body)) = edge {
                if parents.contains_key(&body) {
                    continue;
                }
                parents.insert(body, caller);
                if let Some(sites) = self.workers.bodies.get(&body) {
                    pending.extend(sites.iter().map(|&child| (child, Some(body))));
                }
            }
        }
        None
    }

    /// Reconstruct just the witnessed route, without copying paths on success.
    fn worker_path(
        &self,
        mut body: Option<usize>,
        parents: &BTreeMap<usize, Option<usize>>,
    ) -> Vec<String> {
        let mut path = Vec::new();
        while let Some(node) = body {
            path.push(self.witness_name(node));
            body = parents.get(&node).copied().flatten();
        }
        path.reverse();
        path
    }

    /// Detachment changes scheduling, not what the worker executes.
    fn worker_edge(&self, owner: usize, site: usize) -> Option<&Edge> {
        self.workers
            .targets
            .get(&site)
            .or_else(|| self.calls.get(&owner)?.get(&site).map(|(edge, _)| edge))
    }

    /// A linked accessor edge proves a read of parent-owned state.
    fn parent_state(&self, owner: usize) -> Option<String> {
        self.calls
            .get(&owner)?
            .values()
            .find_map(|(edge, _)| match *edge {
                Edge::Local(slot) if self.lazy.slots.contains(&slot) => {
                    Some(self.witness_name(slot))
                }
                _ => None,
            })
    }

    /// A witnessed path may cross callbacks the closed-worker proof rejects.
    /// Use the linked bindings for diagnostics only; this cannot admit a body.
    fn process_witness(&self, owner: usize, root: usize) -> Option<String> {
        let mut root_context = Environment::default();
        let entry = self.worker_edge(owner, root).cloned().or_else(|| {
            self.workers
                .unknown_native
                .get(&owner)?
                .get(&root)
                .cloned()
                .map(Edge::Unverified)
        })?;
        // The supervisor runs the selected entry to completion. Ordinary
        // async calls below it remain cold until their activation is reached.
        let activation = match entry {
            Edge::Local(body) if self.deadlines.bodies.contains(&body) => Edge::Activated(body),
            other => other,
        };
        let mut queue = VecDeque::from([Invocation {
            target: activation,
            arguments: root_context.actuals(self, root),
            captured: root_context,
            path: Vec::new(),
        }]);
        let mut seen = BTreeSet::new();
        while let Some(call) = queue.pop_front() {
            let Invocation {
                target,
                arguments,
                mut captured,
                mut path,
            } = call;
            let Some(resolved) = target.resolve(self, &captured.slots) else {
                continue;
            };
            if !seen.insert((resolved.clone(), arguments.clone(), captured.clone())) {
                continue;
            }
            match resolved {
                Edge::Frozen(id) => {
                    queue.push_back(Invocation {
                        target: captured.restore(id),
                        arguments,
                        captured,
                        path,
                    });
                }
                Edge::Local(body) if self.deadlines.bodies.contains(&body) => {}
                Edge::Local(body) | Edge::Activated(body) => {
                    path.push(self.witness_name(body));
                    if let Some(name) = self.workers.launches.get(&body) {
                        path.push(format!("isolated {name}"));
                        return Some(process_error(
                            &path,
                            "nested isolation is not supported; launch the child from the parent instead",
                        ));
                    }
                    if let Some(name) = self.parent_state(body) {
                        path.push(name);
                        return Some(parent_state_error(&path));
                    }
                    self.bind_formals(body, &arguments, &mut captured.slots);
                    self.process_calls(body, &captured, &path, &mut queue);
                }
                Edge::Alternatives(options) => {
                    queue.extend(options.into_iter().map(|option| Invocation {
                        target: option,
                        arguments: arguments.clone(),
                        captured: captured.clone(),
                        path: path.clone(),
                    }));
                }
                Edge::ResultOf(factory, site, output) => {
                    queue.extend(
                        self.project(*factory, Some((site, output)), captured, path)
                            .into_iter()
                            .map(|mut projected| {
                                projected.arguments.clone_from(&arguments);
                                projected
                            }),
                    );
                }
                Edge::Native(name) if Workers::trusted_leaf(&name) => {}
                // Blocking is a scheduler property, not a no-spawn certificate.
                Edge::Sink(name) if name == "sleep_ms_sync" => {}
                Edge::Unverified(name) | Edge::Native(name) | Edge::Sink(name) => {
                    path.push(name);
                    return Some(process_error(
                        &path,
                        "dependency has no verified no-spawn contract; use checked Opalescent code or a trusted native adapter",
                    ));
                }
                _ => {}
            }
        }
        None
    }

    /// Follow invoked callbacks using the actual arguments captured in their caller.
    fn process_calls(
        &self,
        body: usize,
        environment: &Environment,
        path: &[String],
        queue: &mut VecDeque<Invocation>,
    ) {
        queue.extend(
            self.activations(body, environment, path)
                .into_iter()
                .map(|(call, _)| call),
        );
        for (&site, (target, _)) in self.calls.get(&body).into_iter().flatten() {
            let mut captured = environment.clone();
            queue.push_back(Invocation {
                target: target.clone(),
                arguments: captured.actuals(self, site),
                captured,
                path: path.to_vec(),
            });
        }
        for name in self
            .workers
            .unknown_native
            .get(&body)
            .into_iter()
            .flat_map(BTreeMap::values)
        {
            queue.push_back(Invocation {
                target: Edge::Unverified(name.clone()),
                arguments: BTreeMap::new(),
                captured: environment.clone(),
                path: path.to_vec(),
            });
        }
    }

    /// Visit every outgoing edge once per body, including recursive cycles.
    /// Only publish reached helpers for safe-point lowering after success.
    fn worker_closure(
        &self,
        caller: usize,
        root: usize,
        doubled: &BTreeMap<usize, &str>,
    ) -> Result<BTreeSet<usize>, String> {
        let unverified = |body, parents: &BTreeMap<_, _>| {
            let path = self.worker_path(Some(body), parents).join(" -> ");
            format!(
                "cannot verify worker isolation in {path}; use a closed synchronous function with owned inputs and worker-safe calls"
            )
        };
        let mut parents = BTreeMap::new();
        let mut pending = vec![(caller, root)];
        while let Some((owner, site)) = pending.pop() {
            if let Some(name) = doubled.get(&site) {
                return Err(format!(
                    "cannot verify worker isolation in {}: import `{name}` is doubled in this native test artifact",
                    self.witness_name(owner)
                ));
            }
            if !self.workers.direct.contains_key(&site) {
                return Err(unverified(owner, &parents));
            }
            let call = self.worker_edge(owner, site);
            if call.is_none()
                && (self.workers.leaves.contains(&site)
                    || (self.workers.blocking.contains_key(&root)
                        && self.workers.legacy.contains_key(&site)))
            {
                continue;
            }
            let Some(Edge::Local(target)) = call else {
                return Err(unverified(owner, &parents));
            };
            if let Entry::Vacant(entry) = parents.entry(*target) {
                entry.insert((site != root).then_some(owner));
                if self.workers.process_cleanup.contains(target)
                    && !self.workers.isolated.contains_key(&root)
                {
                    return Err(unverified(*target, &parents));
                }
                let sites = self.workers.bodies.get(target).ok_or_else(|| {
                    let Some(state) = self.parent_state(*target) else {
                        return unverified(*target, &parents);
                    };
                    let mut path = self.worker_path(Some(*target), &parents);
                    path.push(state);
                    parent_state_error(&path)
                })?;
                pending.extend(sites.iter().map(|child| (*target, *child)));
            }
        }
        Ok(parents.into_keys().collect())
    }

    /// Imported blocking submissions contribute reachability but not local diagnostics.
    pub(super) fn worker_diagnostics(
        &self,
        reached: &mut BTreeSet<usize>,
        doubled: &BTreeMap<usize, &str>,
    ) -> Vec<TypeError> {
        let mut errors = Vec::new();
        for (&site, &(owner, span)) in &self.workers.checks {
            match self.worker_closure(owner, site, doubled) {
                Ok(helpers) => reached.extend(helpers),
                Err(message) => {
                    if let Some(span) = span {
                        let message = if self.workers.isolated.contains_key(&site) {
                            self.process_witness(owner, site).unwrap_or(message)
                        } else {
                            message
                        };
                        errors.push(super::super::async_effects::invalid(span, &message));
                    }
                }
            }
        }
        errors
    }
}
