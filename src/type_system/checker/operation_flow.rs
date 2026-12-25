//! Single-use operations are not ordinary RC shares. Record resolved ownership
//! identities during typing, then walk the executable edges once. In particular,
//! speculative type queries and repeated inference must never count as moves.
#![expect(
    clippy::pattern_type_mismatch,
    reason = "visit borrowed expression trees without copying nodes"
)]
extern crate alloc;
use super::{TypeError, async_effects::invalid};
use crate::ast::{AstNode, BinaryOp, Expr, LambdaBody, Stmt, StringPart, UnaryOp};
use crate::token::Span;
use crate::type_system::async_types::{self, Settlement};
use alloc::{
    collections::{BTreeMap, BTreeSet},
    format,
    rc::Rc,
    vec::Vec,
};

/// Local to one callable: offsets index declarations, not names. The node
/// identity for a producer distinguishes a call from its callee at the same byte.
#[derive(Default, Clone)]
pub(super) struct Facts {
    /// Count possible suspension/exit points for conservative loop warnings.
    /// A nested lambda receives fresh facts and cannot excuse its creator.
    pub(super) progress_points: usize,
    /// Unlike return and suspension, break only makes its own loop finite.
    pub(super) break_seen: bool,
    /// Exact callee and observation mode of the active using acquisition.
    pub(super) acquisition: Option<super::using_cleanup::Acquisition>,
    /// Resolved group method callee to manager declaration offset.
    pub(super) requests: BTreeMap<usize, usize>,
    /// Array syntax consumed by a batch, never lowered to a copyable array.
    pub(super) batch_literals: BTreeSet<usize>,
    /// Promises transferred by the caller before the body begins.
    parameters: Slots,
    /// Producer labels by binding identity, independent of structural type and ABI.
    pub(super) labels: BTreeMap<usize, Vec<String>>,
    /// Frozen producer labels keyed by callee node, before later operands run.
    pub(super) call_labels: BTreeMap<usize, super::async_effects::Producer>,
    /// Frozen reads follow affine bindings, but only an await observes them.
    pub(super) bound_reads: BTreeMap<usize, super::output_effects::branches::LabelRead>,
    /// Ordered label reads for revalidation after resolving backedges.
    pub(super) label_reads: Vec<super::output_effects::branches::LabelRead>,
    /// Affine fields projected by labeled bindings and stream pulls.
    pub(super) destructured: BTreeMap<usize, Observation>,
    /// Checked result requirements, keyed by producer node, including moves.
    pub(super) producers: BTreeMap<usize, Observation>,
    /// Resolved identifier use offset to declaration offset.
    pub(super) uses: BTreeMap<usize, usize>,
}

/// A started right cannot be discarded, and its remaining errors depend on
/// the start policy, not the underlying function's declaration.
#[derive(Clone, Copy)]
pub(super) struct Observation {
    /// Endpoint moves are single-use but lexical retirement is an allowed exit.
    endpoint: bool,
    /// A collection or a synchronous element guard, neither of which can be awaited.
    settled: Option<Settlement>,
    /// A local observation right rather than a cold promise.
    started: bool,
    /// Whether the observer still owes checked error handling.
    fallible: bool,
}

impl Observation {
    /// Keep only diagnostic facts, not a copy of the full structural type.
    pub(super) fn of(ty: &crate::type_system::types::CoreType) -> Option<Self> {
        if async_types::channels::affine_value(ty) {
            return Some(Self {
                endpoint: true,
                settled: None,
                started: false,
                fallible: false,
            });
        }
        if let Some(kind) = async_types::settlement(ty) {
            return Some(Self::checked(kind));
        }
        let (_, errors) = async_types::outcome(ty)?;
        Some(Self {
            endpoint: false,
            settled: None,
            started: crate::type_system::async_types::is_started(ty),
            fallible: !errors.is_empty(),
        })
    }

    /// Guard obligations are independent of the size of the error union.
    const fn checked(kind: Settlement) -> Self {
        Self {
            endpoint: false,
            settled: Some(kind),
            started: false,
            fallible: false,
        }
    }

    /// Suggest a valid observation for this particular obligation.
    pub(super) fn advice(self, name: &str) -> String {
        match self.settled {
            Some(Settlement::Collection) => {
                return format!("iterate all unread outcomes in `{name}`");
            }
            Some(Settlement::Item) => return format!("use `guard {name}`"),
            None => {}
        }
        let observe = if self.fallible {
            format!("use `guard await {name}` or `propagate await {name}`")
        } else {
            format!("use `await {name}`")
        };
        if self.started {
            observe
        } else {
            format!("{observe}, transfer ownership, or explicitly discard the cold promise")
        }
    }
}

/// Each path has a set of outstanding obligations. The first consumption is
/// kept for diagnostics but its position is not part of merge equivalence.
#[derive(Clone)]
struct Obligation {
    /// Diagnostic name; identity is the binding's source offset.
    name: String,
    /// Continuing conditional edges can have different creation sites.
    origins: Origins,
    /// Checked observation mode after any start policy.
    observation: Observation,
    /// First transfer on this path, retained for double-use diagnostics.
    consumed: Option<Span>,
}

impl Obligation {
    /// Unlike promises, an unused endpoint is closed by ordinary scope cleanup.
    const fn outstanding(&self) -> bool {
        !self.observation.endpoint && self.consumed.is_none()
    }
}

/// One entry per producer and first transfer, not per route through a
/// chain of joins. This keeps repeated moves of the same owner bounded.
#[derive(Clone, Default)]
struct Origins(BTreeMap<(usize, Option<usize>), (Span, Option<Span>)>);

impl Origins {
    /// A new operation has not yet moved through a named alias.
    fn new(site: Span) -> Self {
        Self(BTreeMap::from([((site.start.offset, None), (site, None))]))
    }

    /// Preserve the first move even through a second conditional transfer.
    fn transferred(&self, site: Span) -> Self {
        Self(
            self.0
                .values()
                .map(|&(created, moved)| {
                    let first = moved.unwrap_or(site);
                    (
                        (created.start.offset, Some(first.start.offset)),
                        (created, Some(first)),
                    )
                })
                .collect(),
        )
    }

    /// Diagnostics identify all possible producers, in source order.
    fn describe(&self) -> String {
        self.0
            .values()
            .map(|&(created, moved)| {
                let transfer = moved.map_or_else(String::new, |site| {
                    format!(", first moved at line {}", site.start.line)
                });
                format!("created at line {}{transfer}", created.start.line)
            })
            .collect::<Vec<_>>()
            .join(" or ")
    }
}

/// Live and consumed bindings, including shadowed outer owners.
type Slots = BTreeMap<usize, Obligation>;

/// Branch clones share the innermost loop's destinations. The first
/// reachable exit establishes the live set required of every later break.
struct LoopEdges {
    /// A continue or falling through repeats from this state.
    header: Slots,
    /// Include the zero-iteration edge for conditional loops.
    exit: core::cell::OnceCell<Slots>,
}

/// Only the current path is mutable. A diverged branch contributes no normal
/// continuation; explicit transfers must first validate their destination.
#[derive(Clone)]
struct Flow<'body> {
    /// Shared results of name and type resolution for one callable.
    facts: &'body Facts,
    /// Obligations at the current evaluation point.
    slots: Slots,
    /// Value handed out of a continuing arm before retiring its locals.
    result: Origins,
    /// Lexical capability borrows that accompany moved cold requests.
    loans: groups::Loans<'body>,
    /// False after a jump, return, or propagating exit.
    reachable: bool,
    /// Distinct break and continue targets for each enclosing loop.
    loops: Vec<Rc<LoopEdges>>,
    /// Loop depths and collection descriptions for unread tails. Nested
    /// ordinary loops can still break without abandoning the outer batch.
    batches: Vec<(usize, String)>,
    /// First open argument borrow; nested calls inherit but cannot close it.
    borrowed: Option<Span>,
}

/// Impossible source label; a join with conflicting callable metadata.
pub(super) const AMBIGUOUS: &str = "$ambiguous";

impl Facts {
    /// Do not let the last branch checked determine the labels at a join.
    pub(super) fn join_labels(&mut self, other: &BTreeMap<usize, Vec<String>>) {
        for (id, labels) in &mut self.labels {
            if other.get(id).is_some_and(|incoming| incoming != labels) {
                *labels = vec![AMBIGUOUS.to_owned()];
            }
        }
    }

    /// Unused parameters are obligations even if there are no identifier uses.
    pub(super) fn parameter(&mut self, param: &crate::ast::Parameter, observation: Observation) {
        self.parameters.insert(
            param.span.start.offset,
            Obligation {
                name: param.name.clone(),
                origins: Origins::new(param.span),
                observation,
                consumed: None,
            },
        );
    }

    /// Verify affine uses and return only tracked inputs absent from every result.
    pub(super) fn verify(
        &self,
        body: Body<'_>,
        graph: &super::output_effects::Graph,
        owner: usize,
    ) -> Result<BTreeSet<usize>, TypeError> {
        if self.parameters.is_empty()
            && self.producers.is_empty()
            && self.uses.is_empty()
            && self.destructured.is_empty()
        {
            return Ok(BTreeSet::new());
        }
        let returned = core::cell::RefCell::default();
        let mut flow = Flow {
            facts: self,
            slots: self.parameters.clone(),
            result: Origins::default(),
            loans: groups::Loans::new(graph, owner, &returned, &self.parameters),
            reachable: true,
            loops: Vec::new(),
            batches: Vec::new(),
            borrowed: None,
        };
        match body {
            Body::Statement(stmt) => flow.statement(stmt),
            Body::Lambda(LambdaBody::Block(stmts), span) => flow.block(stmts, span, false),
            Body::Lambda(LambdaBody::Expression(expr), _) => flow.return_value(expr),
        }?;
        if flow.reachable {
            if let Some(slot) = flow.slots.values().find(|s| s.outstanding()) {
                return Err(unobserved(slot, body.exit()));
            }
        }
        let mut released: BTreeSet<_> = self.parameters.keys().copied().collect();
        released.retain(|key| !returned.borrow().contains(key));
        Ok(released)
    }
}

/// Application declarations and function literals share the same checker.
#[derive(Clone, Copy)]
pub(super) enum Body<'ast> {
    /// Top-level declaration body.
    Statement(&'ast Stmt),
    /// Nested lambda or expression-bodied function.
    Lambda(&'ast LambdaBody, Span),
}

mod channels;
mod exits;
mod groups;
use exits::{implicit_exit, unobserved};

/// Grouping never changes an expression's ownership or literal identity.
fn ungroup(mut expr: &Expr) -> &Expr {
    while let Expr::Parenthesized { expr: inner, .. } = expr {
        expr = inner;
    }
    expr
}

impl Flow<'_> {
    /// Merge obligations by identity and live state, not first-use location.
    fn compatible(&self, expected: &Slots, span: Span, edge: &str) -> Result<(), TypeError> {
        for (id, slot) in &self.slots {
            let live = slot.consumed.is_none();
            if slot.observation.endpoint && !expected.contains_key(id) {
                continue;
            }
            if live != expected.get(id).is_some_and(|s| s.consumed.is_none()) {
                let conflict = slot
                    .consumed
                    .or_else(|| expected.get(id).and_then(|other| other.consumed));
                let transfer = conflict.map_or_else(String::new, |site| {
                    format!(", first consumed at line {}", site.start.line)
                });
                return Err(invalid(
                    span,
                    &format!(
                        "inconsistent obligation for '{}' at {edge}; {}{transfer}",
                        slot.name,
                        slot.origins.describe()
                    ),
                ));
            }
        }
        Ok(())
    }

    /// Both statement and expression conditions execute before the branch.
    fn conditional(
        &mut self,
        condition: &Expr,
        taken: &Stmt,
        alternate: Option<&Stmt>,
        span: Span,
        consume: bool,
    ) -> Result<(), TypeError> {
        self.expression(condition, false)?;
        self.branch(taken, alternate, span, consume)
    }

    /// Only normally returning paths contribute to the continuation.
    fn branch(
        &mut self,
        taken: &Stmt,
        alternate: Option<&Stmt>,
        span: Span,
        consume: bool,
    ) -> Result<(), TypeError> {
        self.result = Origins::default();
        self.loans.arm.clear();
        let mut other = self.clone();
        self.arm(taken, consume)?;
        if let Some(stmt) = alternate {
            other.arm(stmt, consume)?;
        }
        if !self.reachable {
            *self = other;
        } else if other.reachable {
            self.compatible(&other.slots, span, "branch join")?;
            if consume {
                self.result.0.append(&mut other.result.0);
                self.loans.arm.extend(other.loans.arm);
            }
        }
        Ok(())
    }

    /// Only the final expression can transfer the branch result. A nested
    /// else-if is represented as a statement but inherits the same demand.
    fn arm(&mut self, stmt: &Stmt, consume: bool) -> Result<(), TypeError> {
        if consume {
            match stmt {
                Stmt::Expression { expr, .. } => {
                    self.expression(expr, true)?;
                    self.result = self.source_origins(expr);
                    self.loans.arm = self.loans.of(expr);
                    return Ok(());
                }
                Stmt::Block {
                    statements, span, ..
                } => return self.block(statements, *span, true),
                Stmt::If {
                    condition,
                    then_branch,
                    else_branch,
                    span,
                    ..
                } => {
                    return self.conditional(
                        condition,
                        then_branch,
                        else_branch.as_deref(),
                        *span,
                        true,
                    );
                }
                _ => {}
            }
        }
        self.statement(stmt)
    }

    /// Require observation before leaving each binding's lexical scope.
    fn block(&mut self, statements: &[Stmt], span: Span, consume: bool) -> Result<(), TypeError> {
        let outer = self.slots.keys().copied().collect::<BTreeSet<_>>();
        let result = consume
            .then(|| {
                statements
                    .iter()
                    .rposition(|stmt| !matches!(stmt, Stmt::Comment { .. }))
            })
            .flatten();
        for (index, stmt) in statements.iter().enumerate() {
            if !self.reachable {
                break;
            }
            self.arm(stmt, result == Some(index))?;
        }
        if self.reachable {
            for (id, slot) in &self.slots {
                if !outer.contains(id) && slot.outstanding() {
                    return Err(unobserved(slot, implicit_exit(statements, span)));
                }
            }
        }
        self.slots.retain(|id, _| outer.contains(id));
        Ok(())
    }

    /// Collection moves and synchronous guard transfers are distinct operations.
    fn is_checked(&self, expr: &Expr, kind: Settlement) -> bool {
        let expr = ungroup(expr);
        self.facts
            .producers
            .get(&expr.node_id().0)
            .is_some_and(|o| o.settled == Some(kind))
    }

    /// The header owns only the unread tail. Each incoming element is a
    /// fresh slot that must be discharged before a continuing edge.
    fn enter_batch(&mut self, name: &str, span: Span, iterable: &Expr) {
        let description = if let Expr::Identifier {
            name: collection, ..
        } = iterable.direct_callee()
        {
            format!("`{collection}`")
        } else {
            format!("collection at line {}", iterable.span().start.line)
        };
        self.batches.push((self.loops.len(), description));
        self.slots.insert(
            span.start.offset,
            Obligation {
                name: name.to_owned(),
                origins: Origins::new(span),
                observation: Observation::checked(Settlement::Item),
                consumed: None,
            },
        );
    }

    /// Returns exit every enclosing batch. Breaks only exit the innermost
    /// loop; a continue transfers the unread tail to its next iteration.
    fn check_batch_exit(&self, stmt: &Stmt) -> Result<(), TypeError> {
        let Some((depth, collection)) = self.batches.last() else {
            return Ok(());
        };
        let jump = match *stmt {
            Stmt::Return { .. } => "return",
            Stmt::Break { .. } if *depth == self.loops.len() => "break",
            _ => return Ok(()),
        };
        Err(invalid(
            stmt.span(),
            &format!(
                "cannot {jump} with unread batch outcomes in {collection}; finish iterating before leaving the loop"
            ),
        ))
    }

    /// Only a real backedge must restore the header. A guaranteed loop
    /// with no break cannot reach the statement following it.
    fn loop_body(
        &mut self,
        body: &Stmt,
        iteration: Option<(&str, Span, &Expr)>,
        conditional_header: Option<Slots>,
    ) -> Result<(), TypeError> {
        let exit = core::cell::OnceCell::new();
        if conditional_header.is_some() {
            exit.get_or_init(|| self.slots.clone());
        }
        let edges = Rc::new(LoopEdges {
            header: conditional_header.unwrap_or_else(|| self.slots.clone()),
            exit,
        });
        let mut repeated = self.clone();
        repeated.loops.push(Rc::clone(&edges));
        if let Some((name, span, iterable)) = iteration {
            if let Some(&item) = self.facts.destructured.get(&span.start.offset) {
                channels::bind_item(&mut repeated.slots, name, span, item);
            } else {
                repeated.enter_batch(name, span, iterable);
            }
        }
        repeated.statement(body)?;
        if repeated.reachable {
            repeated.compatible(&edges.header, body.span(), "loop backedge")?;
        }
        if let Some(slots) = edges.exit.get() {
            self.slots.clone_from(slots);
        } else {
            self.reachable = false;
        }
        Ok(())
    }

    /// A break cannot abandon live iteration locals. Only outer owners
    /// survive to the continuation, with their first-use sites preserved.
    fn loop_jump(&self, stmt: &Stmt, span: Span) -> Result<(), TypeError> {
        self.check_batch_exit(stmt)?;
        let Some(edges) = self.loops.last() else {
            return Ok(());
        };
        if matches!(stmt, Stmt::Continue { .. }) {
            return self.compatible(&edges.header, span, "loop backedge");
        }
        let exit = edges.exit.get_or_init(|| {
            let mut slots = self.slots.clone();
            slots.retain(|id, _| edges.header.contains_key(id));
            slots
        });
        self.compatible(exit, span, "loop exit")
    }

    /// Install the operation fields only on the successful continuation.
    fn receive(&mut self, bindings: &[crate::ast::LetBinding], source: &Expr) {
        for binding in bindings {
            let id = binding.span.start.offset;
            if let Some(&observation) = self.facts.destructured.get(&id) {
                self.loans.bind(id, source);
                self.slots.insert(
                    id,
                    Obligation {
                        name: binding.name.clone(),
                        origins: Origins::new(binding.span),
                        observation,
                        consumed: None,
                    },
                );
            }
        }
    }

    /// Explicit and expression-bodied returns cross the same scope boundary.
    fn return_value(&mut self, value: &Expr) -> Result<(), TypeError> {
        if let Some(observation) = self
            .facts
            .producers
            .get(&value.node_id().0)
            .filter(|o| o.started || o.settled.is_some())
        {
            if observation.settled.is_some() {
                return Err(invalid(value.span(), "cannot return unread batch outcomes"));
            }
            return Err(invalid(
                value.span(),
                &format!(
                    "a started handle cannot escape its lexical scope; {} before returning",
                    observation.advice("handle")
                ),
            ));
        }
        self.expression(value, true)?;
        self.check_loan_return(value)
    }

    /// Parentheses preserve an alias's identity. A call or start, on the
    /// other hand, creates a new obligation even if it consumes its input.
    fn moved_from(&self, source: &Expr) -> Option<&Obligation> {
        let Expr::Identifier { span, .. } = ungroup(source) else {
            return None;
        };
        self.slots.get(self.facts.uses.get(&span.start.offset)?)
    }

    /// Move the original obligation's diagnostic sites with its ownership.
    fn source_origins(&mut self, expr: &Expr) -> Origins {
        let source = ungroup(expr);
        if matches!(source, Expr::If { .. }) {
            return core::mem::take(&mut self.result);
        }
        self.moved_from(source).map_or_else(
            || Origins::new(source.span()),
            |slot| slot.origins.transferred(source.span()),
        )
    }

    /// Bind the obligation only after the producer transfers its inputs.
    fn initialize(
        &mut self,
        binding: &crate::ast::LetBinding,
        expr: &Expr,
    ) -> Result<(), TypeError> {
        let producer = self.facts.producers.get(&expr.node_id().0);
        self.expression(expr, producer.is_some())?;
        if let Some(&observation) = producer {
            let origins = self.source_origins(expr);
            self.loans.bind(binding.span.start.offset, expr);
            self.slots.insert(
                binding.span.start.offset,
                Obligation {
                    name: binding.name.clone(),
                    origins,
                    observation,
                    consumed: None,
                },
            );
        }
        Ok(())
    }

    /// The consuming pull transfers once, before capturing the loop header.
    fn iterate(&mut self, stmt: &Stmt) -> Result<(), TypeError> {
        let Stmt::For {
            iterable,
            body,
            span,
            variable,
            iteration,
            ..
        } = stmt
        else {
            return Ok(());
        };
        let checked = self.is_checked(iterable, Settlement::Collection);
        let pulling = *iteration != crate::ast::Iteration::Sync;
        if pulling {
            self.require_closed_borrows(*span)?;
        }
        self.expression(iterable, checked || pulling)?;
        self.loop_body(
            body,
            (checked || self.facts.destructured.contains_key(&span.start.offset))
                .then_some((variable, *span, iterable)),
            Some(self.slots.clone()),
        )
    }

    /// Apply declaration, jump and return transfers in execution order.
    fn statement(&mut self, stmt: &Stmt) -> Result<(), TypeError> {
        match stmt {
            Stmt::Let {
                binding,
                initializer: Some(expr),
                ..
            } => self.initialize(binding, expr)?,
            Stmt::Let { .. } | Stmt::Comment { .. } => {}
            Stmt::Defer { expr, .. } | Stmt::Expression { expr, .. } => {
                self.expression(expr, false)?;
            }
            Stmt::LetDestructure {
                bindings,
                initializer,
                ..
            } => {
                self.expression(initializer, false)?;
                self.receive(bindings, initializer);
            }
            Stmt::Block {
                statements, span, ..
            } => self.block(statements, *span, false)?,
            Stmt::If {
                condition,
                then_branch,
                else_branch,
                span,
                ..
            } => self.conditional(condition, then_branch, else_branch.as_deref(), *span, false)?,
            Stmt::While {
                condition, body, ..
            } => {
                let header = self.slots.clone();
                self.expression(condition, false)?;
                let unconditional = matches!(
                    ungroup(condition),
                    Expr::Literal {
                        value: crate::ast::LiteralValue::Boolean(true),
                        ..
                    }
                );
                self.loop_body(body, None, (!unconditional).then_some(header))?;
            }
            Stmt::For { .. } => self.iterate(stmt)?,
            Stmt::Loop { body, .. } => self.loop_body(body, None, None)?,
            Stmt::Return { values, span, .. } => {
                self.check_batch_exit(stmt)?;
                for value in values {
                    self.return_value(&value.value)?;
                }
                if let Some(slot) = self.slots.values().find(|s| s.outstanding()) {
                    return Err(unobserved(slot, *span));
                }
                self.reachable = false;
            }
            Stmt::Break { values, span, .. } | Stmt::Continue { values, span, .. } => {
                for value in values {
                    self.expression(&value.value, false)?;
                }
                self.loop_jump(stmt, *span)?;
                self.reachable = false;
            }
            Stmt::PropagateGuardError { .. } => self.reachable = false,
            Stmt::Guard {
                expression,
                success_bindings,
                else_body,
                span,
                ..
            } => {
                self.expression(expression, self.is_checked(expression, Settlement::Item))?;
                self.branch(else_body, None, *span, false)?;
                self.receive(success_bindings, expression);
            }
            Stmt::Using {
                acquisition, body, ..
            } => {
                self.expression(acquisition, false)?;
                self.statement(body)?;
            }
            Stmt::Assignment { target, value, .. } => {
                self.expression(target, false)?;
                self.expression(value, false)?;
            }
            Stmt::Testing { statement, .. } => self.testing_statement(statement)?,
        }
        Ok(())
    }

    /// Configuration is evaluated once. Only the observation participates
    /// in the mismatch-to-retry backedge of an eventually assertion.
    fn testing_statement(
        &mut self,
        statement: &crate::ast::testing::TestingStatement,
    ) -> Result<(), TypeError> {
        use crate::ast::testing::TestingStatement;
        let mut operands = statement.expressions().into_iter();
        let observation = match statement {
            TestingStatement::Expect(expectation) if expectation.eventually_seconds.is_some() => {
                operands.next()
            }
            _ => None,
        };
        for expr in operands {
            self.expression(expr, false)?;
        }
        if let Some(actual) = observation {
            let header = self.slots.clone();
            self.expression(actual, false)?;
            self.compatible(&header, actual.span(), "polling retry")?;
        }
        Ok(())
    }

    /// An await ends evaluation of a cold operation, but cannot split a
    /// previous argument's open borrow. Nested calls inherit the prefix.
    fn argument_list(&mut self, callee: &Expr, args: &[Expr]) -> Result<(), TypeError> {
        let receiver = channels::receiver(self.facts, callee.direct_callee())?;
        if let Some(span) = receiver {
            self.access(span, false)?;
        } else {
            self.expression(callee, false)?;
        }
        let outer = self.borrowed;
        for arg in args {
            self.expression(arg, true)?;
            if matches!(arg, Expr::BorrowArgument { .. }) {
                self.borrowed.get_or_insert(arg.span());
            }
        }
        self.borrowed = outer;
        // Arguments can move the very share borrowed by method dispatch.
        // Recheck its original binding identity after every argument ran.
        if let Some(span) = receiver {
            self.access(span, false)?;
        }
        Ok(())
    }

    /// A resolved use transfers the obligation once, independent of the
    /// number of times type inference queried this occurrence.
    fn access(&mut self, span: Span, transfer: bool) -> Result<(), TypeError> {
        if let Some(id) = self.facts.uses.get(&span.start.offset) {
            let slot = self
                .slots
                .get_mut(id)
                .ok_or_else(|| invalid(span, "a captured promise cannot escape its owner"))?;
            if let Some(first) = slot.consumed {
                return Err(invalid(
                    span,
                    &format!(
                        "'{}' already consumed at line {}; {}",
                        slot.name,
                        first.start.line,
                        slot.origins.describe()
                    ),
                ));
            }
            if transfer {
                slot.consumed = Some(span);
            }
        }
        Ok(())
    }

    /// A synchronous call may borrow only if the caller finishes evaluating
    /// all remaining arguments without parking its frame.
    fn require_closed_borrows(&self, span: Span) -> Result<(), TypeError> {
        if let Some(open) = self.borrowed {
            return Err(invalid(
                span,
                &format!(
                    "borrow across suspension: argument borrowed at line {}; await the value before borrowing",
                    open.start.line
                ),
            ));
        }
        Ok(())
    }

    /// An operation in an ordinary value position has no receiving owner.
    fn require_value(&self, expr: &Expr) -> Result<(), TypeError> {
        if let Some(observation) = self.facts.producers.get(&expr.node_id().0) {
            if observation.endpoint {
                return Err(invalid(
                    expr.span(),
                    "channel endpoints must be moved, not copied",
                ));
            }
            let name = crate::formatter::printer::Formatter::with_defaults().print_expr(expr, 0);
            return Err(invalid(
                expr.span(),
                &format!("unobserved promise: {}", observation.advice(&name)),
            ));
        }
        Ok(())
    }

    /// The skipped edge survives even if evaluating the RHS never reaches
    /// the join. Both paths still contribute to enclosing loop exits.
    fn binary(&mut self, left: &Expr, operator: &BinaryOp, right: &Expr) -> Result<(), TypeError> {
        self.expression(left, false)?;
        if !matches!(operator, BinaryOp::And | BinaryOp::Or) {
            return self.expression(right, false);
        }
        let mut evaluated = self.clone();
        evaluated.expression(right, false)?;
        if evaluated.reachable {
            evaluated.compatible(&self.slots, right.span(), "short circuit")?;
        }
        Ok(())
    }

    /// A started child belongs to its admission scope. Moving an existing
    /// outer handle through both arms does not create a new child, but a
    /// producer in either arm must be joined before that arm retires.
    fn check_arm_lifetime(&self, expr: &Expr, first_arm: Span) -> Result<(), TypeError> {
        if self
            .facts
            .producers
            .get(&expr.node_id().0)
            .is_some_and(|o| o.started)
            && self
                .result
                .0
                .values()
                .any(|(site, _)| site.start.offset >= first_arm.start.offset)
        {
            return Err(invalid(
                expr.span(),
                &format!(
                    "a started handle cannot escape its lexical scope; {}; await it inside the branch",
                    self.result.describe()
                ),
            ));
        }
        Ok(())
    }

    /// Visit an expression in a consuming or ordinary value position.
    fn expression(&mut self, expr: &Expr, consume: bool) -> Result<(), TypeError> {
        if !consume {
            self.require_value(expr)?;
        }
        match expr {
            Expr::Identifier { span, .. } => self.access(*span, true)?,
            Expr::Literal { .. } | Expr::Lambda { .. } => {}
            Expr::Unary {
                operator, operand, ..
            } => {
                let awaiting = *operator == UnaryOp::Await;
                if awaiting {
                    self.require_closed_borrows(expr.span())?;
                }
                self.expression(operand, awaiting || matches!(*operator, UnaryOp::Start(_)))?;
            }
            Expr::Parenthesized { expr, .. } => self.expression(expr, consume)?,
            Expr::Call { callee, args, .. } => self.argument_list(callee, args)?,
            Expr::Propagate { call, cause, .. } => {
                if let Some(cause) = cause {
                    self.expression(cause, false)?;
                }
                self.expression(call, consume)?;
            }
            Expr::Guard {
                expr,
                else_branch,
                span,
                ..
            } => {
                self.expression(expr, self.is_checked(expr, Settlement::Item))?;
                self.branch(else_branch, None, *span, false)?;
            }
            Expr::Binary {
                left,
                right,
                operator,
                ..
            } => self.binary(left, operator, right)?,
            Expr::If {
                condition,
                then_branch,
                else_branch,
                span,
                ..
            } => {
                self.conditional(
                    condition,
                    then_branch,
                    else_branch.as_deref(),
                    *span,
                    consume,
                )?;
                self.check_arm_lifetime(expr, then_branch.span())?;
            }
            Expr::Loop { body, .. } => self.loop_body(body, None, None)?,
            Expr::Array { elements, .. } => {
                let batch = self.facts.batch_literals.contains(&expr.node_id().0);
                for item in elements {
                    self.expression(item, batch)?;
                }
            }
            Expr::Index { object, index, .. }
            | Expr::Refinement {
                value: object,
                variant: index,
                ..
            } => {
                self.expression(object, false)?;
                self.expression(index, false)?;
            }
            Expr::Constructor { callee, fields, .. } => {
                channels::construct(self, expr, callee, fields)?;
            }
            Expr::Member { object, .. } => channels::project(self, expr, object)?,
            Expr::RecordUpdate {
                receiver, fields, ..
            } => {
                self.expression(receiver, false)?;
                for field in fields {
                    self.expression(&field.value, false)?;
                }
            }
            Expr::StringInterpolation { parts, .. } => {
                for part in parts {
                    if let StringPart::Expression(value) = part {
                        self.expression(value, false)?;
                    }
                }
            }
            Expr::Cast { expr, .. }
            | Expr::Constrain { value: expr, .. }
            | Expr::BorrowArgument { target: expr, .. }
            | Expr::TypeOf { expr, .. } => self.expression(expr, false)?,
            Expr::Match { .. } => {
                return Err(invalid(expr.span(), "unsupported operation control flow"));
            }
        }
        self.record_loan(expr)
    }
}
