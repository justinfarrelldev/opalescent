//! Static disposal requirements for both buffered and one-shot messages.
extern crate alloc;
use super::{TypeChecker, TypeError, async_effects::invalid, using_cleanup::contains_resource};
use crate::token::Span;
use crate::type_system::{async_types, types::CoreType};
use alloc::collections::BTreeSet;

impl TypeChecker {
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
        let item = crate::type_system::async_types::channels::received(ty).ok_or_else(|| {
            TypeError::InvalidOperation {
                operation: String::from("for await requires an asynchronous stream"),
                type_name: ty.to_string(),
                span: TypeError::span_from_span(span),
            }
        })?;
        if iteration == crate::ast::Iteration::Propagate {
            return Err(super::async_effects::invalid(
                span,
                "channel pulls are infallible; omit propagate",
            ));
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
                || contains_resource(core::slice::from_ref(&field))
                || matches!(field, CoreType::Generic { ref name, .. } if self.is_affine_resource_type_name(name))
            {
                return Err(invalid(
                    span,
                    "channel payload must be safe to drop; observe operations and checked outcomes first and keep scoped resources on their owner",
                ));
            }
            match field {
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
