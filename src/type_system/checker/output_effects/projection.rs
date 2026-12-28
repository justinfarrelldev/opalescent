//! Resolve a value obtained by invoking one or more callable factories.
//! This is separate from executing the factories: constructing a closure
//! does not imply executing its body. Each application has its own actuals.
use super::{
    Arguments, BTreeSet, Edge, Environment, Graph, Invocation, Output, deadline::NativeStop,
};

/// Both forwarded results and destructuring select the outermost result,
/// never a positional argument or a mutable writeback.
pub(super) const fn select(mut edge: Edge, position: Option<usize>) -> Edge {
    if let (Some(field), Edge::ResultOf(_, _, Output::Result(index) | Output::Awaited(index))) =
        (position, &mut edge)
    {
        *index = field;
    }
    edge
}

/// A factory expression, the applications still needed to produce the
/// requested callable, and the bindings captured by those applications.
#[derive(Clone)]
struct Projection {
    /// Current unresolved callable.
    target: Edge,
    /// Pending applications in reverse evaluation order.
    sites: Vec<(usize, Output, Arguments)>,
    /// Formal bindings retained by the projected closure.
    environment: Environment,
    /// Source names on the path to this result.
    witness: Vec<String>,
}

impl Projection {
    /// A synchronous factory forwards the observation. Only an async body
    /// consumes it, exposing a field that can itself be another operation.
    fn awaited_result(&mut self, asynchronous: bool) -> Option<Output> {
        let (true, Some((_, Output::Awaited(field), _))) = (asynchronous, self.sites.last()) else {
            return None;
        };
        let selected = Output::Result(*field);
        self.sites.pop();
        Some(selected)
    }

    /// Output operations always need a joined drain. Blocking submissions
    /// require one only when the resolved target reaches a legacy binding.
    fn native(
        mut self,
        graph: &Graph,
        name: String,
        site: Option<(usize, Output, Arguments)>,
    ) -> Option<Invocation> {
        let (leaf, kind) = if name == "run_blocking" {
            let path = graph.workers.uninterruptible.get(&site?.0)?;
            let (last, helpers) = path.split_last()?;
            self.witness.push(name);
            self.witness.extend_from_slice(helpers);
            (last.clone(), NativeStop::BlockingPool)
        } else {
            (name, NativeStop::OutputService)
        };
        Some(self.into_value(Edge::Uninterruptible(leaf, kind)))
    }

    /// A projected value carries its defining environment, not the arguments
    /// supplied to the factory that returned it.
    fn into_value(self, target: Edge) -> Invocation {
        Invocation {
            target,
            captured: self.environment,
            path: self.witness,
            arguments: Arguments::new(),
        }
    }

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
        initial_site: Option<(usize, Output)>,
        mut environment: Environment,
        witness: Vec<String>,
    ) -> Vec<Invocation> {
        // A supplied site projects a callable value. With no site, follow
        // cold results only to their activation, never to a returned callback.
        let observe = initial_site.is_none();
        let mut pending = vec![Projection {
            target: factory,
            sites: initial_site
                .into_iter()
                .map(|(site, position)| (site, position, environment.actuals(self, site)))
                .collect(),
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
            if state.sites.is_empty() && !observe {
                results.push(Invocation {
                    target: state.target,
                    captured: state.environment,
                    path: state.witness,
                    arguments: Arguments::new(),
                });
                continue;
            }
            let site = state.sites.pop();
            let Some(target) = state.target.resolve(self, &state.environment.slots) else {
                continue;
            };
            match target {
                // No remaining projection can prove which callable an
                // unchecked factory returned. Keep its original boundary.
                Edge::Unverified(_) => results.push(state.into_value(target)),
                Edge::Admission(..) if observe && site.is_none() => {
                    results.push(state.into_value(target));
                }
                Edge::ColdNative(name) if observe && site.is_some() && state.sites.is_empty() => {
                    results.extend(state.native(self, name, site));
                }
                Edge::Pair(fields) => {
                    if let Some((_, Output::Field(index), _)) = site {
                        if let Some(value) = fields[index].resolve(self, &state.environment.slots) {
                            pending.push(state.with_target(value));
                        }
                    }
                }
                Edge::Alternatives(options) => {
                    state.sites.extend(site);
                    pending.extend(options.into_iter().map(|edge| state.with_target(edge)));
                }
                Edge::Frozen(id) => {
                    state.sites.extend(site);
                    state.target = state.environment.restore(id);
                    pending.push(state);
                }
                Edge::ResultOf(inner, origin, index) => {
                    state.sites.extend(site);
                    if !state
                        .sites
                        .iter()
                        .any(|&(id, position, _)| id == origin && index == position)
                    {
                        let actuals = state.environment.actuals(self, origin);
                        state.sites.push((origin, index, actuals));
                        state.target = *inner;
                        pending.push(state);
                    }
                }
                Edge::Local(node) => {
                    let Some((_, mut position, captures)) = site else {
                        continue;
                    };
                    let asynchronous = self.deadlines.bodies.contains(&node);
                    if let Some(selected) = state.awaited_result(asynchronous) {
                        position = selected;
                    } else if observe && state.sites.is_empty() && asynchronous {
                        results.push(Invocation {
                            target: Edge::Activated(node),
                            captured: state.environment,
                            path: state.witness,
                            arguments: captures,
                        });
                        continue;
                    }
                    self.bind_formals(node, &captures, &mut state.environment.slots);
                    if let Some(name) = self.names.get(&node) {
                        state.witness.push(name.clone());
                    }
                    for result in self.returned.get(&(node, position)).into_iter().flatten() {
                        if let Some(value) = result.resolve(self, &state.environment.slots) {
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
