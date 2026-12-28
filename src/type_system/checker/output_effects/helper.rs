//! Effects which are valid in ordinary synchronous code but require a
//! different lowering or ownership contract when reached from a task.
use super::{OUTSIDE, Remedy, Span, TypeChecker, TypeError, blocking, deadline::NativeStop};

/// Different evidence requires different remediation at the root call.
pub(super) enum Boundary {
    /// Known synchronous operation.
    Blocking,
    /// Scheduler-safe service without an active cancellation adapter.
    Uninterruptible(NativeStop),
    /// Missing dependency summary.
    Unverified,
    /// Missing cancellation-safe resource registration.
    Unprotected,
}

/// Native cancellation is checked only on the activated deadline path.
pub(super) fn boundary(
    edge: &super::Edge,
    protected: bool,
    constrained: bool,
) -> Option<(String, Boundary)> {
    use super::Edge;
    match edge {
        Edge::Unverified(name) => Some((name.clone(), Boundary::Unverified)),
        Edge::Sink(name) => Some((name.clone(), Boundary::Blocking)),
        Edge::Acquisition(name) if !protected => Some((name.clone(), Boundary::Unprotected)),
        Edge::Uninterruptible(name, kind) if constrained => {
            Some((name.clone(), Boundary::Uninterruptible(*kind)))
        }
        _ => None,
    }
}

/// At an indirect call the original operands belong to the helper, not the caller.
pub(super) fn helper_remedy(sink: &str) -> String {
    match blocking(sink) {
        Some(Remedy::Factory(name)) => format!("move output to the async caller or make the helper async and use `{name}` from `standard.async`"),
        Some(Remedy::Outside(help)) => help.to_owned(),
        None if sink == POLLING => "make the polling helper async and await it, or move the assertion into the async callback".to_owned(),
        None => OUTSIDE.to_owned(),
    }
}

/// Use the same sink name and remedy for direct and transitive effects.
pub(super) fn diagnostic(name: &str, help: String, span: Span) -> TypeError {
    let message = match blocking(name) {
        Some(Remedy::Factory(replacement)) => {
            format!("`{name}` can block in async code; use `{replacement}` instead")
        }
        _ => format!("`{name}` can block in async code"),
    };
    TypeError::BlockingAsyncCall {
        message,
        help,
        span: TypeError::span_from_span(span),
    }
}

/// Statement witnesses cannot collide with a callable export.
pub(super) const POLLING: &str = "expect eventually";

/// Retain the reason for rejecting the helper through module linking.
#[derive(Clone, Debug)]
pub(super) enum Sink {
    /// A synchronous call or polling assertion that may block.
    Blocking(String),
    /// A stop could strand a successfully acquired resource.
    Unprotected,
}

impl TypeChecker {
    /// Direct async assertions already suspend via the scheduler.
    pub(in crate::type_system::checker) fn record_polling_effect(&mut self) {
        if !self.context.is_async {
            self.record_helper_effect(Sink::Blocking(POLLING.to_owned()));
        }
    }

    /// Ordinary synchronous code can manage an acquisition manually, but
    /// a scheduler-reachable helper may be stopped at its next checkpoint.
    pub(in crate::type_system::checker) fn record_unprotected_acquisition(&mut self) {
        self.record_helper_effect(Sink::Unprotected);
    }

    /// Keep one witness per body, including when exported through a module.
    fn record_helper_effect(&mut self, effect: Sink) {
        if let Some(owner) = self.effect_owner() {
            self.context
                .output
                .sinks
                .entry(owner.start.offset)
                .or_insert(effect);
        }
    }
}
