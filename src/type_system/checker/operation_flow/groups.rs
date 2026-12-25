//! Trace both lexical manager loans and symbolic input loans. A synchronous
//! factory can drop a request and return unrelated work; an async constructor
//! always keeps its inputs until the operation is activated or destroyed.
use super::super::output_effects::Graph;
use super::{AstNode, BTreeMap, BTreeSet, Expr, Flow, Slots, TypeError, invalid};
use core::cell::RefCell;

/// Binding offsets distinguish formal inputs from local managers even when
/// their names shadow each other. A branch may retain several different inputs.
type Sources = BTreeSet<usize>;

#[derive(Clone)]
/// Per-path values with a shared union of all completed return paths.
pub(super) struct Loans<'body> {
    /// Verified callees in this compilation unit.
    graph: &'body Graph,
    /// Current callable, for resolving call sites in the graph.
    owner: usize,
    /// Earlier returns contribute even when their paths never reach a join.
    returned: &'body RefCell<Sources>,
    /// Expressions that move or retain borrowed work.
    values: BTreeMap<usize, Sources>,
    /// Lexical variables carrying symbolic or concrete loans.
    bindings: BTreeMap<usize, Sources>,
    /// Only a continuing expression arm may hand a borrow to its join.
    pub(super) arm: Sources,
}

impl<'body> Loans<'body> {
    /// Give each affine argument a distinct symbolic lifetime.
    pub(super) fn new(
        graph: &'body Graph,
        owner: usize,
        returned: &'body RefCell<Sources>,
        params: &Slots,
    ) -> Self {
        Self {
            graph,
            owner,
            returned,
            values: BTreeMap::new(),
            bindings: params
                .keys()
                .map(|&key| (key, Sources::from([key])))
                .collect(),
            arm: Sources::new(),
        }
    }

    /// Follow grouping without conflating a call with its callee.
    pub(super) fn of(&self, expr: &Expr) -> Sources {
        self.values
            .get(&expr.node_id().0)
            .cloned()
            .unwrap_or_default()
    }

    /// Retain provenance even when a forwarding call changes the result type.
    pub(super) fn bind(&mut self, offset: usize, source: &Expr) {
        if let Some(inputs) = self.values.get(&source.node_id().0) {
            self.bindings.insert(offset, inputs.clone());
        }
    }

    /// The lexical group owns admitted input, so compare its lifetime before
    /// replacing the input loans with the borrow of the manager itself.
    fn call(
        &self,
        callee: &Expr,
        args: &[Expr],
        group: Option<usize>,
    ) -> Result<Sources, TypeError> {
        let mut inputs = Sources::new();
        for (index, arg) in args.iter().enumerate() {
            let Some(loans) = self.values.get(&arg.node_id().0) else {
                continue;
            };
            if group.is_some()
                || self
                    .graph
                    .retains_input(self.owner, callee.node_id().0, index)
            {
                inputs.extend(loans);
            }
        }
        let Some(manager) = group else {
            return Ok(inputs);
        };
        if inputs.last().is_some_and(|&key| key > manager) {
            return Err(invalid(
                callee.span(),
                "a group request cannot escape into a longer-lived task group",
            ));
        }
        Ok(Sources::from([manager]))
    }
}

impl Flow<'_> {
    /// Plain values returned after observation do not borrow the manager.
    pub(super) fn check_loan_return(&self, value: &Expr) -> Result<(), TypeError> {
        if self.facts.producers.contains_key(&value.node_id().0) {
            for key in self.loans.of(value) {
                if !self.facts.parameters.contains_key(&key) {
                    return Err(invalid(
                        value.span(),
                        "a group request cannot escape its lexical owner",
                    ));
                }
                self.loans.returned.borrow_mut().insert(key);
            }
        }
        Ok(())
    }

    /// Compute the lifetime after visiting operands, before binding the result.
    pub(super) fn record_loan(&mut self, expr: &Expr) -> Result<(), TypeError> {
        if self.facts.requests.is_empty() && self.facts.parameters.is_empty() {
            return Ok(());
        }
        let sources = match *expr {
            Expr::Identifier { span, .. } => self
                .facts
                .uses
                .get(&span.start.offset)
                .and_then(|key| self.loans.bindings.get(key))
                .cloned()
                .unwrap_or_default(),
            Expr::Call {
                ref callee,
                ref args,
                ..
            } => {
                // Both the release summary and the manager lease use the
                // resolved callee's identity, not a grouping expression.
                let resolved = callee.direct_callee();
                self.loans.call(
                    resolved,
                    args,
                    self.facts.requests.get(&resolved.node_id().0).copied(),
                )?
            }
            Expr::Array { ref elements, .. } => elements
                .iter()
                .flat_map(|item| self.loans.of(item))
                .collect(),
            Expr::Parenthesized {
                expr: ref inner, ..
            }
            | Expr::Propagate {
                call: ref inner, ..
            }
            | Expr::Unary {
                operand: ref inner, ..
            } => self.loans.of(inner),
            Expr::If { .. } => self.loans.arm.clone(),
            _ => Sources::new(),
        };
        if !sources.is_empty() {
            self.loans.values.insert(expr.node_id().0, sources);
        }
        Ok(())
    }
}
