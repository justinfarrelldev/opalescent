//! Bound the equation count instead of relying on wall-clock thresholds.
use super::super::Output;
use super::{Bindings, Edge, Graph, Origins};

#[test]
fn branching_recursive_returns_do_not_enumerate_permutations() {
    let mut graph = Graph::default();
    let mut origins = Origins::default();
    let result = Output::Result(0);
    let call = |site| Edge::ResultOf(Box::new(Edge::Local(1)), site, result);
    let exits = graph.returned.entry((1, result)).or_default();
    exits.insert(Edge::Local(2));
    exits.extend((10..20).map(call));
    let root = call(3);
    let input = Bindings::default();
    let _initial = origins.demand(&input, &root);
    loop {
        origins.changed = false;
        origins.projection_pass(&graph);
        assert!(
            origins.equations.len() <= 32,
            "recursive alternatives must share the entry context"
        );
        if !origins.changed {
            break;
        }
    }
    assert!(
        !origins.demand(&input, &root).is_empty(),
        "base case survives the recursive join"
    );
}
