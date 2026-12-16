//! Resolve a value obtained by invoking one or more callable factories.
//! This is separate from executing the factories: constructing a closure
//! does not imply executing its body. Each application has its own actuals.
use super::{Arguments, BTreeSet, Edge, Graph, Output};

/// A factory expression, the applications still needed to produce the
/// requested callable, and the bindings captured by those applications.
#[derive(Clone)]
struct Projection {
    /// Current unresolved callable.
    target: Edge,
    /// Pending applications in reverse evaluation order.
    sites: Vec<(usize, Output)>,
    /// Formal bindings retained by the projected closure.
    environment: Arguments,
    /// Source names on the path to this result.
    witness: Vec<String>,
}

impl Projection {
    /// Fork only the alternative; substitutions remain local to this path.
    fn with_target(&self, target: Edge) -> Self {
        Self {
            target,
            ..self.clone()
        }
    }
}

impl Graph {
    /// Evaluate symbolic headers and nested factory results to a fixed point.
    /// Re-entering the same pending application cannot add a finite result
    /// without taking a different return edge; those edges are queued too.
    pub(super) fn project(
        &self,
        factory: Edge,
        initial_site: (usize, Output),
        environment: Arguments,
        witness: Vec<String>,
    ) -> Vec<(Edge, Arguments, Vec<String>)> {
        let mut pending = vec![Projection {
            target: factory,
            sites: vec![initial_site],
            environment,
            witness,
        }];
        let mut seen = BTreeSet::new();
        let mut results = Vec::new();
        while let Some(mut state) = pending.pop() {
            if !seen.insert((
                state.target.clone(),
                state.sites.clone(),
                state.environment.clone(),
            )) {
                continue;
            }
            let Some(site) = state.sites.pop() else {
                results.push((state.target, state.environment, state.witness));
                continue;
            };
            let Some(target) = state.target.resolve(self, &state.environment) else {
                continue;
            };
            match target {
                // No remaining projection can prove which callable an
                // unchecked factory returned. Keep its original boundary.
                Edge::Unverified(_) => results.push((target, state.environment, state.witness)),
                Edge::Alternatives(options) => {
                    state.sites.push(site);
                    pending.extend(options.into_iter().map(|edge| state.with_target(edge)));
                }
                Edge::ResultOf(inner, origin, index) => {
                    let origin = (origin, index);
                    state.sites.push(site);
                    if !state.sites.contains(&origin) {
                        state.sites.push(origin);
                        state.target = *inner;
                        pending.push(state);
                    }
                }
                Edge::Local(node) => {
                    let (call, position) = site;
                    let captures = self.actuals(call, &state.environment);
                    self.bind_formals(node, &captures, &mut state.environment);
                    if let Some(name) = self.names.get(&node) {
                        state.witness.push(name.clone());
                    }
                    for result in self.returned.get(&(node, position)).into_iter().flatten() {
                        if let Some(value) = result.resolve(self, &state.environment) {
                            pending.push(state.with_target(value));
                        }
                    }
                }
                _ => {}
            }
        }
        results
    }
}
