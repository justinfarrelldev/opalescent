//! Static disposal requirements for both buffered and one-shot messages.
extern crate alloc;
use super::{TypeChecker, TypeError, async_effects::invalid, using_cleanup::contains_resource};
use crate::token::Span;
use crate::type_system::{async_types, types::CoreType};
use alloc::collections::BTreeSet;

impl TypeChecker {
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
