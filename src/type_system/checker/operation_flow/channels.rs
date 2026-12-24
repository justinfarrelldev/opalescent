//! An endpoint method borrows a named lexical owner through dispatch.
use super::{AstNode, Expr, Facts, Span, TypeError, invalid, ungroup};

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
    if !matches!(*expr, Expr::Member { ref member, .. } if matches!(member.as_str(), "first" | "second"))
        || !owns_endpoint(flow.facts, object)
    {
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
    if !matches!(member.as_str(), "close" | "send" | "clone_sender")
        || !facts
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
