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
