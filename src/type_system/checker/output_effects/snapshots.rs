//! A projected actual such as `identity(x)` must read `x` in the caller,
//! even when its consumer recursively rebinds `x`. Give those projections
//! private argument slots, not an ever-growing tree of substitutions.
use super::{Arguments, BTreeSet, Edge, Graph};

/// One shadow application per linked source site. A shadow's ID also names
/// its callee slot. Both are fresh relative to every lexical binding.
#[derive(Clone, Debug, Default)]
pub(super) struct Snapshots(usize);

impl Snapshots {
    /// Reserve a callee slot even for nullary calls without argument entries.
    const fn shadow(&self, site: usize) -> Option<usize> {
        if site < self.0 {
            self.0.checked_add(site)
        } else {
            None
        }
    }
}

/// Join only repeated applications within this path. Independent invocations
/// have independent environments, even when they use the same source site.
fn publish(environment: &mut Arguments, slot: usize, value: Edge) {
    let value = match environment.remove(&slot) {
        Some(old) => Edge::alternatives([old, value]),
        None => value,
    };
    environment.insert(slot, value);
}

impl Graph {
    /// Reserve a finite namespace after module relocation. No shadow site
    /// has a shadow of its own, so forwarding a frozen operand is idempotent.
    pub(super) fn reserve_snapshots(&mut self, first: usize) {
        self.snapshots = Snapshots(first);
        let mut fresh = first.checked_mul(2).expect("effect graph too large")..;
        let mut shadows = super::BTreeMap::new();
        for (&site, args) in &self.arguments {
            let shadow = self.snapshots.shadow(site).expect("linked application");
            let formals = args
                .keys()
                .map(|&index| {
                    (
                        index,
                        Edge::Formal(fresh.next().expect("effect graph too large")),
                    )
                })
                .collect();
            shadows.insert(shadow, formals);
        }
        self.arguments.extend(shadows);
    }

    /// Freeze the complete actual tuple before overwriting any parameter.
    /// A worklist handles nested calls and loop header cycles without stack
    /// recursion through argument equations.
    pub(super) fn freeze_actuals(
        &self,
        arguments: &Arguments,
        environment: &mut Arguments,
    ) -> Arguments {
        let mut frozen = Arguments::new();
        let mut pending = Vec::new();
        for (&index, value) in arguments {
            frozen.insert(index, self.freeze_value(value, &mut pending));
        }
        let mut seen = BTreeSet::new();
        while let Some((site, callee)) = pending.pop() {
            if !seen.insert((site, callee.clone())) {
                continue;
            }
            let shadow = self.snapshots.shadow(site).expect("original application");
            if let Some(target) = callee.resolve(self, environment) {
                publish(
                    environment,
                    shadow,
                    self.freeze_value(&target, &mut pending),
                );
            }
            for (index, value) in self.actuals(site, environment) {
                if let Edge::Formal(slot) = self.arguments[&shadow][&index] {
                    publish(environment, slot, self.freeze_value(&value, &mut pending));
                }
            }
        }
        frozen
    }

    /// Alternatives are flattened by `Edge::alternatives`. Only one level of
    /// projections is rewritten here; nested applications go on the worklist.
    fn freeze_value(&self, value: &Edge, pending: &mut Vec<(usize, Edge)>) -> Edge {
        let mut freeze = |edge: &Edge| {
            if let Edge::ResultOf(ref target, site, output) = *edge {
                if let Some(shadow) = self.snapshots.shadow(site) {
                    pending.push((site, target.as_ref().clone()));
                    return Edge::ResultOf(Box::new(Edge::Formal(shadow)), shadow, output);
                }
            }
            edge.clone()
        };
        if let Edge::Alternatives(ref values) = *value {
            Edge::alternatives(values.iter().map(freeze))
        } else {
            freeze(value)
        }
    }
}
