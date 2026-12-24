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
    awaited_closure_loop();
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

/// Model callback = await wrap(callback) at a module-root loop header.
/// The closure returned by wrap retains the previous callback's environment.
fn awaited_closure_loop() {
    let mut graph = Graph::default();
    graph.deadlines.bodies.insert(1);
    graph.formals.entry(1).or_default().insert(0, 2);
    graph
        .returned
        .entry((1, Output::Result(0)))
        .or_default()
        .insert(Edge::Local(3));
    let header = Edge::Header(4, 5);
    graph
        .arguments
        .entry(6)
        .or_default()
        .insert(0, header.clone());
    let call = Edge::ResultOf(Box::new(Edge::Local(1)), 6, Output::Result(0));
    let result = Edge::ResultOf(Box::new(call), 7, Output::Awaited(0));
    graph
        .backedges
        .insert((4, 5), Edge::alternatives([Edge::Local(8), result]));
    assert!(
        solve_bounded(&graph, &header, 32).len() >= 2,
        "seed and closure"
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
            origins.captures.len() <= limit,
            "projection exceeded {limit} environments"
        );
        assert!(
            origins.equations.len() <= limit,
            "projection exceeded {limit} equations"
        );
        if !origins.changed {
            return origins.demand(&input, root);
        }
    }
}
