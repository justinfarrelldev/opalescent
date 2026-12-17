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
mod helper;
mod linking;
extern crate alloc;
use alloc::collections::{BTreeMap, BTreeSet, VecDeque};
mod projection;
mod writeback;

/// A normal result and a mutable argument may have the same ordinal.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
enum Output {
    /// Declared success position.
    Result(usize),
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
    /// Shared across export views but not subsequent checks.
    pub(in crate::type_system) revision: Revision,
    /// Canonical source identity, unaffected by relative import views.
    pub(in crate::type_system) provider: String,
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
            let (name, binding, body, params) = match decl {
                Decl::Function {
                    name,
                    span,
                    parameters,
                    ..
                } => (name, span, span, parameters),
                Decl::Let {
                    binding,
                    initializer: Expr::Lambda { span, params, .. },
                    ..
                } => (&binding.name, &binding.span, span, params),
                Decl::Let { binding, .. } if binding.type_annotation.is_some() => {
                    let slot = binding.span.start.offset;
                    graph.aliases.insert(slot, Edge::Forward(slot));
                    continue;
                }
                _ => continue,
            };
            graph.captures.module_bodies.insert(body.start.offset);
            graph.parameters(*body, params);
            graph.names.insert(body.start.offset, name.clone());
            graph
                .bindings
                .insert(binding.start.offset, body.start.offset);
        }
        graph
    }

    /// Inline lambdas and local bindings also have their own parameter
    /// identities. Never attribute a nested invocation to the outer body.
    pub(super) fn parameters(&mut self, body: Span, params: &[crate::ast::Parameter]) {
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

    /// Keep the equations intact. In particular, a returned callable can
    /// have both captured formals and its own independent argument list.
    pub(super) fn export(
        &self,
        interface: &mut crate::type_system::module_resolver::ModuleInterface,
    ) {
        let mut graph = self.clone();
        // Reachability is local to this compilation, not a property of the export.
        graph.scheduled.clear();
        graph.provider.clone_from(&interface.module_path);
        interface.effects = Some(crate::type_system::module_resolver::ModuleEffects(
            alloc::sync::Arc::new(graph),
        ));
    }

    /// A nested closure extends its defining substitution, not its caller's
    /// positional parameter space. Remove stale entries on recursive calls.
    fn bind_formals(&self, node: usize, arguments: &Arguments, environment: &mut Arguments) {
        for (index, &binding) in self.formals.get(&node).into_iter().flatten() {
            environment.remove(&binding);
            if let Some(actual) = arguments.get(index) {
                environment.insert(binding, actual.clone());
            }
        }
    }

    /// Bind a forwarded parameter against the current invocation only.
    fn actuals(&self, site: usize, outer: &Arguments) -> Arguments {
        self.arguments
            .get(&site)
            .into_iter()
            .flatten()
            .filter_map(|(&index, edge)| {
                edge.resolve(self, outer).map(|resolved| (index, resolved))
            })
            .collect()
    }

    /// Specialize the traversal, not the function. A recursive helper can
    /// visit the same declaration with a different concrete callback. When
    /// searching, stop at the first concrete witness in breadth-first order.
    fn witness(
        &self,
        root_site: usize,
        from: Edge,
        args: Arguments,
        reached: &mut BTreeSet<usize>,
    ) -> Option<(Vec<String>, Boundary)> {
        let mut seen = BTreeSet::new();
        let mut queue = VecDeque::from([(
            from,
            args,
            Arguments::new(),
            Vec::new(),
            self.protected_calls.contains(&root_site),
        )]);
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
                    if let Some(next) = edge.resolve(self, &environment) {
                        queue.push_back((next, arguments, environment, path, protected));
                    }
                }
                Edge::Formal(_) | Edge::Foreign(..) => {}
                Edge::Unverified(name) => {
                    path.push(name);
                    return Some((path, Boundary::Unverified));
                }
                Edge::Acquisition(name) => {
                    if !protected {
                        path.push(name);
                        return Some((path, Boundary::Unprotected));
                    }
                }
                Edge::Sink(sink) => {
                    path.push(sink);
                    return Some((path, Boundary::Blocking));
                }
                Edge::ResultOf(factory, site, position) => {
                    for (target, captured, witness) in
                        self.project(*factory, (site, position), environment, path)
                    {
                        queue.push_back((target, arguments.clone(), captured, witness, protected));
                    }
                }
                Edge::Local(node) => {
                    reached.insert(node);
                    self.bind_formals(node, &arguments, &mut environment);
                    path.push(
                        self.names
                            .get(&node)
                            .cloned()
                            .unwrap_or_else(|| "lambda".to_owned()),
                    );
                    if let Some(sink) = self.sinks.get(&node) {
                        let helper::Sink::Blocking(name) = sink else {
                            return Some((path, Boundary::Unprotected));
                        };
                        path.push(name.clone());
                        return Some((path, Boundary::Blocking));
                    }
                    for (&site, (target, _)) in self.calls.get(&node).into_iter().flatten() {
                        if let Some(next) = target.resolve(self, &environment) {
                            queue.push_back((
                                next,
                                self.actuals(site, &environment),
                                environment.clone(),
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

    /// Diagnose the scheduler-facing call, not every synchronous use.
    fn root_diagnostics(&self, reached: &mut BTreeSet<usize>) -> Vec<TypeError> {
        let mut errors = Vec::new();
        for root in &self.roots {
            let Some(edges) = self.calls.get(root) else {
                continue;
            };
            for (&site, (target, span)) in edges {
                let args = self.actuals(site, &Arguments::new());
                let Some((mut path, boundary)) = self.witness(site, target.clone(), args, reached)
                else {
                    continue;
                };
                let Some(sink) = path.last().cloned() else {
                    continue;
                };
                path.insert(
                    0,
                    self.names
                        .get(root)
                        .cloned()
                        .unwrap_or_else(|| "async callback".to_owned()),
                );
                if matches!(boundary, Boundary::Unverified) {
                    errors.push(TypeError::UnverifiedSchedulerCall {
                        path: path.join(" -> "),
                        help: "recheck the dependency and its callers together, use a trusted runtime adapter, or move this work outside the scheduler",
                        span: TypeError::span_from_span(*span),
                    });
                    continue;
                }
                if matches!(boundary, Boundary::Unprotected) {
                    errors.push(super::async_effects::invalid(*span, &format!(
                        "{}; resource acquisition requires a scoped close; use `using source = propagate open(...)` inside the helper", path.join(" -> ")
                    )));
                    continue;
                }
                let remedy = helper_remedy(&sink);
                errors.push(diagnostic(
                    &sink,
                    format!("{}; {remedy}", path.join(" -> ")),
                    *span,
                ));
            }
        }
        errors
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
            Expr::Identifier { name, .. } => Some(alloc::borrow::Cow::Borrowed(name)),
            Expr::Member { object, member, .. } => {
                let Expr::Identifier { name, .. } = object.as_ref() else {
                    return None;
                };
                Some(alloc::borrow::Cow::Owned(format!("{name}.{member}")))
            }
            _ => None,
        }
    }

    /// A conditional expression has statement-shaped arms.
    fn branch_argument(&self, arm: &crate::ast::Stmt) -> Option<Edge> {
        use crate::ast::Stmt;
        match arm {
            Stmt::Expression { expr, .. } => self.output_argument(expr),
            Stmt::Block { statements, .. } => self.branch_argument(statements.last()?),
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
        if let Expr::Parenthesized { ref expr, .. }
        | Expr::Unary {
            operator: crate::ast::UnaryOp::Await | crate::ast::UnaryOp::Start(_),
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
            return Some(Edge::alternatives(
                [
                    self.output_argument(subject),
                    self.branch_argument(else_branch),
                ]
                .into_iter()
                .flatten(),
            ));
        }
        if let Expr::If {
            then_branch,
            else_branch,
            ..
        } = expr
        {
            let candidates = [
                self.branch_argument(then_branch),
                else_branch
                    .as_deref()
                    .and_then(|other| self.branch_argument(other)),
            ];
            return Some(Edge::alternatives(candidates.into_iter().flatten()));
        }
        self.named_argument(&Self::output_name(expr)?)
    }

    /// Resolve a callable's lexical origin before looking up adapter effects.
    fn named_argument(&self, name: &str) -> Option<Edge> {
        let symbol = self.symbol_table.lookup(name)?;
        if !Self::carries_callable(&symbol.core_type) {
            return None;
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
        let export = export?;
        blocking(export)?;
        Some(Edge::Sink(export.to_owned()))
    }

    /// Record a returned callable separately. Merely constructing or
    /// discarding its enclosing closure is not a call to its captured sink.
    pub(super) fn record_output_return(&mut self, expr: &Expr, position: usize, forwarded: bool) {
        if let (Some(owner), Some(mut edge)) = (
            self.symbol_table.current_function_span(),
            self.output_argument(expr),
        ) {
            if forwarded {
                if let Edge::ResultOf(_, _, Output::Result(index)) = &mut edge {
                    *index = position;
                }
            }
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
            self.output_argument(expr).map(|mut edge| {
                if let (Some(field), Edge::ResultOf(_, _, Output::Result(index))) =
                    (position, &mut edge)
                {
                    *index = field;
                }
                edge
            })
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
        let mut root = target;
        while let Expr::Index { object, .. } = root {
            root = object;
        }
        let Expr::Identifier { name, .. } = root else {
            return;
        };
        let Some(binding) = self
            .symbol_table
            .lookup(name)
            .map(|symbol| symbol.source_location.start.offset)
        else {
            return;
        };
        // An indexed write replaces one element, not the whole array. Other
        // indices may still contain any of the earlier callable values.
        let replacement = self.output_argument(value);
        let edge = if matches!(target, Expr::Index { .. }) {
            Edge::alternatives(self.output_argument(root).into_iter().chain(replacement))
        } else {
            replacement.unwrap_or_else(|| Edge::Alternatives(BTreeSet::new()))
        };
        self.context.output.aliases.insert(binding, edge);
    }

    /// Array methods are resolved against `[t]`, not the receiver spelling.
    /// A real imported function with the same name has its own summary.
    fn intrinsic_member<'ast>(&self, callee: &'ast Expr) -> Option<(&'ast Expr, &'ast str)> {
        let Expr::Member { object, member, .. } = callee else {
            return None;
        };
        if Self::output_name(callee)
            .is_some_and(|key| self.symbol_table.lookup(key.as_ref()).is_some())
        {
            return None;
        }
        Some((object, member))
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
            if let Some(owner) = self.symbol_table.current_function_span() {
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
        let Some(owner) = self.symbol_table.current_function_span() else {
            return Ok(());
        };
        let id = owner.start.offset;
        let indirect = if Self::output_name(callee).is_none() {
            self.output_argument(callee)
        } else {
            None
        };
        let graph = &mut self.context.output;
        if self.context.is_async {
            graph.roots.insert(id);
        }
        let Some(key) = Self::output_name(callee) else {
            if let Some(edge) = indirect {
                graph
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
        let Some(replacement) = blocking(&export) else {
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
