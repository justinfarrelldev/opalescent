//! Malformed schedules must fail compilation rather than rely on zeroed frames.
use super::{Block, Event::*, verify};

fn edge(events: &[super::Event], successors: &[usize]) -> Block {
    Block {
        events: events.to_vec(),
        successors: successors.to_vec(),
    }
}

#[test]
fn suspension_preserves_parent_and_operand_slot_until_each_exit() {
    let mut graph = vec![
        edge(&[Publish(1), Publish(2), Suspend], &[1]),
        edge(&[], &[2, 3]),
        edge(&[Retire(2), Retire(1), Terminal], &[]),
        edge(
            &[Transfer(2), Publish(3), Retire(3), Transfer(1), Terminal],
            &[],
        ),
    ];
    assert!(verify(&graph).is_ok());
    graph[2] = edge(&[Retire(1), Terminal], &[]);
    assert!(
        verify(&graph).is_err(),
        "cancellation lost the provisional prefix"
    );
    graph[2] = edge(&[Retire(2), Retire(1), Retire(2), Terminal], &[]);
    assert!(verify(&graph).is_err(), "double drain");
}

#[test]
fn backedge_cannot_republish_or_lose_inherited_owners() {
    let mut graph = vec![
        edge(&[Publish(0)], &[1]),
        edge(&[Suspend], &[4]),
        edge(&[Publish(1), Transfer(1)], &[1]),
        edge(&[Retire(0), Terminal], &[]),
        edge(&[], &[2, 3]),
    ];
    assert!(verify(&graph).is_ok());
    graph[2] = edge(&[Publish(1)], &[1]);
    assert!(verify(&graph).is_err());
    graph[2] = edge(&[Retire(0)], &[1]);
    assert!(verify(&graph).is_err());
}

#[test]
fn an_unclassified_exit_is_not_evidence_of_a_fatal_trap() {
    assert!(
        verify(&[edge(&[Publish(0), Fatal], &[])]).is_ok(),
        "a trap has no recoverable continuation"
    );
    assert!(
        verify(&[edge(&[Fatal], &[0])]).is_err(),
        "a trap cannot continue"
    );
    for events in [vec![Publish(0)], vec![], vec![Publish(0), Retire(0)]] {
        assert!(verify(&[edge(&events, &[])]).is_err());
    }
}

#[test]
fn a_suspension_needs_one_normal_resume_dispatch() {
    for successors in [vec![], vec![1, 2], vec![3]] {
        assert!(
            verify(&[
                edge(&[Suspend], &successors),
                edge(&[Terminal], &[]),
                edge(&[Terminal], &[]),
            ])
            .is_err()
        );
    }
    assert!(verify(&[edge(&[Suspend, Publish(0)], &[0])]).is_err());
}

#[test]
fn merging_equal_slot_counts_is_not_equal_ownership() {
    let graph = [
        edge(&[], &[1, 2]),
        edge(&[Publish(1)], &[3]),
        edge(&[Publish(2)], &[3]),
        edge(&[Suspend], &[4]),
        edge(&[Retire(1), Terminal], &[]),
    ];
    assert!(verify(&graph).is_err());
}
