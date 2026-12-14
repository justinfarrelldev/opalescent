//! Verify the same structured edge schedule used by lowering. A right to
//! donate a slot expires once; the enclosing frame still drains the slot
//! (possibly a null tombstone or an observed value) on every exit.
extern crate alloc;
use super::{BTreeMap, BTreeSet, OwnerOrigin, RcAnalysis, ReuseSources, Stmt};
use alloc::vec::Vec;

/// Map resolved local origins to the order in which lowering registers them.
pub(super) fn registration_order(origins: &BTreeMap<&str, OwnerOrigin>) -> Vec<usize> {
    let mut slots: Vec<_> = origins
        .values()
        .filter_map(|&origin| match origin {
            OwnerOrigin::Local(id) => Some(id),
            _ => None,
        })
        .collect();
    slots.sort_unstable();
    slots
}

/// The two possible continuations of a statement. Loop bodies cannot take
/// donations from the header: the zero-trip and backedge states must agree.
#[derive(Default)]
pub struct Edges<'ast> {
    /// Donors passed to a nested block or the true branch.
    pub taken: Vec<&'ast str>,
    /// Donors passed to the false branch (including implicit fallthrough).
    pub alternate: Vec<&'ast str>,
}

/// Schedule for one statement. The error edge precedes publication of any
/// new binding. Its cleanup is the prefix of the actual registration stack.
pub struct Step<'ast, 'plan> {
    /// Reuse candidates supplied to initializer/return lowering.
    pub sources: ReuseSources<'ast, 'plan>,
    /// Release before evaluating a non-donating statement.
    pub entry: &'plan [&'ast str],
    /// Null-safe cleanup after the final donation opportunity.
    pub merge: &'plan [&'ast str],
    /// Rights supplied to child frames, never to a repeated edge.
    pub edges: Edges<'ast>,
    /// Number of previously initialized slots to drain on nonlocal exit.
    pub unwind: usize,
}

impl<'ast> RcAnalysis<'ast> {
    /// Resolve candidates into the operations consumed by statement lowering.
    pub fn step(&self, index: usize, statement: &Stmt) -> Step<'ast, '_> {
        let sources = self.reuse_sources(index);
        let mut edges = Edges::default();
        if matches!(*statement, Stmt::If { .. } | Stmt::Block { .. }) {
            edges
                .taken
                .extend(sources.before.iter().chain(sources.after).copied());
            if matches!(*statement, Stmt::If { .. }) {
                edges.alternate.clone_from(&edges.taken);
            }
        }
        let reserve = matches!(
            *statement,
            Stmt::Let { .. } | Stmt::Block { .. } | Stmt::If { .. } | Stmt::Return { .. }
        );
        let empty = &[][..];
        Step {
            sources,
            edges,
            entry: if reserve { empty } else { sources.before },
            merge: if reserve { sources.before } else { empty },
            unwind: self.registrations.partition_point(|&slot| slot < index),
        }
    }
}

/// Track local and inherited donation rights separately from the registration
/// stack. A child may take an inherited share but may not drain the parent.
#[derive(Default)]
struct State<'ast> {
    /// Active local and inherited donation rights.
    available: BTreeSet<&'ast str>,
    /// Slots due for retirement at the next executable boundary.
    pending: BTreeSet<&'ast str>,
    /// Local declaration indices in registration order.
    registered: Vec<usize>,
}

impl<'ast> State<'ast> {
    /// Verify an actual cleanup prefix, including exceptional exits during
    /// initialization. Registrations are declaration indices, not names.
    fn exit(&self, stack: &[usize], depth: usize) -> Result<(), &'static str> {
        if depth != self.registered.len()
            || stack.get(..depth).and_then(<[usize]>::last) != self.registered.last()
        {
            return Err("unbalanced frame cleanup on exit");
        }
        Ok(())
    }

    /// Simulate one successor independently. No path enumeration: branches
    /// join at the next statement, and a backedge must be an identity.
    fn successor(&self, transfers: &[&'ast str]) -> Result<BTreeSet<&'ast str>, &'static str> {
        let mut remaining = self.available.clone();
        for name in transfers {
            if !remaining.remove(name) {
                return Err("duplicate or unavailable ownership transfer");
            }
        }
        Ok(remaining)
    }

    /// Validate both the transfer rights and null-safe retirements. A slot
    /// used for the last time at this statement must be offered *after* its
    /// operands, then retired at the next boundary or by terminal cleanup.
    fn advance(
        &mut self,
        step: &Step<'ast, '_>,
        statement: &Stmt,
        last_reads: &[&'ast str],
    ) -> Result<(), &'static str> {
        let after: BTreeSet<_> = step.sources.after.iter().copied().collect();
        if after.len() != step.sources.after.len()
            || after.len() != last_reads.len()
            || last_reads
                .iter()
                .any(|name| !after.contains(name) || !self.available.contains(name))
        {
            return Err("incorrect final-read transfer schedule");
        }
        match *statement {
            Stmt::If { .. } | Stmt::Block { .. } => {
                let taken = self.successor(&step.edges.taken)?;
                if matches!(*statement, Stmt::If { .. })
                    && taken != self.successor(&step.edges.alternate)?
                {
                    return Err("inconsistent ownership at branch join");
                }
                if taken
                    .len()
                    .saturating_add(self.pending.len())
                    .saturating_add(after.len())
                    != self.available.len()
                    || self
                        .pending
                        .iter()
                        .chain(&after)
                        .any(|slot| taken.contains(slot))
                {
                    return Err("wrong inherited donor set");
                }
            }
            Stmt::While { .. } | Stmt::For { .. } | Stmt::Loop { .. } => {
                if self.successor(&step.edges.taken)? != self.available {
                    return Err("loop consumed a carried owner");
                }
            }
            _ => {}
        }
        for name in step.entry.iter().chain(step.merge) {
            if !self.pending.remove(name) || !self.available.remove(name) {
                return Err("duplicate or premature retirement");
            }
        }
        if !self.pending.is_empty() {
            return Err("missing last-use retirement");
        }
        self.pending = after;
        Ok(())
    }
}

/// Independently derive obligations from forward reads and declarations. The
/// backwards analysis must supply the corresponding edge actions, including
/// unused inherited donors and locals never read after initialization.
pub(super) fn verify<'ast>(
    plan: &RcAnalysis<'ast>,
    statements: &[Stmt],
    origins: &BTreeMap<&'ast str, OwnerOrigin>,
    reads: &BTreeMap<&'ast str, usize>,
    obscured: &BTreeSet<&str>,
) -> Result<(), &'static str> {
    let mut state = State::default();
    let mut last_reads: BTreeMap<usize, Vec<&str>> = BTreeMap::new();
    let mut declarations = BTreeMap::new();
    for (&name, &origin) in origins {
        match origin {
            OwnerOrigin::Local(id) => {
                declarations.insert(id, name);
            }
            OwnerOrigin::Inherited if !obscured.contains(name) => {
                state.available.insert(name);
                if !reads.contains_key(name) {
                    state.pending.insert(name);
                }
            }
            _ => continue,
        }
        if let Some(&index) = reads.get(name) {
            if !obscured.contains(name) && !matches!(origin, OwnerOrigin::Local(id) if id >= index)
            {
                last_reads.entry(index).or_default().push(name);
            }
        }
    }
    for (index, statement) in statements.iter().enumerate() {
        if matches!(*statement, Stmt::Comment { .. }) {
            continue;
        }
        let step = plan.step(index, statement);
        state.exit(&plan.registrations, step.unwind)?;
        state.advance(
            &step,
            statement,
            &last_reads.remove(&index).unwrap_or_default(),
        )?;
        if let Some(&name) = declarations.get(&index) {
            state.registered.push(index);
            if !obscured.contains(name) {
                state.available.insert(name);
                if reads.get(name).is_none_or(|&last| last <= index) {
                    state.pending.insert(name);
                }
            }
        }
    }
    state.exit(&plan.registrations, plan.registrations.len())
}

#[cfg(test)]
mod tests {
    use super::{RcAnalysis, State, Stmt};
    use crate::ast::{Decl, Expr, LambdaBody};
    #[test]
    fn rejects_malformed_successors_and_unwind_plans() {
        let source = "let sample = f(): void =>\n    let items = [1]\n    if true:\n        print(items.length)\n    while false:\n        print(1)\n    return void\n";
        let (tokens, _) = crate::lexer::Lexer::new_test_module(source).tokenize();
        let (program, errors) = crate::parser::Parser::new(tokens).parse_test_module();
        assert!(errors.is_empty(), "{errors:?}");
        let body = program
            .expect("program")
            .items
            .into_iter()
            .find_map(|item| {
                if let crate::ast::testing::TestItem::Application(decl) = item {
                    if let Decl::Let {
                        initializer:
                            Expr::Lambda {
                                body: LambdaBody::Block(body),
                                ..
                            },
                        ..
                    } = *decl
                    {
                        return Some(body);
                    }
                }
                None
            })
            .expect("function body");
        let plan = RcAnalysis::analyze_block(&body, &[]).expect("balanced plan");
        let mut state = State::default();
        state.available.insert("items");
        state.registered.push(0);
        let mut branch = plan.step(1, &body[1]);
        assert!(matches!(body[1], Stmt::If { .. }));
        branch.edges.alternate.clear();
        assert!(state.advance(&branch, &body[1], &["items"]).is_err());
        branch.edges.alternate.extend(["items", "items"]);
        assert!(state.advance(&branch, &body[1], &["items"]).is_err());
        let mut missing = plan.step(1, &body[1]);
        missing.sources.after = &[];
        assert!(state.advance(&missing, &body[1], &["items"]).is_err());
        let mut repeated = plan.step(2, &body[2]);
        state.pending.insert("items");
        repeated.edges.taken.push("items");
        assert!(state.advance(&repeated, &body[2], &[]).is_err());
        assert!(state.exit(&plan.registrations, 0).is_err());
        repeated.edges.taken.clear();
        repeated.entry = &[];
        assert!(state.advance(&repeated, &body[2], &[]).is_err());
        let mut broken = plan;
        broken.dead_on_exit.clear();
        let origins = super::BTreeMap::from([("items", super::OwnerOrigin::Local(0))]);
        let reads = super::BTreeMap::from([("items", 1)]);
        assert!(super::verify(&broken, &body, &origins, &reads, &super::BTreeSet::new()).is_err());
    }
}
