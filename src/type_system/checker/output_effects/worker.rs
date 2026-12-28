//! A synchronous function may run on a worker only when every read is local
//! and every invocation resolves to another certified body or native leaf.
//! Missing evidence (including indirect calls) is not evidence of purity.
use super::super::operation_flow::Body;
use super::{AstNode, BTreeMap, BTreeSet, Edge, Expr, Graph, Span, TypeError};
use crate::ast::{BorrowKind, LambdaBody, Parameter, Stmt, StringPart, UnaryOp};

/// Source sites are relocated alongside ordinary effect edges at link time.
#[derive(Clone, Debug, Default)]
pub(super) struct Workers {
    /// Structurally closed bodies and all calls that still require proof.
    pub(super) bodies: BTreeMap<usize, BTreeSet<usize>>,
    /// Direct calls only; a nonlocal call retains its binding name in the caller.
    pub(super) direct: BTreeMap<usize, Option<String>>,
    /// Resolved standard calls with domain-local implementations.
    pub(super) leaves: BTreeSet<usize>,
    /// Legacy bindings with isolated storage but no trusted stop contract.
    pub(super) legacy: BTreeMap<usize, String>,
    /// Inner target site to outer factory site. Arguments remain scheduler calls.
    pub(super) blocking: BTreeMap<usize, usize>,
    /// After linking, submissions are no longer synchronous scheduler edges.
    targets: BTreeMap<usize, Edge>,
    /// Linked witness indexed by the cold factory, not the worker's callee.
    pub(super) uninterruptible: BTreeMap<usize, Vec<String>>,
    /// Submission site to caller body and (for local checks only) diagnostic span.
    pub(super) checks: BTreeMap<usize, (usize, Option<Span>)>,
}

impl Workers {
    /// Called only after ruling out user bindings and provider aliases.
    pub(super) fn native(&mut self, site: usize, export: &str) -> bool {
        if export == "sleep_ms_sync" {
            self.legacy.insert(site, export.to_owned());
        }
        if matches!(
            export,
            "string_to_int64" | "bytes_count" | "share_bytes" | "yield_now"
        ) {
            self.leaves.insert(site);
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
            if let Some(path) = self.stop_witness(target) {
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
                let mut path = vec![leaf.clone()];
                let mut current = caller;
                while let Some(body) = current {
                    path.push(self.witness_name(body));
                    current = parents.get(&body).copied().flatten();
                }
                path.reverse();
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

    /// Visit every outgoing edge once per body, including recursive cycles.
    /// Only publish reached helpers for safe-point lowering after success.
    fn worker_closure(
        &self,
        caller: usize,
        root: usize,
        doubled: &BTreeMap<usize, &str>,
    ) -> Result<BTreeSet<usize>, String> {
        let unverified = |owner| {
            format!(
                "cannot verify worker isolation in {}; use a closed synchronous function with owned inputs and worker-safe calls",
                self.witness_name(owner)
            )
        };
        let mut reached = BTreeSet::new();
        let mut pending = vec![(caller, root)];
        while let Some((owner, site)) = pending.pop() {
            if let Some(name) = doubled.get(&site) {
                return Err(format!(
                    "cannot verify worker isolation in {}: import `{name}` is doubled in this native test artifact",
                    self.witness_name(owner)
                ));
            }
            if !self.workers.direct.contains_key(&site) {
                return Err(unverified(owner));
            }
            let call = self
                .workers
                .targets
                .get(&site)
                .or_else(|| self.calls.get(&owner)?.get(&site).map(|(edge, _)| edge));
            if call.is_none()
                && (self.workers.leaves.contains(&site)
                    || (self.workers.blocking.contains_key(&root)
                        && self.workers.legacy.contains_key(&site)))
            {
                continue;
            }
            let Some(Edge::Local(target)) = call else {
                return Err(unverified(owner));
            };
            if reached.insert(*target) {
                let sites = self
                    .workers
                    .bodies
                    .get(target)
                    .ok_or_else(|| unverified(*target))?;
                pending.extend(sites.iter().map(|child| (*target, *child)));
            }
        }
        Ok(reached)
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
                        errors.push(super::super::async_effects::invalid(span, &message));
                    }
                }
            }
        }
        errors
    }
}
