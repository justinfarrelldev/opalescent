//! Effects which are valid in ordinary synchronous code but require a
//! different lowering or ownership contract when reached from a task.
use super::TypeChecker;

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
        if let Some(owner) = self.symbol_table.current_function_span() {
            self.context
                .output
                .sinks
                .entry(owner.start.offset)
                .or_insert(effect);
        }
    }
}
