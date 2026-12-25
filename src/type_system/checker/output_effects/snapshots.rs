//! Factory arguments are values in the *caller*. Projecting them later must
//! not read a recursively rebound formal or another invocation's captures.
use super::{Arguments, BTreeSet, Edge, Graph};

/// Path-local arena: branching clones the table, so unrelated applications
/// never update each other's bindings. Frozen values are indices, not trees.
#[derive(Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct Environment {
    /// Visible lexical substitution at this point in the traversal.
    pub(super) slots: Arguments,
    /// Relative to one deadline root. Its actual arguments are evaluated
    /// outside; only entering an executed body creates timed managers.
    /// This finite distinction survives recursive re-entry at the same site.
    pub(super) timed: bool,
    /// Widening grows the solution, never the identity used for interning.
    identities: super::BTreeMap<(Edge, Arguments, bool), usize>,
    /// Original expressions, capture solutions and manager provenance.
    definitions: Vec<(Edge, Arguments, bool)>,
}

impl Environment {
    /// Restore only the defining slots. Actuals already evaluated by the
    /// caller may refer to later entries in the same arena.
    pub(super) fn restore(&mut self, id: usize) -> Edge {
        let (edge, bindings, timed) = &self.definitions[id];
        self.timed = *timed;
        self.slots.clone_from(bindings);
        edge.clone()
    }

    /// Resolve all supplied arguments simultaneously before switching to the
    /// callee. Only projected expressions and lexical closures need storage.
    pub(super) fn actuals(&mut self, graph: &Graph, site: usize) -> Arguments {
        graph
            .arguments
            .get(&site)
            .into_iter()
            .flatten()
            .filter_map(|(&index, edge)| {
                let value = edge.resolve(graph, &self.slots)?;
                let frozen = match value {
                    Edge::Alternatives(options) => {
                        Edge::alternatives(options.into_iter().map(|item| self.freeze(graph, item)))
                    }
                    other => self.freeze(graph, other),
                };
                Some((index, frozen))
            })
            .collect()
    }

    /// Exact substitutions on acyclic paths; fold a recursive capture only
    /// into a definition reachable from its own inputs. A new definition
    /// therefore adds a distinct source identity along each ancestry path.
    fn freeze(&mut self, graph: &Graph, value: Edge) -> Edge {
        match value {
            Edge::Local(body) if !graph.captures.module_bodies.contains(&body) => {}
            Edge::ResultOf(..) | Edge::Pair(_) | Edge::Admission(..) => {}
            _ => return value,
        }
        let captures = dependencies(graph, &value, &self.slots);
        let identity = (value.clone(), captures.clone(), self.timed);
        if let Some(&index) = self.identities.get(&identity) {
            return Edge::Frozen(index);
        }
        if let Some(index) = self.ancestor(&value, &captures) {
            let bindings = &mut self.definitions[index].1;
            for (&key, edge) in &captures {
                let joined =
                    Edge::alternatives(bindings.remove(&key).into_iter().chain([edge.clone()]));
                bindings.insert(key, joined);
            }
            return Edge::Frozen(index);
        }
        let index = self.definitions.len();
        self.identities.insert(identity, index);
        self.definitions.push((value, captures, self.timed));
        Edge::Frozen(index)
    }

    /// A prior use at the same lexical site is not necessarily recursive.
    fn ancestor(&self, value: &Edge, captures: &Arguments) -> Option<usize> {
        let mut pending: Vec<_> = captures.values().collect();
        let mut seen = BTreeSet::new();
        while let Some(edge) = pending.pop() {
            match *edge {
                Edge::Alternatives(ref options) => pending.extend(options),
                Edge::Frozen(index) if seen.insert(index) => {
                    let (expression, slots, timed) = &self.definitions[index];
                    if expression == value && *timed == self.timed {
                        return Some(index);
                    }
                    pending.extend(slots.values());
                }
                _ => {}
            }
        }
        None
    }
}

/// Only a free parameter read by this expression can form a recursive
/// capture. Sibling parameters need not contribute to its identity. A local
/// lambda can read a formal via a returned value, nested call or activation.
fn dependencies(graph: &Graph, value: &Edge, slots: &Arguments) -> Arguments {
    let mut captures = Arguments::new();
    let mut seen = BTreeSet::new();
    let mut pending = vec![value];
    while let Some(edge) = pending.pop() {
        if !seen.insert(edge) {
            continue;
        }
        match *edge {
            Edge::Formal(id) => {
                if let Some(actual) = slots.get(&id) {
                    captures.insert(id, actual.clone());
                }
            }
            Edge::Alternatives(ref options) => pending.extend(options),
            Edge::Pair(ref fields) => pending.extend(fields.iter()),
            Edge::Admission(ref work) => pending.push(work.as_ref()),
            Edge::Header(site, slot) => pending.extend(graph.backedges.get(&(site, slot))),
            Edge::Forward(slot) => pending.extend(graph.initializers.get(&slot)),
            Edge::ResultOf(ref callee, site, _) => {
                pending.push(callee.as_ref());
                pending.extend(
                    graph
                        .arguments
                        .get(&site)
                        .into_iter()
                        .flat_map(Arguments::values),
                );
            }
            Edge::Local(body) if !graph.captures.module_bodies.contains(&body) => {
                for (&site, (callee, _)) in graph.calls.get(&body).into_iter().flatten() {
                    pending.push(callee);
                    pending.extend(
                        graph
                            .arguments
                            .get(&site)
                            .into_iter()
                            .flat_map(Arguments::values),
                    );
                }
                for (&(owner, _), results) in &graph.returned {
                    if owner == body {
                        pending.extend(results);
                    }
                }
                for (_, operation) in graph
                    .deadlines
                    .checks
                    .get(&body)
                    .into_iter()
                    .chain(graph.deadlines.activations.get(&body))
                    .flatten()
                {
                    pending.push(operation);
                }
            }
            _ => {}
        }
    }
    captures
}

#[cfg(test)]
mod tests {
    use super::{Edge, Environment, Graph};

    #[test]
    fn reentering_the_original_context_after_widening_reuses_its_identity() {
        let mut graph = Graph::default();
        graph.deadlines.activations.entry(3).or_default().push((
            crate::token::Span::single(crate::token::Position::start()),
            Edge::Formal(1),
        ));
        let mut env = Environment::default();
        let first = env.freeze(&graph, Edge::Local(3));
        env.slots.insert(1, first.clone());
        assert_eq!(env.freeze(&graph, Edge::Local(3)), first);
        env.slots.clear();
        assert_eq!(env.freeze(&graph, Edge::Local(3)), first);
    }
}
