//! Verify the lowering's owner-slot dataflow *before* SSA demotion. An
//! initialized registration is distinct from a non-null share: reuse and
//! moves can leave a null tombstone for a later null-safe cleanup. This is
//! why sets contain the identities of slots, not values, names or RC counts.
//! Spills introduced after verification are non-owning physical copies.
extern crate alloc;
use alloc::collections::{BTreeSet, VecDeque};

/// One edge operation on a resolved activation-local storage identity.
#[derive(Clone, Copy, Debug)]
pub enum Event {
    /// The initialized store makes a previously inactive slot cleanable.
    Publish(usize),
    /// Cleanup consumes the registration, including an empty tombstone.
    Retire(usize),
    /// Ownership passes to a result, callee or completed aggregate.
    Transfer(usize),
    /// Slot set remains unchanged until resumption, including cancellation.
    Suspend,
    /// Normal, propagated-error, native-abort or cancellation return.
    Terminal,
    /// Proven non-returning trap. Only this edge may abandon live owners.
    Fatal,
}

/// Successors include both normal and exceptional paths. A fatal unreachable
/// instruction is not a recoverable terminal edge and does not unwind.
pub struct Block {
    /// Ownership changes in actual instruction order.
    pub events: Vec<Event>,
    /// Dense CFG indices, including the unique entry after suspension.
    pub successors: Vec<usize>,
}

/// Each reachable block needs only one visit: the registration set must be
/// identical on every incoming edge. In particular the loop header's initial
/// state must already be its fixed point. A union would hide missing stores;
/// intersection would lose obligations on only one branch.
pub fn verify(graph: &[Block]) -> Result<(), String> {
    if graph.is_empty() {
        return Err("missing activation entry".to_owned());
    }
    let mut incoming = vec![None; graph.len()];
    incoming[0] = Some(BTreeSet::new());
    let mut pending = VecDeque::from([0]);
    while let Some(index) = pending.pop_front() {
        let block = &graph[index];
        let mut live = incoming[index].clone().ok_or("missing incoming state")?;
        if block.successors.is_empty()
            && !matches!(block.events.last(), Some(&Event::Terminal | &Event::Fatal))
        {
            return Err(format!("unclassified exit in block {index}"));
        }
        for (position, event) in block.events.iter().enumerate() {
            match *event {
                Event::Publish(slot) => {
                    if !live.insert(slot) {
                        return Err(format!("republished slot {slot} in block {index}"));
                    }
                }
                Event::Transfer(slot) | Event::Retire(slot) => {
                    if !live.remove(&slot) {
                        return Err(format!("inactive slot {slot} consumed in block {index}"));
                    }
                }
                Event::Suspend => {
                    if position.saturating_add(1) != block.events.len()
                        || block.successors.len() != 1
                    {
                        return Err(format!(
                            "suspension in block {index} needs one resumption edge"
                        ));
                    }
                }
                Event::Terminal | Event::Fatal => {
                    if (matches!(*event, Event::Terminal) && !live.is_empty())
                        || !block.successors.is_empty()
                        || position.saturating_add(1) != block.events.len()
                    {
                        return Err(format!(
                            "unbalanced terminal block {index}, live slots {live:?}"
                        ));
                    }
                }
            }
        }
        for &next in &block.successors {
            let edge = incoming.get_mut(next).ok_or("bad ownership successor")?;
            if let Some(expected) = edge.as_ref() {
                if expected != &live {
                    return Err(format!(
                        "ownership mismatch at block {next}: {expected:?} vs {live:?}"
                    ));
                }
            } else {
                *edge = Some(live.clone());
                pending.push_back(next);
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
