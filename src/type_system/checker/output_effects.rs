//! Scheduler output restrictions are effects of executing a callable, not of
//! constructing a promise. Collect resolved synchronous edges during typing,
//! then search from each async caller once later declarations are available.
#![expect(
    clippy::pattern_type_mismatch,
    reason = "traverse borrowed declarations and graph entries without copying AST nodes"
)]
use super::{TypeChecker, TypeError};
use crate::ast::{AstNode, Decl, Expr, Program};
use crate::formatter::printer::Formatter;
use crate::token::Span;
use crate::type_system::module_resolver::{ImportedEffect, ModuleResolver};
mod arrays;
pub(super) mod branches;
mod captures;
mod deadline;
use deadline::Invocation;
mod helper;
mod lazy;
mod linking;
extern crate alloc;
use alloc::collections::{BTreeMap, BTreeSet, VecDeque};
mod projection;
mod snapshots;
use snapshots::Environment;
mod worker;
mod writeback;

/// A normal result and a mutable argument may have the same ordinal.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
enum Output {
    /// Declared success position.
    Result(usize),
    /// Select a success field after executing one cold operation.
    Awaited(usize),
    /// A field of the built-in zipped product, not a function result.
    Field(usize),
    /// Caller binding updated through this argument.
    Writeback(usize),
}

/// A known blocking export may or may not have an owner-safe counterpart.
enum Remedy {
    /// Instructions for work without a scheduler-safe counterpart.
    Outside(&'static str),
    /// A typed factory in standard.async.
    Factory(&'static str),
}

/// General advice when a more specific ownership boundary is not known.
const OUTSIDE: &str = "move the blocking call outside the scheduler";
/// Terminal operations cannot be moved to an arbitrary worker.
const TERMINAL: &str =
    "move the blocking call outside the scheduler; keep terminal handles on their owner";

/// Only registered APIs can be suggested. Terminal calls with no replacement
/// are still blocking, but transferring the handle is not a valid remedy.
fn blocking(name: &str) -> Option<Remedy> {
    Some(match name {
        "print" | "print_string" | "print_int8" | "print_int16" | "print_int32" | "print_int64"
        | "print_uint8" | "print_uint16" | "print_uint32" | "print_uint64" | "print_float32"
        | "print_float64" => Remedy::Factory("print_async"),
        "println" => Remedy::Factory("println_async"),
        "print_text_sync" => Remedy::Factory("print_text_async"),
        "flush_standard_output_sync" => Remedy::Factory("flush_standard_output_async"),
        "writer_write_sync" => Remedy::Factory("writer_write_async"),
        "writer_flush_sync" => Remedy::Factory("writer_flush_async"),
        "sleep_ms_sync" => Remedy::Factory("sleep_ms"),
        "random_int8" | "random_int16" | "random_int32" | "random_int64" | "random_uint8"
        | "random_uint16" | "random_uint32" | "random_uint64" => Remedy::Outside(
            "the first call may read host entropy; choose the value outside the scheduler and pass it as an argument",
        ),
        "temporary_directory_create" | "temporary_directory_remove" => Remedy::Outside(
            "move workspace creation and removal outside the scheduler into synchronous World setup and cleanup",
        ),
        // PTY launch/stop can wait for a child; both input APIs can poll
        // for writable capacity. Screen queries use nonblocking reads.
        "terminal_process_launch"
        | "terminal_process_stop"
        | "terminal_process_send_text"
        | "terminal_process_send_key" => Remedy::Outside(TERMINAL),
        _ if name.starts_with("terminal_") && name.ends_with("_sync") => Remedy::Outside(TERMINAL),
        _ if name == "take_input" || name.ends_with("_sync") => Remedy::Outside(OUTSIDE),
        _ => return None,
    })
}

/// The declaration identity is its resolved source location, never an
/// unqualified name that could resolve to a different local shadow.
#[derive(Debug, Clone, Eq, PartialEq, Ord, PartialOrd)]
enum Edge {
    /// Path-local value captured during linked traversal only.
    Frozen(usize),
    /// Body offset in the current module.
    Local(usize),
    /// Project a specific result position after resolving aliases and formals.
    ResultOf(Box<Self>, usize, Output),
    /// An imported value, before linking the diagnostic traversal.
    Foreign(ImportedEffect),
    /// No checked implementation or compiler-installed contract.
    Unverified(String),
    /// A resource factory passed through a callback or alias.
    Acquisition(String),
    /// A resolved blocking standard function used as a value.
    Sink(String),
    /// Native callable identity for process checks, not a scheduler effect.
    Native(String),
    /// Scheduler-safe construction of an operation with no active stop protocol.
    ColdNative(String),
    /// A submission activates its input under the manager's body, not
    /// under a deadline protecting only the FIFO admission wait.
    Admission(Box<Edge>),
    /// Projection reached an executed async body, not its cold constructor.
    Activated(usize),
    /// Zipping keeps the two element origins independent until selection.
    Pair(Box<[Self; 2]>),
    /// Projected only on activation, never on construction or discard.
    Uninterruptible(String, deadline::NativeStop),
    /// Source identity distinguishes a captured outer formal from an inner
    /// formal at the same argument position.
    Formal(usize),
    /// A loop header slot is resolved after the whole body is known.
    Header(usize, usize),
    /// The callable header was visible before its initializer was checked.
    Forward(usize),
    /// Any assignment reaching a mutable callback may supply the invoked body.
    Alternatives(BTreeSet<Self>),
}

/// Function-valued arguments keyed by parameter index.
type Arguments = BTreeMap<usize, Edge>;

/// Per-call snapshots, isolated from recursively checked operands.
#[derive(Default)]
pub(super) struct CallInputs(Arguments, BTreeMap<usize, Vec<String>>);

impl Edge {
    /// Keep absent proof distinct from both pure code and known blocking work.
    fn imported(summary: Result<ImportedEffect, String>) -> Self {
        summary.map_or_else(Self::Unverified, Self::Foreign)
    }

    /// Keep recursive substitutions finite even when a parameter itself
    /// resolves to multiple branch alternatives.
    fn alternatives(candidates: impl IntoIterator<Item = Self>) -> Self {
        let mut edges = BTreeSet::new();
        for candidate in candidates {
            match candidate {
                Self::Alternatives(options) => edges.extend(options),
                other => {
                    edges.insert(other);
                }
            }
        }
        Self::Alternatives(edges)
    }

    /// Substitute a formal at the current call site.
    fn resolve(&self, graph: &Graph, environment: &Arguments) -> Option<Self> {
        let mut pending = vec![self];
        let mut visited = BTreeSet::new();
        let mut forwarded = BTreeSet::new();
        let mut resolved = BTreeSet::new();
        while let Some(edge) = pending.pop() {
            match edge {
                Self::Forward(slot) => {
                    if forwarded.insert(*slot) {
                        pending.extend(graph.initializers.get(slot));
                    }
                }
                Self::Header(site, slot) => {
                    if visited.insert((*site, *slot)) {
                        pending.extend(graph.backedges.get(&(*site, *slot)));
                    }
                }
                Self::Alternatives(edges) => pending.extend(edges),
                Self::Formal(id) => resolved.extend(environment.get(id).cloned()),
                _ => {
                    resolved.insert(edge.clone());
                }
            }
        }
        if resolved.len() == 1 {
            resolved.pop_first()
        } else if resolved.is_empty() {
            None
        } else {
            Some(Self::alternatives(resolved))
        }
    }
}

/// In-memory proof identity. Clones pin only the token, never a dependency
/// graph. Two live tokens cannot share an allocation, including after reload.
#[derive(Debug, Clone, Default)]
pub(in crate::type_system) struct Revision(alloc::sync::Arc<()>);

impl PartialEq for Revision {
    fn eq(&self, other: &Self) -> bool {
        alloc::sync::Arc::ptr_eq(&self.0, &other.0)
    }
}
impl Eq for Revision {}
impl PartialOrd for Revision {
    fn partial_cmp(&self, other: &Self) -> Option<core::cmp::Ordering> {
        Some(self.cmp(other))
    }
}
impl Ord for Revision {
    fn cmp(&self, other: &Self) -> core::cmp::Ordering {
        use alloc::sync::Arc;
        Arc::as_ptr(&self.0).cmp(&Arc::as_ptr(&other.0))
    }
}

/// Use the callee AST identity for call sites. Chained applications share
/// their starting byte but must retain separate execution and argument edges.
#[derive(Debug, Default, Clone)]
pub(in crate::type_system) struct Graph {
    /// Domain isolation requires a stronger proof than scheduler safety.
    workers: worker::Workers,
    /// Initialization effects of reading module values.
    lazy: lazy::Accessors,
    /// Cold execution constraints are distinct from scheduler calls.
    deadlines: deadline::Deadlines,
    /// Shared across export views but not subsequent checks.
    pub(in crate::type_system) revision: Revision,
    /// Lexical operands frozen before later writebacks, not linked identities.
    frozen: BTreeMap<usize, Edge>,
    /// Deferred generic capture constraints.
    captures: captures::Captures,
    /// Abrupt control-flow edges saved before checking later statements.
    jumps: Vec<(bool, branches::State)>,
    /// Innermost break target, distinct from outer expression loops.
    pub(super) loop_sites: Vec<usize>,
    /// Effects of each positional break result across all exiting paths.
    break_results: BTreeMap<(usize, usize), BTreeSet<Edge>>,
    /// Callable body to display name.
    names: BTreeMap<usize, String>,
    /// Body offset to (parameter index, binding offset).
    formals: BTreeMap<usize, BTreeMap<usize, usize>>,
    /// Local binding offset to callable body.
    bindings: BTreeMap<usize, usize>,
    /// Callback parameters and local aliases by declaration offset.
    aliases: BTreeMap<usize, Edge>,
    /// Module-level initializer equations, independent of later assignments.
    initializers: BTreeMap<usize, Edge>,
    /// Cyclic alias equations, indexed by loop and lexical binding.
    backedges: BTreeMap<(usize, usize), Edge>,
    /// Possible callable results keyed by the body returning them.
    returned: BTreeMap<(usize, Output), BTreeSet<Edge>>,
    /// Body to mutable formal argument positions and binding offsets.
    writable: BTreeMap<usize, BTreeMap<usize, usize>>,
    /// Verified synchronous bodies only. An absent summary must never
    /// discharge a loan at an async constructor or an unknown call.
    pub(super) released_inputs: BTreeMap<usize, BTreeSet<usize>>,
    /// Arguments supplied at each invocation.
    arguments: BTreeMap<usize, Arguments>,
    /// Outgoing edges by caller and site, retaining the diagnostic span.
    calls: BTreeMap<usize, BTreeMap<usize, (Edge, Span)>>,
    /// A synchronous helper operation that is unsafe on a scheduler.
    sinks: BTreeMap<usize, helper::Sink>,
    /// Only the invocation directly bound by `using` has close authority.
    pub(super) protected_calls: BTreeSet<usize>,
    /// Bodies that execute on the local scheduler.
    roots: BTreeSet<usize>,
    /// Scheduler-reachable bodies by canonical provider, never by import alias.
    scheduled: BTreeMap<String, BTreeSet<String>>,
}

impl TypeChecker {
    /// After a successful check every reachable call has been visited. A
    /// blocking witness may stop traversal early only in rejected programs.
    #[must_use]
    pub fn scheduler_helpers(&self) -> BTreeMap<String, BTreeSet<String>> {
        let mut helpers = BTreeMap::new();
        self.include_scheduler_helpers(&mut helpers);
        helpers
    }

    /// Resolve the linker's local key before unioning application or test roots.
    pub(crate) fn include_scheduler_helpers(
        &self,
        helpers: &mut BTreeMap<String, BTreeSet<String>>,
    ) {
        for (module, names) in &self.context.output.scheduled {
            let provider = if module.is_empty() {
                &self.current_module_path
            } else {
                module
            };
            helpers
                .entry(provider.clone())
                .or_default()
                .extend(names.iter().cloned());
        }
    }
}

impl Graph {
    /// Only a proven non-retaining argument can release the manager loan.
    pub(super) fn retains_input(&self, owner: usize, site: usize, index: usize) -> bool {
        let Some((Edge::Local(body), _)) =
            self.calls.get(&owner).and_then(|calls| calls.get(&site))
        else {
            return true;
        };
        let Some(formal) = self.formals.get(body).and_then(|args| args.get(&index)) else {
            return true;
        };
        self.released_inputs
            .get(body)
            .is_none_or(|inputs| !inputs.contains(formal))
    }

    /// Seed each header with the incoming value. Reads, including arguments
    /// copied to another binding before a later assignment, keep a symbolic
    /// edge. Following these edges to a fixed point handles multiple trips.
    pub(super) fn begin_loop(&mut self, site: usize) {
        for (&slot, edge) in &mut self.aliases {
            self.backedges.insert((site, slot), edge.clone());
            *edge = Edge::Header(site, slot);
        }
    }

    /// Close equations only for bindings live at the header.
    pub(super) fn end_loop(&mut self, site: usize) {
        for (&slot, edge) in &mut self.aliases {
            if let Some(initial) = self.backedges.get_mut(&(site, slot)) {
                *initial = Edge::alternatives([initial.clone(), edge.clone()]);
                *edge = Edge::Header(site, slot);
            }
        }
    }

    /// A top-level lambda has separate binding and callable locations.
    pub(super) fn new(program: &Program) -> Self {
        let mut graph = Self::default();
        for decl in &program.declarations {
            let (name, binding, body, params, metadata) = match decl {
                Decl::Function {
                    name,
                    span,
                    parameters,
                    metadata,
                    ..
                } => (name, span, span, parameters, metadata),
                Decl::Let {
                    binding,
                    initializer:
                        Expr::Lambda {
                            span,
                            params,
                            metadata,
                            ..
                        },
                    ..
                } => (
                    &binding.name,
                    &binding.span,
                    span,
                    params,
                    metadata.as_ref(),
                ),
                Decl::Let { binding, .. } => {
                    graph.declare_accessor(binding);
                    if binding.type_annotation.is_some() {
                        let slot = binding.span.start.offset;
                        graph.aliases.insert(slot, Edge::Forward(slot));
                    }
                    continue;
                }
                _ => continue,
            };
            graph.captures.module_bodies.insert(body.start.offset);
            graph.parameters(*body, params, metadata.is_async);
            graph.names.insert(body.start.offset, name.clone());
            graph
                .bindings
                .insert(binding.start.offset, body.start.offset);
        }
        graph
    }

    /// Inline lambdas and local bindings also have their own parameter
    /// identities. Never attribute a nested invocation to the outer body.
    pub(super) fn parameters(
        &mut self,
        body: Span,
        params: &[crate::ast::Parameter],
        is_async: bool,
    ) {
        if is_async {
            self.deadlines.bodies.insert(body.start.offset);
            if params
                .iter()
                .any(|param| matches!(param.param_type, crate::ast::Type::Promise { .. }))
            {
                self.captures.nested.insert(body.start.offset);
            }
        }
        for (index, param) in params.iter().enumerate() {
            if param.borrow_kind == crate::ast::BorrowKind::MutableRef {
                self.writable
                    .entry(body.start.offset)
                    .or_default()
                    .insert(index, param.span.start.offset);
            }
            if matches!(
                param.param_type,
                crate::ast::Type::Function { .. }
                    | crate::ast::Type::Promise { .. }
                    | crate::ast::Type::Basic { .. }
                    | crate::ast::Type::Generic { .. }
                    | crate::ast::Type::Array { .. }
            ) {
                self.aliases.insert(
                    param.span.start.offset,
                    Edge::Formal(param.span.start.offset),
                );
                self.formals
                    .entry(body.start.offset)
                    .or_default()
                    .insert(index, param.span.start.offset);
            }
        }
    }

    /// A nested closure extends its defining substitution, not its caller's
    /// positional parameter space. Remove stale entries on recursive calls.
    fn bind_formals(&self, node: usize, arguments: &Arguments, environment: &mut Arguments) {
        // Module functions have no enclosing lexical parameters. The caller's
        // values are accessible only via its already frozen actuals.
        if self.captures.module_bodies.contains(&node) {
            environment.clear();
        }
        for (index, &binding) in self.formals.get(&node).into_iter().flatten() {
            environment.remove(&binding);
            if let Some(actual) = arguments.get(index) {
                environment.insert(binding, actual.clone());
            }
        }
    }

    /// Use a stable source name even when the target was reached indirectly.
    fn witness_name(&self, node: usize) -> String {
        self.names
            .get(&node)
            .cloned()
            .unwrap_or_else(|| "lambda".to_owned())
    }

    /// Specialize the traversal, not the function. A recursive helper can
    /// visit the same declaration with a different concrete callback. When
    /// searching, stop at the first concrete witness in breadth-first order.
    fn witness(
        &self,
        start: Invocation,
        root_protected: bool,
        reached: &mut BTreeSet<usize>,
        mut deadline: Option<(&mut deadline::Contexts, Span)>,
    ) -> Option<(Vec<String>, Boundary)> {
        let mut seen = BTreeSet::new();
        let mut queue = VecDeque::from([start.scheduled(root_protected)]);
        while let Some((edge, arguments, mut environment, mut path, protected)) = queue.pop_front()
        {
            if !seen.insert((
                edge.clone(),
                arguments.clone(),
                environment.clone(),
                protected,
            )) {
                continue;
            }
            if let Some((name, reason)) = helper::boundary(&edge, protected, deadline.is_none()) {
                path.push(name);
                return Some((path, reason));
            }
            match edge {
                Edge::Alternatives(options) => {
                    for target in options {
                        queue.push_back((
                            target,
                            arguments.clone(),
                            environment.clone(),
                            path.clone(),
                            protected,
                        ));
                    }
                }
                Edge::Header(..) | Edge::Forward(_) => {
                    if let Some(next) = edge.resolve(self, &environment.slots) {
                        queue.push_back((next, arguments, environment, path, protected));
                    }
                }
                Edge::Frozen(id) => {
                    queue.push_back((
                        environment.restore(id),
                        arguments,
                        environment,
                        path,
                        protected,
                    ));
                }
                Edge::Formal(_)
                | Edge::Pair(_)
                | Edge::Foreign(..)
                | Edge::ColdNative(_) | Edge::Native(_)
                | Edge::Uninterruptible(..)
                | Edge::Unverified(_)
                | Edge::Acquisition(_)
                | Edge::Sink(_) => {}
                Edge::ResultOf(factory, site, position) => {
                    for mut call in
                        self.project(*factory, Some((site, position)), environment, path)
                    {
                        call.arguments.clone_from(&arguments);
                        queue.push_back(call.scheduled(protected));
                    }
                }
                Edge::Admission(work) => {
                    // Scheduler checks follow all jobs. A deadline owns only
                    // managers instantiated inside this particular traversal.
                    if deadline.is_some() || environment.timed {
                        for job in self.project(*work, None, environment, path) {
                            queue.push_back(job.scheduled(false));
                        }
                    }
                }
                Edge::Local(node) if self.deadlines.bodies.contains(&node) => {}
                Edge::Local(node) | Edge::Activated(node) => {
                    reached.insert(node);
                    environment.timed = deadline.is_none();
                    self.bind_formals(node, &arguments, &mut environment.slots);
                    if let Some((ref mut contexts, caller)) = deadline {
                        self.deadlines.record(contexts, node, &environment, caller);
                    }
                    path.push(self.witness_name(node));
                    if let Some(sink) = self.sinks.get(&node) {
                        let helper::Sink::Blocking(name) = sink else {
                            return Some((path, Boundary::Unprotected));
                        };
                        path.push(name.clone());
                        return Some((path, Boundary::Blocking));
                    }
                    for (call, _) in self.activations(node, &environment, &path) {
                        queue.push_back(call.scheduled(false));
                    }
                    for (&site, (target, _)) in self.calls.get(&node).into_iter().flatten() {
                        if let Some(next) = target.resolve(self, &environment.slots) {
                            let mut caller = environment.clone();
                            queue.push_back((
                                next,
                                caller.actuals(self, site),
                                caller,
                                path.clone(),
                                self.protected_calls.contains(&site),
                            ));
                        }
                    }
                }
            }
        }
        None
    }
}

use helper::{Boundary, diagnostic, helper_remedy};

impl TypeChecker {
    /// Resolve the origin before interpreting a spelling as a prelude API.
    fn output_export<'name>(&'name self, name: &'name str, origin: Span) -> Option<&'name str> {
        self.module_resolver
            .scheduler_effect_export(&self.current_module_path, name)
            .or_else(|| {
                (origin == Span::single(crate::token::Position::start())
                    && self.environment.lookup_builtin(name).is_some())
                .then_some(name)
            })
    }

    /// Calls and transferred function values use identical lookup keys.
    fn output_name(mut expr: &Expr) -> Option<alloc::borrow::Cow<'_, str>> {
        while let Expr::Parenthesized { expr: inner, .. } = expr {
            expr = inner;
        }
        match expr {
            Expr::Identifier { name, .. } => Some(name.as_str().into()),
            Expr::Member { object, member, .. } => match object.as_ref() {
                Expr::Identifier { name, .. } => Some(format!("{name}.{member}").into()),
                _ => None,
            },
            _ => None,
        }
    }

    /// Snapshot each break operand before subsequent operands can mutate it.
    pub(super) fn record_break_result(&mut self, position: usize, expr: &Expr) {
        if let (Some(&site), Some(edge)) = (
            self.context.output.loop_sites.last(),
            self.output_argument(expr),
        ) {
            self.context
                .output
                .break_results
                .entry((site, position))
                .or_default()
                .insert(edge);
        }
    }

    /// The ordinal selects a break operand, not a field of the call that
    /// may have produced that operand.
    fn break_result(&self, body: &crate::ast::Stmt, position: usize) -> Option<Edge> {
        let edges = self
            .context
            .output
            .break_results
            .get(&(body.span().start.offset, position))?;
        Some(Edge::alternatives(edges.iter().cloned()))
    }

    /// Preserve effects when an API is passed as a value instead of called.
    fn output_argument(&self, expr: &Expr) -> Option<Edge> {
        if let Some(edge) = self.context.output.frozen.get(&expr.node_id().0) {
            return Some(edge.clone());
        }
        if let Expr::Loop { body, .. } = expr {
            return self.break_result(body, 0);
        }
        if let Expr::Array { elements, .. } = expr {
            let options = elements
                .iter()
                .filter_map(|item| self.output_argument(item));
            return Some(Edge::alternatives(options));
        }
        if let Expr::Index { object, .. } | Expr::BorrowArgument { target: object, .. } = expr {
            return self.output_argument(object);
        }
        if let Expr::Lambda { span, .. } = *expr {
            return Some(Edge::Local(span.start.offset));
        }
        if let Expr::Unary {
            operator: crate::ast::UnaryOp::Await,
            operand,
            ..
        } = expr
        {
            return Some(Edge::ResultOf(
                Box::new(self.output_argument(operand)?),
                expr.node_id().0,
                Output::Awaited(0),
            ));
        }
        if let Expr::Parenthesized { ref expr, .. }
        | Expr::Unary {
            operator: crate::ast::UnaryOp::Start(_),
            operand: ref expr,
            ..
        }
        | Expr::Propagate { call: ref expr, .. } = *expr
        {
            return self.output_argument(expr);
        }
        if let Expr::Call { callee, args, .. } = expr {
            let callee = callee.direct_callee();
            if let Some(elements) = self.array_elements(callee, args) {
                return Some(elements);
            }
            return Some(Edge::ResultOf(
                Box::new(self.output_argument(callee)?),
                callee.node_id().0,
                Output::Result(0),
            ));
        }
        if let Expr::Guard {
            expr: subject,
            else_branch,
            ..
        } = expr
        {
            return Some(self.guard_argument(subject, Some(else_branch)));
        }
        if let Expr::If {
            then_branch,
            else_branch,
            ..
        } = expr
        {
            return Some(self.conditional_argument(then_branch, else_branch.as_deref()));
        }
        if let Expr::Constructor { callee, fields, .. } = expr {
            if matches!(callee.as_ref(), Expr::Identifier { name, .. } if name == "Pair") {
                let field = |name: &str| fields.iter().find(|field| field.name == name);
                return Some(self.pair_argument(&field("first")?.value, &field("second")?.value));
            }
        }
        if let Some(field) = self.pair_field(expr) {
            return Some(field);
        }
        self.named_argument(&Self::output_name(expr)?)
    }

    /// Resolve a callable's lexical origin before looking up adapter effects.
    fn named_argument(&self, name: &str) -> Option<Edge> {
        let symbol = self.symbol_table.lookup(name)?;
        if !Self::carries_callable(&symbol.core_type) {
            return self.native_operation(name);
        }
        let position = symbol.source_location.start.offset;
        let graph = &self.context.output;
        if let Some(edge) = graph.aliases.get(&position) {
            return Some(edge.clone());
        }
        if let Some(&node) = graph.bindings.get(&position) {
            if graph.names.get(&node).map(String::as_str) == Some(name) {
                return Some(Edge::Local(node));
            }
        }
        if let Some(summary) = self
            .module_resolver
            .imported_effect(&self.current_module_path, name)
        {
            return Some(Edge::imported(summary));
        }
        if let Some(boundary) = self.native_operation(name) {
            return Some(boundary);
        }
        let export = self.output_export(name, symbol.source_location);
        if super::using_cleanup::produces_resource(&symbol.core_type)
            && export.and_then(blocking).is_none()
        {
            let factory = export.or_else(|| {
                self.module_resolver
                    .builtin_export(&self.current_module_path, name)
            })?;
            return Some(Edge::Acquisition(factory.to_owned()));
        }
        Some(Edge::native_value(export?))
    }

    /// Record a returned callable separately. Merely constructing or
    /// discarding its enclosing closure is not a call to its captured sink.
    pub(super) fn record_output_return(&mut self, expr: &Expr, position: usize, forwarded: bool) {
        if let (Some(owner), Some(edge)) = (
            self.symbol_table.current_function_span(),
            self.output_argument(expr),
        ) {
            let edge = projection::select(edge, forwarded.then_some(position));
            self.context
                .output
                .returned
                .entry((owner.start.offset, Output::Result(position)))
                .or_default()
                .insert(edge);
        }
    }

    /// Structural guard and destructuring bindings have no producer labels
    /// of their own. Keep the selected result's effect, not its siblings'.
    pub(super) fn record_projected_binding(
        &mut self,
        span: Span,
        expr: &Expr,
        position: Option<usize>,
        ty: &crate::type_system::types::CoreType,
    ) {
        if !Self::carries_callable(ty) {
            return;
        }
        let slot = span.start.offset;
        self.context.operations.labels.insert(slot, Vec::new());
        let projected = if let Expr::Loop { body, .. } = expr {
            self.break_result(body, position.unwrap_or_default())
        } else {
            self.output_argument(expr)
                .map(|edge| projection::select(edge, position))
        };
        if let Some(edge) = projected {
            self.context.output.aliases.insert(slot, edge);
        }
    }

    /// Keep an alias attached to its binding, not the local spelling.
    pub(super) fn record_output_alias(&mut self, binding: &crate::ast::LetBinding, expr: &Expr) {
        if let Expr::Lambda { span, .. } = *expr {
            let graph = &mut self.context.output;
            graph.names.insert(span.start.offset, binding.name.clone());
            graph
                .bindings
                .insert(binding.span.start.offset, span.start.offset);
        }
        // Even a known-safe initial value needs a symbolic slot: the next
        // loop iteration may reach an assignment to a blocking function.
        let initial = self
            .output_argument(expr)
            .unwrap_or_else(|| Edge::Alternatives(BTreeSet::new()));
        let slot = binding.span.start.offset;
        if self.symbol_table.current_function_span().is_none() && binding.type_annotation.is_some()
        {
            self.context
                .output
                .initializers
                .insert(slot, initial.clone());
        }
        self.context.output.aliases.insert(slot, initial);
    }

    /// A definite whole-binding assignment replaces the previous value.
    pub(super) fn record_output_assignment(&mut self, target: &Expr, value: &Expr) {
        let replacement = self
            .output_argument(value)
            .unwrap_or_else(|| Edge::alternatives([]));
        let Some((name, edge)) = self.assigned_root(target, replacement) else {
            return;
        };
        let Some(binding) = self
            .symbol_table
            .lookup(name)
            .map(|symbol| symbol.source_location.start.offset)
        else {
            return;
        };
        self.context.output.aliases.insert(binding, edge);
    }

    /// Capture each operand before evaluating the next: a later argument can
    /// replace a binding, but cannot retroactively change an earlier value.
    pub(super) fn snapshot_input(&self, inputs: &mut CallInputs, index: usize, expr: &Expr) {
        if matches!(expr, Expr::BorrowArgument { .. }) {
            return;
        }
        if let Some(edge) = self.output_argument(expr) {
            inputs.0.insert(index, edge);
            inputs.1.insert(index, self.eventual_labels(expr));
        }
    }

    /// Operands may themselves mutate the receiver. Apply the outer call's
    /// writes only after every nested call has returned.
    pub(super) fn finish_output_call(
        &mut self,
        callee: &Expr,
        args: &[Expr],
        mut inputs: CallInputs,
    ) {
        // Ref arguments pass storage, not values. Read their pointees at
        // callee entry, after any writes from evaluating later arguments.
        for (index, arg) in args.iter().enumerate() {
            if let Expr::BorrowArgument { target, .. } = arg {
                self.snapshot_input(&mut inputs, index, target);
            }
        }
        let CallInputs(mut actuals, labels) = inputs;
        let site = callee.node_id().0;
        if let Some(callback) = self.intrinsic_callback(callee, &mut actuals) {
            if let Some(owner) = self.effect_owner() {
                self.context
                    .output
                    .calls
                    .entry(owner.start.offset)
                    .or_default()
                    .insert(site, (callback, callee.span()));
            }
        }
        self.record_push(callee, &actuals);
        // Even ownerless module initializers need factory substitutions.
        if !actuals.is_empty() {
            self.context.output.arguments.insert(site, actuals);
        }
        self.apply_writebacks(callee, args, &labels);
    }

    /// Resolve aliases before choosing a replacement; never infer effects from
    /// a user function whose spelling happens to match a standard export.
    pub(super) fn record_output_call(
        &mut self,
        callee: &Expr,
        args: &[Expr],
    ) -> Result<(), TypeError> {
        let span = callee.span();
        let site = callee.node_id().0;
        let Some(owner) = self.effect_owner() else {
            return Ok(());
        };
        let id = owner.start.offset;
        let key = Self::output_name(callee)
            .filter(|key| self.symbol_table.lookup(key.as_ref()).is_some());
        if self.context.is_async {
            self.context.output.roots.insert(id);
        }
        let Some(key) = key else {
            if let Some(edge) = self.output_argument(callee) {
                self.context
                    .output
                    .calls
                    .entry(id)
                    .or_default()
                    .insert(site, (edge, span));
            }
            return Ok(());
        };
        let name = key.as_ref();
        let Some(symbol) = self.symbol_table.lookup(name) else {
            return Ok(());
        };
        let graph = &mut self.context.output;
        if graph.record_direct_target(symbol, id, site, span) {
            return Ok(());
        }
        // A cold body does not run now, but it will invoke its synchronous
        // arguments on a scheduler. Preserve the substitution even when a
        // named promise separates construction from observation.
        if let Some(edge) = graph.aliases.get(&symbol.source_location.start.offset) {
            graph
                .calls
                .entry(id)
                .or_default()
                .insert(site, (edge.clone(), span));
            return Ok(());
        }
        if let Some(&target) = graph.bindings.get(&symbol.source_location.start.offset) {
            if graph.names.get(&target).map(String::as_str) == Some(name) {
                graph
                    .calls
                    .entry(id)
                    .or_default()
                    .insert(site, (Edge::Local(target), span));
                return Ok(());
            }
        }
        if let Some(summary) = self
            .module_resolver
            .imported_effect(&self.current_module_path, name)
        {
            graph
                .calls
                .entry(id)
                .or_default()
                .insert(site, (Edge::imported(summary), span));
            return Ok(());
        }
        let Some(export) = self
            .output_export(name, symbol.source_location)
            .map(str::to_owned)
        else {
            return Ok(());
        };
        let submitted = self.context.output.workers.native(id, site, &export);
        let Some(replacement) = blocking(&export).filter(|_| !submitted) else {
            return Ok(());
        };
        if !self.context.is_async {
            self.context
                .output
                .sinks
                .entry(id)
                .or_insert(helper::Sink::Blocking(export));
            return Ok(());
        }
        Err(diagnostic(&export, replacement.help(&export, args), span))
    }
}

impl Remedy {
    /// Render a source-level edit, preserving the original arguments and
    /// the unsigned formatting of the width-specific synchronous helpers.
    fn help(self, export: &str, args: &[Expr]) -> String {
        match self {
            Self::Factory(replacement) => {
                let formatter = Formatter::with_defaults();
                let operands = args
                    .iter()
                    .map(|arg| formatter.print_expr(arg, 0))
                    .collect::<Vec<_>>()
                    .join(", ");
                let (extra, operands) = match export {
                    "print_uint16" | "print_uint32" | "print_uint64" => {
                        let converter =
                            format!("{}_to_string", export.trim_start_matches("print_"));
                        (
                            format!("import `{converter}` from `standard`, "),
                            format!("{converter}({operands})"),
                        )
                    }
                    _ => (String::new(), operands),
                };
                let family = match replacement {
                    "sleep_ms" => "InvalidDurationError",
                    "writer_flush_async" | "flush_standard_output_async" => "StdoutFlushErrors",
                    _ => "StdoutWriteErrors",
                };
                format!(
                    "{extra}import `{replacement}` from `standard.async` and use `propagate await {replacement}({operands})`; declare `{family}` or handle locally with `guard await`"
                )
            }
            Self::Outside(help) => help.to_owned(),
        }
    }
}
