//! Missing scheduler evidence and unsupported deadlines require different fixes.
use miette::{Diagnostic, SourceSpan};
use thiserror::Error;

/// A call path lacks evidence required by its execution context.
#[derive(Error, Debug, Clone, PartialEq, Eq, Diagnostic)]
pub enum CapabilityError {
    /// An imported call lacks evidence for execution on a scheduler worker.
    #[error("unverified scheduler and cancellation effects: {path}")]
    #[diagnostic(code(opalescent::type_system::unknown_effects), help("{help}"))]
    UnverifiedSchedulerCall {
        /// Dependency chain through the first unknown boundary.
        path: String,
        /// How to establish or avoid the required proof.
        help: &'static str,
        /// Local call that requires the missing proof.
        #[label("cannot verify this call on the scheduler")]
        span: SourceSpan,
    },
    /// The wrapped operation lacks a verified path to quiescence.
    #[error("{reason}: {path}")]
    #[diagnostic(code(opalescent::type_system::unsupported_deadline), help("{help}"))]
    UnsupportedDeadline {
        /// Distinguish missing evidence from known uninterruptible work.
        reason: &'static str,
        /// Names from the cold operation through the boundary.
        path: String,
        /// Remedy for this particular boundary.
        help: String,
        /// Local deadline or the caller supplying the operation.
        #[label("cannot establish cancellation for this deadline")]
        span: SourceSpan,
    },
}
