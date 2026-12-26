//! Binding facts at control-flow edges. A successor can never recover the
//! original outgoing state from the last statement visited by the checker.
use super::super::operation_flow::AMBIGUOUS;
use super::{BTreeMap, BTreeSet, Edge, Graph, Output, TypeChecker};
use crate::ast::{Expr, Stmt};
use crate::type_system::{async_types, types::CoreType};

/// Preserve lexical identity, ordered labels and exclusive listener claims
/// on the same control edges. An exiting arm contributes no future readers.
#[derive(Clone, Debug)]
pub(in crate::type_system::checker) struct State {
    /// Possible call targets at this edge.
    aliases: BTreeMap<usize, Edge>,
    /// Known or ambiguous label orders.
    labels: BTreeMap<usize, Vec<String>>,
    /// Listeners which may already have handed off their accept stream.
    exclusive: BTreeMap<usize, usize>,
}

/// A later assignment cannot change the producer used by an earlier await.
#[derive(Clone)]
pub(in crate::type_system::checker) struct LabelRead {
    /// Lexical origin for direct operations without a symbolic alias.
    slot: usize,
    /// Diagnostic location of the observation.
    span: crate::token::Span,
    /// Callable source before any subsequent assignment or writeback.
    source: Option<Edge>,
}

impl Graph {
    /// Only a direct operation without a callable edge needs slot fallback.
    pub(in crate::type_system::checker) fn label_read(
        &self,
        slot: usize,
        span: crate::token::Span,
    ) -> LabelRead {
        LabelRead {
            slot,
            span,
            source: self.aliases.get(&slot).cloned(),
        }
    }

    /// A break snapshot predates the fixed point. Follow only the symbolic
    /// headers it actually read; a definite replacement has its own source.
    fn ambiguous_header(&self, edge: &Edge, site: usize, ambiguous: &BTreeSet<usize>) -> bool {
        let mut pending = vec![edge];
        let mut seen = BTreeSet::new();
        let mut projections = BTreeSet::new();
        while let Some(next) = pending.pop() {
            match *next {
                Edge::Header(header, slot) if seen.insert((header, slot)) => {
                    if header == site && ambiguous.contains(&slot) {
                        return true;
                    }
                    pending.extend(self.backedges.get(&(header, slot)));
                }
                Edge::ResultOf(ref factory, call, Output::Writeback(index)) => {
                    if !projections.insert((call, index)) {
                        continue;
                    }
                    if let Some(args) = self.arguments.get(&call) {
                        if let Some(sources) = self.writeback_sources(factory, index) {
                            pending.extend(sources.iter().filter_map(|i| args.get(i)));
                        } else {
                            pending.extend(args.values());
                        }
                    }
                }
                Edge::Alternatives(ref options) => pending.extend(options),
                _ => {}
            }
        }
        false
    }
}

impl TypeChecker {
    /// Collections retain the effect of reading a callable element, not the
    /// effect of constructing the collection or merely passing it around.
    pub(in crate::type_system::checker) fn carries_callable(ty: &CoreType) -> bool {
        match *ty {
            CoreType::Function { .. } | CoreType::Variable(_) => true,
            CoreType::Array(ref element) => Self::carries_callable(element),
            CoreType::Generic {
                ref name,
                ref type_args,
            } if matches!(name.as_str(), "Pair" | "Weak") => {
                type_args.iter().any(Self::carries_callable)
            }
            _ => async_types::linear(ty),
        }
    }

    /// Abrupt transfers still contribute their own calls and loop jumps, but
    /// their assignments cannot reach a subsequent normal use.
    pub(crate) fn branch_exits(stmt: &Stmt) -> bool {
        match *stmt {
            Stmt::Return { .. }
            | Stmt::Continue { .. }
            | Stmt::Break { .. }
            | Stmt::PropagateGuardError { .. } => true,
            Stmt::Block { ref statements, .. } => statements.iter().any(Self::branch_exits),
            Stmt::Using { ref body, .. } => Self::branch_exits(body),
            Stmt::If {
                ref then_branch,
                ref else_branch,
                ..
            } => {
                Self::branch_exits(then_branch)
                    && else_branch.as_deref().is_some_and(Self::branch_exits)
            }
            _ => false,
        }
    }

    /// The left operand has already run. Only the evaluated path can
    /// observe mutable-reference writebacks from the right operand.
    pub(in crate::type_system::checker) fn check_optional_operand(
        &mut self,
        right: &crate::ast::Expr,
    ) -> Result<CoreType, super::TypeError> {
        let skipped = self.binding_state();
        let evaluated = self.within_new_scope(|checker| checker.type_check_expr(right));
        self.join_bindings(skipped);
        evaluated
    }

    /// At a guard the saved edge is success. At an if it is the then arm.
    pub(in crate::type_system::checker) fn merge_continuing_bindings(
        &mut self,
        saved: State,
        saved_exits: bool,
        current_exits: bool,
    ) {
        if current_exits {
            self.swap_bindings(saved);
        } else if !saved_exits {
            self.join_bindings(saved);
        }
    }

    /// Snapshot for a conditional's untaken edge or an abrupt loop exit.
    pub(in crate::type_system::checker) fn binding_state(&self) -> State {
        State {
            aliases: self.context.output.aliases.clone(),
            labels: self.context.operations.labels.clone(),
            exclusive: self.context.operations.sockets.exclusive.clone(),
        }
    }

    /// Expression `if` and nested statement-shaped `else if` nodes select
    /// from the same frozen leaf results, never from exiting arms.
    pub(super) fn conditional_argument(&self, taken: &Stmt, other: Option<&Stmt>) -> Edge {
        Edge::alternatives(
            core::iter::once(taken)
                .chain(other)
                .filter(|arm| !Self::branch_exits(arm))
                .filter_map(|arm| self.branch_argument(arm)),
        )
    }

    /// Ignore trailing comments when selecting the arm's final value.
    pub(super) fn branch_argument(&self, arm: &Stmt) -> Option<Edge> {
        match arm {
            Stmt::Expression { expr, .. } => self.output_argument(expr),
            Stmt::Block { statements, .. } => self.branch_argument(
                statements
                    .iter()
                    .rfind(|item| !matches!(item, Stmt::Comment { .. }))?,
            ),
            Stmt::If {
                then_branch,
                else_branch,
                ..
            } => Some(self.conditional_argument(then_branch, else_branch.as_deref())),
            _ => None,
        }
    }

    /// Both the expression and its named binding publish the same value.
    /// A statement guard instead exits on failure and binds only success.
    pub(super) fn guard_argument(&self, subject: &Expr, fallback: Option<&Stmt>) -> Edge {
        Edge::alternatives(
            self.output_argument(subject)
                .into_iter()
                .chain(fallback.and_then(|arm| self.branch_argument(arm))),
        )
    }

    /// Publish only after the fallback has finished reading the old name.
    pub(in crate::type_system::checker) fn record_guard_binding(
        &mut self,
        span: crate::token::Span,
        subject: &Expr,
        fallback: Option<&Stmt>,
        ty: &CoreType,
    ) {
        self.record_projected_binding(span, subject, None, ty);
        if fallback.is_some() && Self::carries_callable(ty) {
            let edge = self.guard_argument(subject, fallback);
            self.context.output.aliases.insert(span.start.offset, edge);
        }
    }

    /// Check the alternate path starting at the same predecessor.
    pub(in crate::type_system::checker) fn swap_bindings(&mut self, incoming: State) -> State {
        State {
            aliases: core::mem::replace(&mut self.context.output.aliases, incoming.aliases),
            labels: core::mem::replace(&mut self.context.operations.labels, incoming.labels),
            exclusive: core::mem::replace(
                &mut self.context.operations.sockets.exclusive,
                incoming.exclusive,
            ),
        }
    }

    /// Only slots present on both paths are visible to their common successor.
    pub(in crate::type_system::checker) fn join_bindings(&mut self, incoming: State) {
        // Unlike a known label, a possible claim on either edge is enough
        // to rule out another reader at the common successor.
        self.context
            .operations
            .sockets
            .exclusive
            .extend(incoming.exclusive);
        self.context.operations.join_labels(&incoming.labels);
        for (id, other) in incoming.aliases {
            if let Some(edge) = self.context.output.aliases.get_mut(&id) {
                if *edge != other {
                    *edge = Edge::alternatives([edge.clone(), other]);
                }
            }
        }
    }

    /// Jump edges belong to the innermost loop, independent of nesting depth.
    pub(in crate::type_system::checker) fn note_jump(&mut self, exits: bool) {
        self.context
            .output
            .jumps
            .push((exits, self.binding_state()));
    }

    /// Mark a suffix rather than cloning the enclosing loop stack.
    pub(in crate::type_system::checker) fn first_jump(&self) -> usize {
        self.context.output.jumps.len()
    }

    /// Nested loops check their own jumps normally, but a dead statement
    /// cannot publish a break or continue to its enclosing loop.
    pub(in crate::type_system::checker) fn discard_dead_jumps(
        &mut self,
        first: usize,
        break_seen: bool,
    ) {
        self.context.output.jumps.truncate(first);
        self.context.operations.break_seen = break_seen;
    }

    /// Seed from conflicting orders, then follow only definitions that
    /// reached a backedge. An overwritten store cannot affect the next trip.
    pub(in crate::type_system::checker) fn close_header_labels(
        &mut self,
        site: usize,
        breaks: &mut [State],
        first_read: usize,
    ) -> Option<crate::token::Span> {
        let ambiguous: BTreeSet<_> = self
            .context
            .operations
            .labels
            .iter()
            .filter_map(|(&slot, names)| {
                names
                    .first()
                    .is_some_and(|name| name == AMBIGUOUS)
                    .then_some(slot)
            })
            .collect();
        if ambiguous.is_empty() {
            return None;
        }
        let graph = &self.context.output;
        let resolve = |labels: &mut BTreeMap<usize, Vec<String>>,
                       aliases: &BTreeMap<usize, Edge>| {
            for (slot, names) in labels {
                if aliases
                    .get(slot)
                    .is_some_and(|edge| graph.ambiguous_header(edge, site, &ambiguous))
                {
                    *names = vec![AMBIGUOUS.to_owned()];
                }
            }
        };
        resolve(&mut self.context.operations.labels, &graph.aliases);
        for state in breaks {
            resolve(&mut state.labels, &state.aliases);
        }
        self.context
            .operations
            .label_reads
            .iter()
            .skip(first_read)
            .find_map(|read| {
                let direct = Edge::Header(site, read.slot);
                let source = read.source.as_ref().unwrap_or(&direct);
                graph
                    .ambiguous_header(source, site, &ambiguous)
                    .then_some(read.span)
            })
    }

    /// Only a collection loop has an implicit zero-trip header exit.
    /// Otherwise use the explicit break and post-condition snapshots.
    pub(in crate::type_system::checker) fn merge_loop_exits(
        &mut self,
        breaks: Vec<State>,
        explicit_exits_only: bool,
    ) {
        let mut exits = breaks.into_iter();
        if explicit_exits_only {
            if let Some(first) = exits.next() {
                // A later trip may reach this break or condition-false edge
                // after any fallthrough or continue. Unlike symbolic aliases,
                // stream claims are monotone and have no header placeholder.
                let backedge = self.swap_bindings(first);
                self.context
                    .operations
                    .sockets
                    .exclusive
                    .extend(backedge.exclusive);
            }
        }
        for edge in exits {
            self.join_bindings(edge);
        }
    }

    /// Continue edges contribute to the next header; break edges only to the
    /// post-loop state. A break cannot invalidate a prior read inside the loop.
    pub(in crate::type_system::checker) fn close_jumps(&mut self, first: usize) -> Vec<State> {
        let mut breaks = Vec::new();
        for (exits, state) in self.context.output.jumps.split_off(first) {
            if exits {
                breaks.push(state);
            } else {
                self.join_bindings(state);
            }
        }
        breaks
    }
}
