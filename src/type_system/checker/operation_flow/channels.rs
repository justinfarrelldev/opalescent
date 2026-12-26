//! An endpoint method borrows a named lexical owner through dispatch.
use super::{AstNode, Expr, Facts, Span, TypeError, invalid, ungroup};

impl Facts {
    /// An async closure retains a producer wrapper, not a new open producer.
    /// Move only resolved clone receiver reads to the enclosing construction
    /// site. Other uses (including close or transfer) still require a local slot.
    pub(in crate::type_system::checker) fn lift_clones(&mut self, owner: Span, outer: &mut Self) {
        for span in &self.clones {
            let site = span.start.offset;
            let Some(&binding) = self.uses.get(&site) else {
                continue;
            };
            if binding < owner.start.offset {
                self.uses.remove(&site);
                outer.uses.insert(site, binding);
                outer
                    .captures
                    .entry(owner.start.offset)
                    .or_default()
                    .push(*span);
            }
        }
    }
}

impl super::Flow<'_> {
    /// Verify the retained wrapper exists on every path reaching construction.
    pub(super) fn capture_senders(&mut self, span: Span) -> Result<(), TypeError> {
        if let Some(captures) = self.facts.captures.get(&span.start.offset) {
            for capture in captures {
                self.access(*capture, false)?;
            }
        }
        Ok(())
    }

    /// Resolve each move or borrow once, independent of inference retries.
    pub(super) fn access(&mut self, span: Span, transfer: bool) -> Result<(), TypeError> {
        if let Some(id) = self.facts.uses.get(&span.start.offset) {
            let slot = self
                .slots
                .get_mut(id)
                .ok_or_else(|| invalid(span, "a captured promise cannot escape its owner"))?;
            if let Some(first) = slot.consumed {
                return Err(invalid(
                    span,
                    &format!(
                        "'{}' already consumed at line {}; {}",
                        slot.name,
                        first.start.line,
                        slot.origins.describe()
                    ),
                ));
            }
            if transfer {
                slot.consumed = Some(span);
            }
        }
        Ok(())
    }
}

/// The header owns the receiver, not an item. Introduce the transferred
/// capability only on the successful pull edge of each iteration.
pub(super) fn bind_item(
    slots: &mut super::Slots,
    name: &str,
    span: Span,
    observation: super::Observation,
) {
    slots.insert(
        span.start.offset,
        super::Obligation {
            name: name.to_owned(),
            origins: super::Origins::new(span),
            observation,
            consumed: None,
        },
    );
}

/// Product construction transfers each affine operand. Projection of a
/// plain field only reads the binding; an endpoint projection takes it.
fn owns_endpoint(facts: &Facts, expr: &Expr) -> bool {
    facts
        .producers
        .get(&expr.node_id().0)
        .is_some_and(|o| o.endpoint)
}

/// Only a move-only constructor can take an endpoint field. The remaining
/// fields must still reject unchecked operation values.
pub(super) fn construct(
    flow: &mut super::Flow<'_>,
    expr: &Expr,
    callee: &Expr,
    fields: &[crate::ast::ConstructorField],
) -> Result<(), TypeError> {
    flow.expression(callee, false)?;
    let request = owns_endpoint(flow.facts, expr);
    for field in fields {
        flow.expression(
            &field.value,
            request && owns_endpoint(flow.facts, &field.value),
        )?;
    }
    Ok(())
}

/// An ordinary projection must not consume a request's reply authority.
pub(super) fn project(
    flow: &mut super::Flow<'_>,
    expr: &Expr,
    object: &Expr,
) -> Result<(), TypeError> {
    if !owns_endpoint(flow.facts, object) {
        return flow.expression(object, false);
    }
    let Expr::Identifier { span, .. } = *ungroup(object) else {
        return Err(invalid(
            object.span(),
            "bind the request before reading its fields",
        ));
    };
    flow.access(span, owns_endpoint(flow.facts, expr))
}

/// Preserve the resolved identity even if an argument shadows the name.
pub(super) fn receiver(facts: &Facts, callee: &Expr) -> Result<Option<Span>, TypeError> {
    let Expr::Member {
        ref object,
        ref member,
        ..
    } = *callee
    else {
        return Ok(None);
    };
    if !matches!(
        member.as_str(),
        "close" | "send" | "clone_sender" | "seal_admission"
    ) || !facts
        .producers
        .get(&object.node_id().0)
        .is_some_and(|o| o.endpoint)
    {
        return Ok(None);
    }
    let Expr::Identifier { span, .. } = *ungroup(object) else {
        return Err(invalid(
            object.span(),
            "bind the endpoint before calling its method",
        ));
    };
    Ok(Some(span))
}
