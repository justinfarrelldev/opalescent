//! Bound the equation count instead of relying on wall-clock thresholds.
use super::super::Output;
use super::{Bindings, Edge, Graph, Origins};

#[test]
fn alternative_factories_share_identical_continuations() {
    let mut graph = Graph::default();
    let mut edge = Edge::Local(99);
    // 20 binary choices, but only one distinct projected value per layer.
    for first in (0_usize..40).step_by(2) {
        let second = first.checked_add(1).expect("fixture ID");
        for body in [first, second] {
            graph
                .returned
                .entry((body, Output::Result(0)))
                .or_default()
                .insert(edge.clone());
        }
        let targets = Edge::alternatives([Edge::Local(first), Edge::Local(second)]);
        edge = Edge::ResultOf(Box::new(targets), first, Output::Result(0));
    }
    assert_eq!(solve_bounded(&graph, &edge, 64).len(), 1, "shared leaf");
}

#[test]
fn branching_recursive_returns_do_not_enumerate_permutations() {
    let mut graph = Graph::default();
    let result = Output::Result(0);
    let call = |site| Edge::ResultOf(Box::new(Edge::Local(1)), site, result);
    let exits = graph.returned.entry((1, result)).or_default();
    exits.insert(Edge::Local(2));
    exits.extend((10..20).map(call));
    assert!(
        !solve_bounded(&graph, &call(3), 32).is_empty(),
        "base case survives the recursive join"
    );
}

/// Fail on the first excessive pass, before a regression can exhaust memory.
fn solve_bounded(graph: &Graph, root: &Edge, limit: usize) -> super::Values {
    let mut origins = Origins::new(graph);
    let input = Bindings::default();
    let _initial = origins.demand(&input, root);
    loop {
        origins.changed = false;
        origins.projection_pass(graph);
        assert!(
            origins.equations.len() <= limit,
            "projection exceeded {limit} equations"
        );
        if !origins.changed {
            return origins.demand(&input, root);
        }
    }
}
