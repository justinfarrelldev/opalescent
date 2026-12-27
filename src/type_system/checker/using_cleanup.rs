//! `using` cleanup registration and statement type checking.

extern crate alloc;

use super::helpers::type_mismatch_error;
use crate::ast::{AstNode, BorrowKind, Expr, LetBinding, Stmt, Type};
use crate::token::Span;
use crate::type_system::checker::TypeChecker;
use crate::type_system::errors::TypeError;
use crate::type_system::symbol_table::{SymbolInfo, SymbolType, Visibility};
use crate::type_system::types::CoreType;
use alloc::{format, vec::Vec};

/// One compiler-visible cleanup-authority transfer result.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct CleanupAuthorityTransfer {
    /// Operation whose cleanup-only result transfers authority.
    operation: &'static str,
    /// Nominal error family that carries the transfer result.
    error_family: &'static str,
    /// Exact variant that transfers cleanup authority.
    variant: &'static str,
}

/// One compiler-visible affine resource cleanup registration.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct CleanupRegistration {
    /// Registered affine resource type name.
    resource_type: &'static str,
    /// Declared cleanup operation name.
    cleanup_operation: &'static str,
    /// Nominal cleanup error families.
    cleanup_errors: &'static [&'static str],
    /// Optional exact cleanup-authority transfer result.
    transfer: Option<CleanupAuthorityTransfer>,
}

/// One active compiler-owned cleanup obligation for a scoped `using` binding.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct UsingCleanupObligation {
    /// Binding whose resource owns the cleanup obligation.
    binding_name: String,
    /// Declared cleanup operation that can consume this obligation.
    cleanup_operation: &'static str,
    /// Optional exact cleanup-authority transfer result.
    transfer: Option<CleanupAuthorityTransfer>,
    /// Whether successful explicit close already consumed the obligation.
    consumed: bool,
}

/// The exact Task 14 compiler-visible cleanup registry.
const CLEANUP_REGISTRATIONS: &[CleanupRegistration] = &[
    CleanupRegistration {
        resource_type: crate::type_system::async_types::files::READER,
        cleanup_operation: "file_close",
        cleanup_errors: &["ReadFailureError"],
        transfer: None,
    },
    CleanupRegistration {
        resource_type: crate::type_system::async_types::files::WRITER,
        cleanup_operation: "file_close",
        cleanup_errors: &["WriteFailureError"],
        transfer: None,
    },
    CleanupRegistration {
        resource_type: crate::type_system::async_types::DOWNLOAD,
        cleanup_operation: "download_close",
        cleanup_errors: &[],
        transfer: None,
    },
    CleanupRegistration {
        resource_type: crate::type_system::async_types::HTTP_WRITER,
        cleanup_operation: "http_abort",
        cleanup_errors: &[],
        transfer: None,
    },
    CleanupRegistration {
        resource_type: crate::type_system::async_types::HTTP_SERVER,
        cleanup_operation: "tcp_close",
        cleanup_errors: &["TcpCloseError"],
        transfer: None,
    },
    CleanupRegistration {
        resource_type: crate::type_system::async_types::TCP_LISTENER,
        cleanup_operation: "tcp_close",
        cleanup_errors: &["TcpCloseError"],
        transfer: None,
    },
    CleanupRegistration {
        resource_type: crate::type_system::async_types::TCP_CONNECTION,
        cleanup_operation: "tcp_close",
        cleanup_errors: &["TcpCloseError"],
        transfer: None,
    },
    CleanupRegistration {
        resource_type: "TaskGroup",
        cleanup_operation: "task_group_close",
        cleanup_errors: &[],
        transfer: None,
    },
    CleanupRegistration {
        resource_type: "SystemWaitSet",
        cleanup_operation: "system_wait_set_drop",
        cleanup_errors: &[],
        transfer: None,
    },
    CleanupRegistration {
        resource_type: "SystemOwnedWaitRegistration",
        cleanup_operation: "system_owned_wait_registration_drop",
        cleanup_errors: &[],
        transfer: None,
    },
    CleanupRegistration {
        resource_type: "ProcessControlSource",
        cleanup_operation: "process_control_source_drop",
        cleanup_errors: &[],
        transfer: None,
    },
    CleanupRegistration {
        resource_type: "MonotonicTimer",
        cleanup_operation: "monotonic_timer_drop",
        cleanup_errors: &[],
        transfer: None,
    },
    CleanupRegistration {
        resource_type: "CancellationSource",
        cleanup_operation: "cancellation_source_drop",
        cleanup_errors: &[],
        transfer: None,
    },
    CleanupRegistration {
        resource_type: "TerminalSession",
        cleanup_operation: "terminal_session_close_sync",
        cleanup_errors: &["TerminalSessionRestoreError"],
        transfer: Some(CleanupAuthorityTransfer {
            operation: "terminal_session_close_sync",
            error_family: "TerminalSessionRestoreError",
            variant: "CloseRestorePending",
        }),
    },
    CleanupRegistration {
        resource_type: "TerminalChordRouter",
        cleanup_operation: "terminal_chord_router_drop",
        cleanup_errors: &[],
        transfer: None,
    },
    CleanupRegistration {
        resource_type: "EditorChordRuntime",
        cleanup_operation: "editor_chord_runtime_close",
        cleanup_errors: &[],
        transfer: None,
    },
    CleanupRegistration {
        resource_type: "TerminalTestScenario",
        cleanup_operation: "terminal_test_scenario_drop",
        cleanup_errors: &[],
        transfer: None,
    },
    CleanupRegistration {
        resource_type: "TerminalTestBackendActivation",
        cleanup_operation: "terminal_test_backend_activation_drop",
        cleanup_errors: &[],
        transfer: None,
    },
    #[cfg(test)]
    CleanupRegistration {
        resource_type: "TerminalAggregateFixture",
        cleanup_operation: "terminal_aggregate_fixture_close",
        cleanup_errors: &[],
        transfer: None,
    },
];

/// Recognize concrete acquisition callbacks even when the receiving
/// helper erases the return type behind a generic parameter.
pub(super) fn produces_resource(ty: &CoreType) -> bool {
    matches!(*ty, CoreType::Function { ref return_types, .. } if return_types.iter().any(|result| direct_resource_type_name(result).and_then(cleanup_registration).is_some()))
}

/// Exact acquisition expression allowed to transfer a close obligation.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Acquisition {
    /// Synchronous construction at the registration site.
    Immediate(crate::ast::NodeId),
    /// A cold producer directly observed by `using … = propagate await …`.
    Awaited(crate::ast::NodeId),
}

/// Resource-producing promises cannot be moved to a parameter, even in
/// a separately checked provider where the construction site isn't visible.
/// Passing a *factory* remains valid: it can be called directly in `using`.
pub(super) fn acquisition_operation(ty: &CoreType) -> bool {
    crate::type_system::async_types::outcome(ty).is_some_and(|(success, _)| {
        contains_resource(success) || success.iter().any(acquisition_operation)
    })
}

/// Compare each specialized operation with the authority visible at its
/// declaration. A generic input unrelated to a concrete resource result
/// does not prevent the body from registering its known close action.
pub(super) fn hidden_authority(
    checker: &TypeChecker,
    declared: &CoreType,
    actual: &CoreType,
) -> Option<&'static str> {
    use crate::type_system::async_types;
    match (declared, actual) {
        (
            &CoreType::Function {
                parameters: ref inputs,
                return_types: ref results,
                ..
            },
            &CoreType::Function {
                ref parameters,
                ref return_types,
                ..
            },
        ) => {
            let mut before = results.clone();
            let mut after = return_types.clone();
            async_types::construct(&mut before);
            async_types::construct(&mut after);
            inputs
                .iter()
                .zip(parameters)
                .chain(before.iter().zip(&after))
                .find_map(|(left, right)| hidden_authority(checker, left, right))
        }
        _ if acquisition_operation(actual) && !acquisition_operation(declared) => Some(
            "a generic callback cannot hide a resource acquisition; use a concrete factory and `using source = propagate await open(...)` directly",
        ),
        (&CoreType::Variable(_), _) if checker.contains_endpoint(actual) => Some(
            "a generic callback cannot copy a channel endpoint; declare its full endpoint type",
        ),
        (&CoreType::Array(ref left), &CoreType::Array(ref right)) => {
            hidden_authority(checker, left, right)
        }
        (
            &CoreType::Generic {
                type_args: ref left,
                ..
            },
            &CoreType::Generic {
                type_args: ref right,
                ..
            },
        ) => left
            .iter()
            .zip(right)
            .find_map(|(a, b)| hidden_authority(checker, a, b)),
        _ => None,
    }
}

/// Follow only constructed operations. A factory is a callable, not an
/// outstanding acquisition, even when its result needs a registered close.
pub(super) fn contains_resource(fields: &[CoreType]) -> bool {
    fields.iter().any(|ty| {
        direct_resource_type_name(ty)
            .and_then(cleanup_registration)
            .is_some()
    })
}

/// Grant authority only to the outer call, never its arguments or a
/// nested timeout. The registration form is independent of packet layout.
fn acquisition_site(expr: &Expr) -> Option<Acquisition> {
    let call = match *expr {
        Expr::Propagate { ref call, .. } => call.as_ref(),
        _ => expr,
    };
    let (direct, awaited) = match *call {
        Expr::Unary {
            operator: crate::ast::UnaryOp::Await,
            ref operand,
            ..
        } if matches!(*expr, Expr::Propagate { .. }) => (operand.as_ref(), true),
        _ => (call, false),
    };
    let Expr::Call { ref callee, .. } = *direct else {
        return None;
    };
    let id = callee.direct_callee().node_id();
    Some(if awaited {
        Acquisition::Awaited(id)
    } else {
        Acquisition::Immediate(id)
    })
}

impl TypeChecker {
    /// A manual pair is one semantic statement. Skip only comments between
    /// its two parts; no fallible argument, dynamic callee or await is legal.
    pub(super) fn check_sequence_item(
        &mut self,
        stmt: &Stmt,
        remaining: &mut core::slice::Iter<'_, Stmt>,
        expected_return: Option<&[CoreType]>,
    ) -> Result<(), TypeError> {
        let Stmt::Let {
            ref binding,
            initializer: Some(ref expr),
            ..
        } = *stmt
        else {
            return self.type_check_stmt_with_return(stmt, expected_return);
        };
        let mut lookahead = remaining.clone();
        let following = lookahead.find(|statement| !matches!(**statement, Stmt::Comment { .. }));
        let Some(&Stmt::Defer {
            expr:
                Expr::Call {
                    ref callee,
                    ref args,
                    generic_args: None,
                    ..
                },
            span,
            ..
        }) = following
        else {
            return self.type_check_stmt_with_return(stmt, expected_return);
        };
        let Some((alias, crate::type_system::async_types::Consumer::Close(close))) =
            self.consumer(callee)
        else {
            return self.type_check_stmt_with_return(stmt, expected_return);
        };
        if alias == binding.name {
            // The declaration shadows the import before the defer executes.
            return self.type_check_stmt_with_return(stmt, expected_return);
        }
        let invalid = || {
            super::async_effects::invalid(
                span,
                "a registered close requires immediate `defer` of the exact acquired handle; prefer `using`",
            )
        };
        let Some(site @ Acquisition::Immediate(_)) = acquisition_site(expr) else {
            return Err(invalid());
        };
        if !matches!(args[..], [Expr::Identifier { ref name, .. }] if *name == binding.name) {
            return Err(invalid());
        }
        let previous = self.context.operations.acquisition.replace(site);
        let checked = self.type_check_let_statement(binding, Some(expr));
        self.context.operations.acquisition = previous;
        checked?;
        // A guard nested in an argument can publish a binding before the defer.
        if self.consumer(callee)
            != Some((
                alias.clone(),
                crate::type_system::async_types::Consumer::Close(close),
            ))
        {
            return Err(invalid());
        }
        let owner = self
            .symbol_table_mut()
            .lookup_mut(&binding.name)
            .ok_or_else(invalid)?;
        let registered = direct_resource_type_name(&owner.core_type)
            .and_then(cleanup_registration)
            .ok_or_else(invalid)?;
        if registered.cleanup_operation != close || !registered.cleanup_errors.is_empty() {
            return Err(invalid());
        }
        owner.read_count = owner.read_count.saturating_add(1);
        let marker = self
            .symbol_table_mut()
            .lookup_mut(&alias)
            .ok_or_else(invalid)?;
        marker.read_count = marker.read_count.saturating_add(1);
        self.protect_close_owner(&binding.name);
        *remaining = lookahead;
        Ok(())
    }

    /// Only the lexical owner can accept a registered close obligation.
    pub(super) fn check_acquisition_site(
        &mut self,
        callee: &Expr,
        results: &[CoreType],
        span: Span,
    ) -> Result<(), TypeError> {
        for result in results {
            let outcome = crate::type_system::async_types::outcome(result);
            let awaited = outcome.is_some();
            let fields =
                outcome.map_or_else(|| core::slice::from_ref(result), |(success, _)| success);
            if fields.iter().any(acquisition_operation) {
                return Err(super::async_effects::invalid(
                    span,
                    "resource acquisition cannot be nested inside another operation; pass the factory and use `using source = propagate await open(...)` directly",
                ));
            }
            if !contains_resource(fields) {
                continue;
            }
            let id = callee.direct_callee().node_id();
            let (required, form) = if awaited {
                (Acquisition::Awaited(id), "using source = propagate await")
            } else {
                (Acquisition::Immediate(id), "using source = propagate")
            };
            if self.context.operations.acquisition == Some(required) {
                self.context.output.protected_calls.insert(id.0);
            } else {
                if !awaited && !self.context.is_async {
                    self.record_unprotected_acquisition();
                    continue;
                }
                return Err(super::async_effects::invalid(
                    span,
                    &format!(
                        "resource acquisition requires a scoped close; use `{form} open(...)` directly"
                    ),
                ));
            }
        }
        Ok(())
    }

    /// The registration form always includes `propagate`. An infallible
    /// acquisition forwards no errors and needs no enclosing error clause.
    /// Keep that exception local: nested operands use ordinary checking.
    fn check_using_value(&mut self, acquisition: &Expr) -> Result<CoreType, TypeError> {
        let Expr::Propagate {
            ref call,
            span,
            cause: None,
            ..
        } = *acquisition
        else {
            return self.type_check_expr(acquisition);
        };
        let Expr::Unary {
            operator: crate::ast::UnaryOp::Await,
            ref operand,
            span: wait,
            ..
        } = **call
        else {
            return self.type_check_expr(acquisition);
        };
        if matches!(
            self.context.operations.acquisition,
            Some(Acquisition::Awaited(_))
        ) {
            let shape = self.await_shape(operand, wait)?;
            let &[ref value] = shape.success_types.as_slice() else {
                return Err(TypeError::ArityMismatch {
                    expected: 1,
                    found: shape.success_types.len(),
                    span: TypeError::span_from_span(wait),
                });
            };
            if !shape.error_types.is_empty() {
                self.ensure_propagate_error_types_allowed(call, &shape.error_types, span)?;
            }
            return Ok(value.clone());
        }
        self.type_check_expr(acquisition)
    }

    /// Type-check a scoped affine `using` statement.
    pub(super) fn type_check_using_statement(
        &mut self,
        stmt: &Stmt,
        expected_return: Option<&[CoreType]>,
    ) -> Result<(), TypeError> {
        let &Stmt::Using {
            ref binding,
            ref acquisition,
            ref body,
            span,
            ..
        } = stmt
        else {
            return Err(TypeError::ConstraintSolvingFailed {
                reason: "internal checker error: expected using statement".to_owned(),
                span: TypeError::span_from_span(stmt.span()),
            });
        };

        let site = acquisition_site(acquisition);
        let previous = core::mem::replace(&mut self.context.operations.acquisition, site);
        let checked = self.check_using_value(acquisition);
        self.context.operations.acquisition = previous;
        let acquisition_type = checked?;
        let binding_type =
            self.reconcile_using_binding_type(binding, acquisition, acquisition_type)?;
        let registration = self.cleanup_registration_for_using(&binding_type, span)?;
        self.ensure_using_cleanup_errors_allowed(registration, span)?;
        if !matches!(site, Some(Acquisition::Awaited(_))) {
            self.check_value_escape(
                acquisition,
                &binding_type,
                "escape through using acquisition",
                true,
            )?;
        }

        self.push_using_cleanup_obligation(binding.name.clone(), registration);
        let result = self.within_new_scope(|checker| {
            checker.register_using_owner_binding(binding, binding_type.clone());
            if registration.resource_type == "TaskGroup" {
                return checker.check_group_scope(binding, acquisition, body, expected_return);
            }
            checker.type_check_stmt_with_return(body.as_ref(), expected_return)
        });
        let _obligation = self.context.using_cleanup_obligations.pop();
        result
    }

    /// Reconcile an optional `using` binding annotation with its acquisition type.
    fn reconcile_using_binding_type(
        &self,
        binding: &LetBinding,
        acquisition: &Expr,
        acquisition_type: CoreType,
    ) -> Result<CoreType, TypeError> {
        let Some(annotation) = binding.type_annotation.as_ref() else {
            return Ok(acquisition_type);
        };
        let annotated_type = using_annotation_to_core_type(self, annotation)?;
        if self.types_compatible(&annotated_type, &acquisition_type) {
            return Ok(annotated_type);
        }
        Err(type_mismatch_error(
            &annotated_type,
            Some(annotation.span()),
            &acquisition_type,
            acquisition.span(),
        ))
    }

    /// Find the cleanup registration for a direct affine resource type.
    fn cleanup_registration_for_using(
        &self,
        core_type: &CoreType,
        span: Span,
    ) -> Result<&'static CleanupRegistration, TypeError> {
        if !self.core_type_contains_affine_resource(core_type) {
            return Err(TypeError::ConstraintSolvingFailed {
                reason: format!(
                    "using acquisition must produce an affine resource, found {core_type}"
                ),
                span: TypeError::span_from_span(span),
            });
        }
        let Some(resource_name) = direct_resource_type_name(core_type) else {
            return Err(TypeError::ConstraintSolvingFailed {
                reason: format!(
                    "using acquisition type {core_type} contains affine state but has no direct cleanup registration"
                ),
                span: TypeError::span_from_span(span),
            });
        };
        cleanup_registration(resource_name).ok_or_else(|| TypeError::ConstraintSolvingFailed {
            reason: format!(
                "affine resource '{resource_name}' has no declared using cleanup registration"
            ),
            span: TypeError::span_from_span(span),
        })
    }

    /// Ensure cleanup errors are covered by the enclosing function's `errors` clause.
    fn ensure_using_cleanup_errors_allowed(
        &mut self,
        registration: &CleanupRegistration,
        span: Span,
    ) -> Result<(), TypeError> {
        let cleanup_errors = registration.cleanup_error_types();
        if self.native_current_callback_infers_errors() {
            self.record_escaping_error_types(&cleanup_errors);
            return Ok(());
        }
        if cleanup_errors.is_empty() {
            return Ok(());
        }
        let current_fn_error_types = match self.symbol_table().current_function_error_types() {
            Some(&[]) | None => {
                return Err(TypeError::PropagateOutsideErrorFunction {
                    span: TypeError::span_from_span(span),
                });
            }
            Some(errors) => errors.to_vec(),
        };
        let cleanup_errors_are_allowed = cleanup_errors.iter().all(|cleanup_error| {
            current_fn_error_types.iter().any(|declared_error| {
                Self::declared_error_type_covers(cleanup_error, declared_error)
            })
        });
        if cleanup_errors_are_allowed {
            self.record_escaping_error_types(&cleanup_errors);
            return Ok(());
        }
        Err(self.propagate_error_mismatch(
            &current_fn_error_types,
            cleanup_errors.as_slice(),
            span,
            span,
        ))
    }

    /// Push one active cleanup obligation for a `using` binding.
    fn push_using_cleanup_obligation(
        &mut self,
        binding_name: String,
        registration: &'static CleanupRegistration,
    ) {
        self.context
            .using_cleanup_obligations
            .push(UsingCleanupObligation {
                binding_name,
                cleanup_operation: registration.cleanup_operation,
                transfer: registration.transfer,
                consumed: false,
            });
    }

    /// Record successful explicit cleanup if `call` is the registered operation for a live obligation.
    pub(super) fn consume_using_cleanup_obligation_after_success(&mut self, call: &Expr) {
        let Expr::Call {
            ref callee,
            ref args,
            ..
        } = *call
        else {
            return;
        };
        let Some(operation_name) = cleanup_operation_name(callee.as_ref()) else {
            return;
        };
        let Some(binding_name) = cleanup_mutable_ref_binding(args.as_slice()) else {
            return;
        };
        if let Some(obligation) = self
            .context
            .using_cleanup_obligations
            .iter_mut()
            .rev()
            .find(|obligation| obligation.binding_name == binding_name)
        {
            if obligation.cleanup_operation == operation_name {
                obligation.consumed = true;
            }
        }
    }

    /// Return whether a cleanup result is the exact registered authority transfer.
    fn cleanup_result_transfers_authority(
        &self,
        binding_name: &str,
        operation: &str,
        error_family: &str,
        variant: &str,
    ) -> bool {
        self.context
            .using_cleanup_obligations
            .iter()
            .rev()
            .find(|obligation| obligation.binding_name == binding_name)
            .and_then(|obligation| obligation.transfer)
            .is_some_and(|transfer| {
                transfer.operation == operation
                    && transfer.error_family == error_family
                    && transfer.variant == variant
            })
    }

    /// Return whether `call` can produce a registered cleanup-authority transfer result.
    pub(super) fn call_has_registered_cleanup_authority_transfer(&self, call: &Expr) -> bool {
        let Expr::Call {
            ref callee,
            ref args,
            ..
        } = *call
        else {
            return false;
        };
        let Some(operation_name) = cleanup_operation_name(callee.as_ref()) else {
            return false;
        };
        let Some(binding_name) = cleanup_mutable_ref_binding(args.as_slice()) else {
            return false;
        };
        self.context
            .using_cleanup_obligations
            .iter()
            .rev()
            .find(|obligation| obligation.binding_name == binding_name)
            .and_then(|obligation| obligation.transfer)
            .is_some_and(|transfer| {
                self.cleanup_result_transfers_authority(
                    binding_name,
                    operation_name,
                    transfer.error_family,
                    transfer.variant,
                )
            })
    }

    /// Register the scoped owner binding introduced by `using`.
    fn register_using_owner_binding(&mut self, binding: &LetBinding, core_type: CoreType) {
        let symbol_type = if binding.is_mutable {
            SymbolType::Variable
        } else {
            SymbolType::Constant
        };
        if matches!(core_type, CoreType::Generic { ref name, .. } if matches!(name.as_str(), crate::type_system::async_types::files::READER | crate::type_system::async_types::files::WRITER | crate::type_system::async_types::TCP_CONNECTION | crate::type_system::async_types::TCP_LISTENER | crate::type_system::async_types::HTTP_SERVER | crate::type_system::async_types::HTTP_WRITER | crate::type_system::async_types::DOWNLOAD))
        {
            self.context
                .operations
                .sockets
                .owners
                .insert(binding.span.start.offset);
        }
        self.clear_binding_ownership(binding.name.as_str());
        self.register_owner_binding_if_affine(binding.name.clone(), &core_type, binding.span);
        self.protect_close_owner(&binding.name);
        self.symbol_table.register(SymbolInfo {
            name: binding.name.clone(),
            symbol_type,
            core_type,
            visibility: Visibility::Private,
            source_location: binding.span,
            is_let_binding: true,
            is_mutable: binding.is_mutable,
            read_count: 0,
            is_pure: false,
        });
    }
}

impl CleanupRegistration {
    /// Convert cleanup error family names to nominal core types.
    fn cleanup_error_types(&self) -> Vec<CoreType> {
        self.cleanup_errors
            .iter()
            .map(|error| CoreType::Generic {
                name: (*error).to_owned(),
                type_args: Vec::new(),
            })
            .collect()
    }
}

/// Resolve a `using` binding annotation into a core type.
fn using_annotation_to_core_type(
    checker: &TypeChecker,
    annotation: &Type,
) -> Result<CoreType, TypeError> {
    match checker.native_annotation_type(annotation) {
        Ok(core_type) => Ok(core_type),
        Err(TypeError::TypeNotFound { type_name, .. }) => Ok(CoreType::Generic {
            name: type_name,
            type_args: Vec::new(),
        }),
        Err(other) => Err(other),
    }
}

/// Extract a called operation name from a direct or module-qualified callee.
fn cleanup_operation_name(callee: &Expr) -> Option<&str> {
    match *callee {
        Expr::Identifier { ref name, .. } => Some(name.as_str()),
        Expr::Member { ref member, .. } => Some(member.as_str()),
        _ => None,
    }
}

/// Extract the binding name from a cleanup operation's `mutable ref` argument.
fn cleanup_mutable_ref_binding(args: &[Expr]) -> Option<&str> {
    let Expr::BorrowArgument {
        ref target,
        borrow_kind: BorrowKind::MutableRef,
        ..
    } = *args.first()?
    else {
        return None;
    };
    let Expr::Identifier { ref name, .. } = **target else {
        return None;
    };
    Some(name.as_str())
}

/// Extract a direct nominal affine resource type name.
#[expect(
    clippy::needless_borrowed_reference,
    reason = "cargo make lint requires borrowed CoreType pattern matching here"
)]
fn direct_resource_type_name(core_type: &CoreType) -> Option<&str> {
    let &CoreType::Generic {
        ref name,
        ref type_args,
    } = core_type
    else {
        return None;
    };
    if type_args.is_empty() {
        return Some(name.as_str());
    }
    None
}

/// Return the registered cleanup entry for one resource type.
fn cleanup_registration(resource_type: &str) -> Option<&'static CleanupRegistration> {
    CLEANUP_REGISTRATIONS
        .iter()
        .find(|registration| registration.resource_type == resource_type)
}

#[cfg(test)]
mod tests {
    #![allow(
        clippy::missing_docs_in_private_items,
        reason = "unit tests are named for behavior"
    )]

    use super::*;

    fn test_span() -> Span {
        Span::single(crate::token::Position::new(1, 1, 0))
    }

    fn mutable_ref_call(operation: &str, binding_name: &str) -> Expr {
        Expr::Call {
            callee: Box::new(Expr::Identifier {
                name: operation.to_owned(),
                span: test_span(),
                id: crate::ast::NodeId(91_000),
            }),
            generic_args: None,
            args: vec![Expr::BorrowArgument {
                target: Box::new(Expr::Identifier {
                    name: binding_name.to_owned(),
                    span: test_span(),
                    id: crate::ast::NodeId(91_001),
                }),
                borrow_kind: BorrowKind::MutableRef,
                span: test_span(),
                id: crate::ast::NodeId(91_002),
            }],
            span: test_span(),
            id: crate::ast::NodeId(91_003),
        }
    }

    #[test]
    fn using_cleanup_consumes_only_registered_explicit_close() {
        let mut checker = TypeChecker::new();
        let registration = cleanup_registration("TerminalSession")
            .expect("TerminalSession cleanup registration must exist");
        checker.push_using_cleanup_obligation(String::from("session"), registration);
        checker.consume_using_cleanup_obligation_after_success(&mutable_ref_call(
            "terminal_session_state",
            "session",
        ));
        assert!(
            !checker.context.using_cleanup_obligations[0].consumed,
            "ordinary mutable-ref operations must not consume cleanup authority"
        );
        checker.consume_using_cleanup_obligation_after_success(&mutable_ref_call(
            "terminal_session_close_sync",
            "other_session",
        ));
        assert!(
            !checker.context.using_cleanup_obligations[0].consumed,
            "registered cleanup operation on another binding must not consume this obligation"
        );
        checker.consume_using_cleanup_obligation_after_success(&mutable_ref_call(
            "terminal_session_close_sync",
            "session",
        ));
        assert!(
            checker.context.using_cleanup_obligations[0].consumed,
            "successful registered close must consume exactly the live using obligation"
        );
    }

    #[test]
    fn using_cleanup_transfer_requires_exact_registered_result() {
        let mut checker = TypeChecker::new();
        let registration = cleanup_registration("TerminalSession")
            .expect("TerminalSession cleanup registration must exist");
        checker.push_using_cleanup_obligation(String::from("session"), registration);
        assert!(checker.cleanup_result_transfers_authority(
            "session",
            "terminal_session_close_sync",
            "TerminalSessionRestoreError",
            "CloseRestorePending",
        ));
        assert!(
            checker.call_has_registered_cleanup_authority_transfer(&mutable_ref_call(
                "terminal_session_close_sync",
                "session",
            ))
        );
        assert!(
            !checker.call_has_registered_cleanup_authority_transfer(&mutable_ref_call(
                "terminal_session_state",
                "session",
            ))
        );
        assert!(
            !checker.call_has_registered_cleanup_authority_transfer(&mutable_ref_call(
                "terminal_session_close_sync",
                "other_session",
            ))
        );
        assert!(!checker.cleanup_result_transfers_authority(
            "session",
            "terminal_session_close_sync",
            "TerminalSessionRestoreError",
            "PendingCloseRestoreFailed",
        ));
        assert!(!checker.cleanup_result_transfers_authority(
            "session",
            "terminal_session_state",
            "TerminalSessionRestoreError",
            "CloseRestorePending",
        ));
    }

    #[test]
    fn using_cleanup_registry_has_exact_terminal_transfer() {
        let terminal = cleanup_registration("TerminalSession")
            .expect("TerminalSession cleanup registration must exist");
        assert_eq!(
            terminal.transfer,
            Some(CleanupAuthorityTransfer {
                operation: "terminal_session_close_sync",
                error_family: "TerminalSessionRestoreError",
                variant: "CloseRestorePending",
            })
        );
        for resource in [
            "SystemWaitSet",
            "SystemOwnedWaitRegistration",
            "ProcessControlSource",
            "MonotonicTimer",
            "CancellationSource",
            "TerminalChordRouter",
            "TerminalTestScenario",
            "TerminalTestBackendActivation",
        ] {
            assert_eq!(
                cleanup_registration(resource).and_then(|registration| registration.transfer),
                None,
                "{resource} must not declare cleanup-authority transfer"
            );
        }
    }
}
