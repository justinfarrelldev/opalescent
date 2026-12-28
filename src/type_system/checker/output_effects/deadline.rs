//! A deadline constrains execution, not argument evaluation. Resolve the
//! operation's frozen origin through factories first, then traverse the
//! actual async body with its arguments and captured bindings.
use super::Environment;
use super::{
    Arguments, BTreeMap, BTreeSet, Boundary, Edge, Graph, Span, TypeChecker, TypeError,
    helper_remedy,
};
use crate::ast::{AstNode, Expr};
use crate::type_system::errors::capability::CapabilityError;

/// Why a resolved native operation cannot promise cancellation once active.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub(super) enum NativeStop {
    /// Work submitted to the blocking pool without a trusted stop adapter.
    BlockingPool,
    /// An admitted output operation must finish draining its sink.
    OutputService,
}

impl NativeStop {
    /// Keep remedy selection independent of names on the witness path.
    const fn remedy(self) -> &'static str {
        match self {
            Self::BlockingPool => {
                "no trusted cancellation adapter is registered; remove the deadline or use isolated work with transferable inputs and results"
            }
            Self::OutputService => {
                "an active output write or flush cannot be interrupted; move output outside the deadline and await it separately"
            }
        }
    }
}

/// Constraints survive export. A linked provider's async bodies are not
/// local scheduler roots, but still terminate a cold factory projection.
#[derive(Debug, Default, Clone)]
pub(super) struct Deadlines {
    /// Constraint expressions grouped by enclosing callable.
    pub(super) checks: BTreeMap<usize, Vec<(Span, Edge)>>,
    /// Asynchronous implementations, including those in dependencies.
    pub(super) bodies: BTreeSet<usize>,
    /// `await` and `start` run the operand, not its eventual result.
    pub(super) activations: BTreeMap<usize, Vec<(Span, Edge)>>,
    /// Provider spans are not positions in the importing module.
    pub(super) imported: BTreeSet<usize>,
}

/// Keep a local call site for each distinct parameter substitution.
pub(super) type Contexts = BTreeMap<(usize, Environment), Option<Span>>;

impl Deadlines {
    /// Avoid cloning environments in unconstrained parts of the graph.
    pub(super) fn record(
        &self,
        contexts: &mut Contexts,
        node: usize,
        env: &Environment,
        caller: Span,
    ) {
        if self.checks.contains_key(&node) {
            contexts
                .entry((node, env.clone()))
                .or_insert_with(|| self.imported.contains(&node).then_some(caller));
        }
    }
}

/// One execution reached through either a projected value or a direct call.
pub(super) struct Invocation {
    /// Body, boundary or an equation that will resolve to one.
    pub(super) target: Edge,
    /// Arguments of the eventual invocation, not of the outer factory.
    pub(super) arguments: Arguments,
    /// Defining context of a closure.
    pub(super) captured: Environment,
    /// Names of any factories followed before reaching this body.
    pub(super) path: Vec<String>,
}

impl Invocation {
    /// Carry the acquisition policy of this specific call into the worklist.
    pub(super) fn scheduled(
        self,
        protected: bool,
    ) -> (Edge, Arguments, Environment, Vec<String>, bool) {
        (
            self.target,
            self.arguments,
            self.captured,
            self.path,
            protected,
        )
    }
}

impl TypeChecker {
    /// Queue removal is cancellable, but an admitted write or flush can
    /// wait indefinitely for the sink. This is independent of scheduler
    /// blocking: constructing or awaiting the operation is normally safe.
    pub(super) fn native_operation(&self, name: &str) -> Option<Edge> {
        let export = self
            .module_resolver
            .builtin_export(&self.current_module_path, name)?;
        match export {
            "run_blocking"
            | "print_async"
            | "println_async"
            | "print_text_async"
            | "terminal_draw_grid_async"
            | "flush_standard_output_async"
            | "writer_write_async"
            | "writer_flush_async" => Some(Edge::ColdNative(export.to_owned())),
            _ => None,
        }
    }

    /// Construction and activation need not share a caller or even a module.
    pub(in crate::type_system::checker) fn activate_operation(&mut self, operand: &Expr) {
        if let (Some(owner), Some(edge)) = (self.effect_owner(), self.output_argument(operand)) {
            self.context
                .output
                .deadlines
                .activations
                .entry(owner.start.offset)
                .or_default()
                .push((operand.span(), edge));
        }
    }

    /// Capture before the duration expression can mutate another binding.
    pub(in crate::type_system::checker) fn constrain_deadline(
        &mut self,
        operation: &Expr,
        span: Span,
    ) {
        if let (Some(owner), Some(edge)) = (self.effect_owner(), self.output_argument(operation)) {
            self.context
                .output
                .deadlines
                .checks
                .entry(owner.start.offset)
                .or_default()
                .push((span, edge));
        }
    }
}

impl Graph {
    /// Resolve each activated operation under this call's parameter bindings.
    pub(super) fn activations(
        &self,
        node: usize,
        environment: &Environment,
        path: &[String],
    ) -> Vec<(Invocation, Span)> {
        self.deadlines
            .activations
            .get(&node)
            .into_iter()
            .flatten()
            .flat_map(|&(span, ref edge)| {
                self.project(edge.clone(), None, environment.clone(), path.to_vec())
                    .into_iter()
                    .map(move |call| (call, span))
            })
            .collect()
    }

    /// Diagnose the scheduler-facing call, not every synchronous use.
    pub(super) fn root_diagnostics(&self, reached: &mut BTreeSet<usize>) -> Vec<TypeError> {
        let mut errors = Vec::new();
        let mut contexts = Contexts::new();
        for root in &self.roots {
            let calls =
                self.calls
                    .get(root)
                    .into_iter()
                    .flatten()
                    .map(|(&site, (target, span))| {
                        let mut captured = Environment::default();
                        let start = Invocation {
                            target: target.clone(),
                            arguments: captured.actuals(self, site),
                            captured,
                            path: Vec::new(),
                        };
                        (start, *span, self.protected_calls.contains(&site))
                    });
            let activations = self
                .activations(*root, &Environment::default(), &[])
                .into_iter()
                .map(|(call, span)| (call, span, false));
            for (start, span, protected) in calls.chain(activations) {
                let Some((mut path, boundary)) =
                    self.witness(start, protected, reached, Some((&mut contexts, span)))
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
                let path = path.join(" -> ");
                errors.push(match boundary {
                    Boundary::Uninterruptible(_) => continue,
                    Boundary::Unverified => CapabilityError::UnverifiedSchedulerCall {
                        path,
                        help: "recheck the dependency and its callers together, use a trusted runtime adapter, or move this work outside the scheduler",
                        span: TypeError::span_from_span(span),
                    }.into(),
                    Boundary::Unprotected => super::super::async_effects::invalid(span, &format!(
                        "{path}; resource acquisition requires a scoped close; use `using source = propagate open(...)` inside the helper"
                    )),
                    Boundary::Blocking => super::diagnostic(&sink, format!("{path}; {}", helper_remedy(&sink)), span),
                });
            }
        }
        errors.extend(self.deadline_diagnostics(contexts));
        errors
    }

    /// A direct deadline has no caller substitution. Higher-order helpers
    /// also need every reachable actual binding, including recursive calls.
    fn deadline_diagnostics(&self, mut contexts: Contexts) -> Vec<TypeError> {
        contexts.extend(
            self.roots
                .iter()
                .map(|&id| ((id, Environment::default()), None)),
        );
        let mut errors = Vec::new();
        let mut reported = BTreeSet::new();
        for ((owner, environment), caller) in contexts {
            for (index, &(span, ref operation)) in self
                .deadlines
                .checks
                .get(&owner)
                .into_iter()
                .flatten()
                .enumerate()
            {
                if reported.contains(&(owner, index)) {
                    continue;
                }
                for invocation in
                    self.project(operation.clone(), None, environment.clone(), Vec::new())
                {
                    let Some((path, boundary)) =
                        self.witness(invocation, false, &mut BTreeSet::new(), None)
                    else {
                        continue;
                    };
                    let (reason, help) = match boundary {
                        Boundary::Unverified => ("deadline cannot verify cancellation", "recheck this dependency with its callers or use a trusted cancellation adapter".to_owned()),
                        Boundary::Uninterruptible(kind) => ("deadline reaches uninterruptible native work", kind.remedy().to_owned()),
                        Boundary::Blocking => ("deadline reaches uninterruptible native work", helper_remedy(path.last().map_or("", String::as_str))),
                        Boundary::Unprotected => continue,
                    };
                    errors.push(
                        CapabilityError::UnsupportedDeadline {
                            reason,
                            help,
                            path: path.join(" -> "),
                            span: TypeError::span_from_span(caller.unwrap_or(span)),
                        }
                        .into(),
                    );
                    reported.insert((owner, index));
                    break;
                }
            }
        }
        errors
    }
}
