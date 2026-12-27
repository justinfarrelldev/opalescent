//! Static disposal requirements for both buffered and one-shot messages.
extern crate alloc;
use super::{TypeChecker, TypeError, async_effects::invalid, using_cleanup::contains_resource};
use crate::token::Span;
use crate::type_system::{async_types, types::CoreType};
use alloc::collections::BTreeSet;

/// Ordinary identifier reads cannot materialize a transport type or a
/// scoped loan. Verified operations borrow the latter via their receiver.
pub(super) fn check_transport_read(
    ty: &CoreType,
    type_name: bool,
    span: Span,
) -> Result<(), TypeError> {
    if type_name && async_types::transport_identity(ty).is_some() {
        return Err(invalid(span, "a transport type is not a value"));
    }
    let CoreType::Generic { ref name, .. } = *ty else {
        return Ok(());
    };
    match name.as_str() {
        async_types::DOWNLOAD => Err(invalid(
            span,
            "a scoped HTTP response can only be inspected or iterated directly",
        )),
        async_types::files::READER | async_types::files::WRITER => Err(invalid(
            span,
            "a scoped file can only be borrowed by a directly awaited operation",
        )),
        async_types::HTTP_WRITER => Err(invalid(
            span,
            "a scoped response writer can only be borrowed by a directly awaited operation",
        )),
        async_types::TCP_LISTENER | async_types::HTTP_SERVER => Err(invalid(
            span,
            "a scoped listener cannot escape; use its operations directly",
        )),
        async_types::TCP_CONTROL => Err(invalid(
            span,
            "a shutdown control cannot escape; call stop_accepting directly",
        )),
        async_types::HTTP_EXCHANGE => Err(invalid(
            span,
            "a scoped HTTP exchange cannot escape its handler",
        )),
        async_types::TCP_CONNECTION => Err(invalid(
            span,
            "a scoped TCP peer cannot escape its iteration",
        )),
        _ => Ok(()),
    }
}

impl TypeChecker {
    /// Nominal messages inherit the same move discipline as inline pairs.
    /// Follow stored fields, not function signatures or promise outcomes.
    pub(super) fn endpoint_owner(&self, ty: &CoreType) -> bool {
        async_types::channels::owns_endpoint(ty, |name| {
            self.adt_fields_for_owner(name)
                .map(|fields| fields.values())
        })
    }

    /// Type substitution can hide a request in a container even when that
    /// container is not itself an endpoint. Reusable callables are checked
    /// separately against the actual parameter and return types.
    pub(super) fn contains_endpoint(&self, ty: &CoreType) -> bool {
        match *ty {
            CoreType::Array(ref item) => self.contains_endpoint(item),
            CoreType::Generic { ref type_args, .. } => {
                self.endpoint_owner(ty) || type_args.iter().any(|arg| self.contains_endpoint(arg))
            }
            _ => false,
        }
    }

    /// A transport record has no default payload, even when reached
    /// through a product or a variant. Visit each schema once to bound cycles.
    pub(super) fn contains_transport(&self, ty: &CoreType) -> bool {
        let mut pending = vec![ty];
        let mut visited = BTreeSet::new();
        while let Some(item) = pending.pop() {
            if async_types::transport_identity(item).is_some() {
                return true;
            }
            match *item {
                CoreType::Array(ref element) => pending.push(element),
                CoreType::Generic {
                    ref name,
                    ref type_args,
                } => {
                    pending.extend(type_args);
                    if visited.insert(name) {
                        if let Some(fields) = self.adt_fields_for_owner(name) {
                            pending.extend(fields.values());
                        }
                        // Sum fields are keyed by the qualified variant, not
                        // its parent. The trailing dot excludes prefix peers.
                        let prefix = format!("{name}.");
                        for (variant, fields) in self.adt_fields.range(prefix.clone()..) {
                            if !variant.starts_with(&prefix) {
                                break;
                            }
                            pending.extend(fields.values());
                        }
                    }
                }
                _ => {}
            }
        }
        false
    }

    /// Use the same observation for definitions, references and projections.
    pub(super) fn observation(&self, ty: &CoreType) -> Option<super::operation_flow::Observation> {
        super::operation_flow::Observation::of(ty, self.endpoint_owner(ty))
    }

    /// A request body is borrowed only by a sequential loop. Never let
    /// mapper construction store the exchange in a cold stream operation.
    pub(super) fn check_for_source(
        &mut self,
        source: &crate::ast::Expr,
        iteration: crate::ast::Iteration,
    ) -> Result<CoreType, TypeError> {
        if let crate::ast::Expr::Member {
            ref object,
            ref member,
            ..
        } = *source.direct_callee()
        {
            if iteration != crate::ast::Iteration::Sync && member == "body" {
                let ty = if self.borrow_exchange(object)? {
                    async_types::channels::request_body()
                } else if self.borrow_download(object)? {
                    async_types::channels::download_body()
                } else {
                    return self.check_iteration_source(source, iteration);
                };
                self.context.batch_layouts.record(source, ty.clone());
                return Ok(ty);
            }
        }
        self.check_iteration_source(source, iteration)
    }

    /// The projected stream cannot outlive its listener. Do not materialize a
    /// second close authority or offer the stream as an ordinary value.
    pub(super) fn check_iteration_source(
        &mut self,
        source: &crate::ast::Expr,
        iteration: crate::ast::Iteration,
    ) -> Result<CoreType, TypeError> {
        use crate::ast::{AstNode as _, Expr};
        let Expr::Member {
            ref object,
            ref member,
            ..
        } = *source.direct_callee()
        else {
            return self.type_check_expr(source);
        };
        let Expr::Identifier { ref name, .. } = *object.direct_callee() else {
            return self.type_check_expr(source);
        };
        let Some(listener) = self.symbol_table.lookup(name) else {
            return self.type_check_expr(source);
        };
        let CoreType::Generic {
            name: ref identity, ..
        } = listener.core_type
        else {
            return self.type_check_expr(source);
        };
        let stream = match (identity.as_str(), member.as_str()) {
            (async_types::TCP_LISTENER, "connections") => async_types::connections(),
            (async_types::HTTP_SERVER, "requests") => async_types::requests(),
            _ => return self.type_check_expr(source),
        };
        if iteration == crate::ast::Iteration::Sync {
            return self.type_check_expr(source);
        }
        let owner = listener.source_location.start.offset;
        let site = source.node_id().0;
        let sockets = &mut self.context.operations.sockets;
        sockets.streams.insert(site, owner);
        if sockets
            .exclusive
            .get(&owner)
            .is_some_and(|&previous| previous != site)
        {
            return Err(super::async_effects::invalid(
                source.span(),
                "listener connections already have an exclusive reader",
            ));
        }
        self.record_transport_borrow(name);
        self.context.batch_layouts.record(source, stream.clone());
        Ok(stream)
    }

    /// Resolve the lexical receiver before applying any defer restrictions.
    pub(super) fn admission_sender<'ast>(
        &self,
        callee: &'ast crate::ast::Expr,
    ) -> Option<&'ast crate::ast::Expr> {
        use crate::ast::Expr;
        let Expr::Member {
            ref object,
            ref member,
            ..
        } = *callee.direct_callee()
        else {
            return None;
        };
        let Expr::Identifier { ref name, .. } = *object.direct_callee() else {
            return None;
        };
        let ty = &self.symbol_table.lookup(name)?.core_type;
        async_types::channels::seal(ty, member).then_some(object)
    }

    /// Seal the shared queue, not just one producer. The operation is a
    /// direct borrow; clone-only closures cannot invoke it on a capture.
    pub(super) fn check_admission_seal(
        &mut self,
        callee: &crate::ast::Expr,
        generics: Option<&[crate::ast::Type]>,
        args: &[crate::ast::Expr],
    ) -> Result<bool, TypeError> {
        use crate::ast::AstNode as _;
        let Some(object) = self.admission_sender(callee) else {
            return Ok(false);
        };
        if generics.is_some() || !args.is_empty() {
            return Err(invalid(
                callee.span(),
                "expected sender.seal_admission() without arguments",
            ));
        }
        self.type_check_expr(object)?;
        Ok(true)
    }

    /// Only a direct invocation can borrow a captured sender. A member
    /// expression by itself has no callable representation to store.
    pub(super) fn direct_sender_clone(
        &mut self,
        expr: &crate::ast::Expr,
    ) -> Result<Option<CoreType>, TypeError> {
        use crate::ast::Expr;
        let Expr::Member {
            ref object,
            ref member,
            ..
        } = *expr
        else {
            return Ok(None);
        };
        let Expr::Identifier { ref name, span, .. } = *object.direct_callee() else {
            return Ok(None);
        };
        let Some(clone) = self
            .symbol_table
            .lookup(name)
            .and_then(|symbol| async_types::channels::clone_sender(&symbol.core_type, member))
        else {
            return Ok(None);
        };
        let ty = self.type_check_expr(object)?;
        self.context.operations.clones.push(span);
        self.context.batch_layouts.record(expr, ty);
        Ok(Some(clone))
    }

    /// `send_reply` has already inferred its second parameter from the
    /// sender. Use that exact type for contextual literal typing and width.
    pub(super) fn reply_argument(
        generics: &[crate::type_system::types::GenericTypeParameter],
        index: usize,
        declared: &CoreType,
        inference: &crate::type_system::substitution::Substitution,
    ) -> (CoreType, bool) {
        if index == 1
            && generics
                .first()
                .is_some_and(|param| param.name == async_types::channels::RESPONSE)
        {
            (inference.apply(declared), true)
        } else {
            (declared.clone(), false)
        }
    }

    /// Generic payloads refer to the enclosing declaration on both sides.
    /// A concrete integer literal may adopt a slot width only when it fits.
    pub(super) fn check_channel_argument(
        &self,
        generics: &[crate::type_system::types::GenericTypeParameter],
        message: bool,
        expected: &CoreType,
        actual: &CoreType,
        arg: &crate::ast::Expr,
    ) -> Result<(), TypeError> {
        use super::helpers::{integer_bounds, type_mismatch_error};
        use crate::ast::AstNode;
        if message {
            self.check_channel_payload(actual, arg.span())?;
        }
        let capacity = generics
            .first()
            .is_some_and(|param| param.name == crate::type_system::async_types::channels::PAYLOAD);
        if !(message || capacity) || expected == actual {
            return Ok(());
        }
        if Self::core_type_contains_variable(expected) || Self::core_type_contains_variable(actual)
        {
            return Err(super::async_effects::invalid(
                arg.span(),
                "channel message must match the sender's declared payload type",
            ));
        }
        if let Some((min, max)) = integer_bounds(expected) {
            if super::returns::signed_literal(arg).is_none_or(|value| !(min..=max).contains(&value))
            {
                return Err(type_mismatch_error(expected, None, actual, arg.span()));
            }
        }
        Ok(())
    }

    /// The channel is constructed separately. Pulling it has EOF but no
    /// application error; `propagate` belongs only on a fallible stream.
    pub(super) fn check_receiver_loop(
        &mut self,
        iteration: crate::ast::Iteration,
        ty: &CoreType,
        span: crate::token::Span,
    ) -> Result<CoreType, TypeError> {
        if !self.context.is_async {
            return Err(super::async_effects::invalid(
                span,
                "for await requires an async function",
            ));
        }
        let (item, errors) =
            async_types::channels::pull(ty).ok_or_else(|| TypeError::InvalidOperation {
                operation: String::from("for await requires an asynchronous stream"),
                type_name: ty.to_string(),
                span: TypeError::span_from_span(span),
            })?;
        if errors.is_empty() {
            if iteration == crate::ast::Iteration::Propagate {
                return Err(invalid(
                    span,
                    "channel pulls are infallible; omit propagate",
                ));
            }
        } else {
            if iteration != crate::ast::Iteration::Propagate {
                return Err(invalid(
                    span,
                    "fallible pulls require `for await item in propagate stream:`",
                ));
            }
            self.ensure_escaping_errors_allowed(span, errors, span)?;
        }
        if let Some(observation) = self.observation(item) {
            self.context
                .operations
                .destructured
                .insert(span.start.offset, observation);
        }
        if matches!(*item, CoreType::Generic { ref name, .. } if name == async_types::TCP_CONNECTION)
        {
            self.context
                .operations
                .sockets
                .owners
                .insert(span.start.offset);
        }
        self.note_progress();
        Ok(item.clone())
    }

    /// A receiver can depart without examining any field of an accepted
    /// message. Walk storage, including nominal products and all variants,
    /// rather than just the visible type arguments. Revisit arguments on
    /// repeated applications but only expand each nominal definition once.
    pub(super) fn check_channel_payload(
        &self,
        payload: &CoreType,
        span: Span,
    ) -> Result<(), TypeError> {
        let mut pending = vec![payload.clone()];
        let mut expanded = BTreeSet::new();
        while let Some(field) = pending.pop() {
            if async_types::linear(&field)
                || matches!(field, CoreType::Generic { ref name, .. } if name == "AsyncStream")
                || contains_resource(core::slice::from_ref(&field))
                || matches!(field, CoreType::Generic { ref name, .. } if self.is_affine_resource_type_name(name))
            {
                return Err(invalid(
                    span,
                    "channel payload must be safe to drop; observe operations and checked outcomes first and keep scoped resources on their owner",
                ));
            }
            match field {
                CoreType::Function { .. } if !async_types::is_async_callable(&field) => {
                    return Err(invalid(span, Self::RAW_CALLBACK_CAPTURE));
                }
                CoreType::Array(element) => pending.push(*element),
                CoreType::Generic { name, type_args } => {
                    pending.extend(type_args);
                    if !expanded.insert(name.clone()) {
                        continue;
                    }
                    for owner in core::iter::once(&name)
                        .chain(self.adt_variants.get(&name).into_iter().flatten())
                    {
                        if let Some(fields) = self.adt_fields_for_owner(owner) {
                            pending.extend(fields.values().cloned());
                        }
                    }
                }
                _ => {}
            }
        }
        Ok(())
    }
}
