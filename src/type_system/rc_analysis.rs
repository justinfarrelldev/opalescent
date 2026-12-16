//! Last-use planning for compiler-owned values.
//!
//! A block executes sequentially, even when it is a loop body. An outer
//! owner can be inherited only by an exactly-once block or conditional edge,
//! and only if it is dead at the merge. Loop backedges do not inherit donors.
//! Nested uses conservatively keep owners live through their containing statement;
//! each edge recomputes last uses before lowering an allocation.
#![allow(
    clippy::pattern_type_mismatch,
    reason = "destructure borrowed AST nodes without copying them"
)]

pub mod obligations;
pub mod suspension;
use crate::ast::{Expr, LambdaBody, Stmt, StringPart};
extern crate alloc;
use alloc::collections::{BTreeMap, BTreeSet};
use alloc::vec::Vec;

/// Binding names whose lifetime can end immediately before each statement.
pub struct RcAnalysis<'ast> {
    /// Declaration-order cleanup stack for this frame's resolved local slots.
    registrations: Vec<usize>,
    /// A candidate must resolve to its original local owner during lowering.
    reuse_sources: BTreeMap<usize, Vec<&'ast str>>,
    /// Owners whose last use occurs inside this statement.
    dead_on_exit: BTreeMap<usize, Vec<&'ast str>>,
}

/// Reuse opportunities on both sides of an allocation statement.
#[derive(Clone, Copy, Default)]
pub struct ReuseSources<'ast, 'plan> {
    /// Owners no longer read when this statement starts.
    pub before: &'plan [&'ast str],
    /// Owners no longer read after all operands have been evaluated.
    pub after: &'plan [&'ast str],
}

/// Declaration position, or a declaration that may shadow an inherited owner.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum OwnerOrigin {
    /// This owner was already allocated when the block began.
    Inherited,
    /// This owner first becomes available after its declaration statement.
    Local(usize),
    /// The name is shadowed or does not identify one initialized local slot.
    Ambiguous,
}

impl<'ast> RcAnalysis<'ast> {
    /// Plan reuse at statement boundaries, ignoring non-executable comments.
    /// Each inherited owner has already been proved dead at this block's exit.
    pub fn analyze_block(
        statements: &'ast [Stmt],
        inherited: &[&'ast str],
    ) -> Result<Self, &'static str> {
        let mut locals = BTreeMap::new();
        locals.extend(inherited.iter().map(|&name| (name, OwnerOrigin::Inherited)));
        let mut uses = BTreeMap::new();
        let mut obscured_owners = BTreeSet::new();
        let mut following = BTreeMap::new();
        let mut previous = None;
        let mut first = None;
        for (index, statement) in statements.iter().enumerate() {
            if matches!(statement, Stmt::Comment { .. }) {
                continue;
            }
            if let Some(earlier) = previous.replace(index) {
                following.insert(earlier, index);
            } else {
                first = Some(index);
            }
            let mut register = |name: &'ast str, initialized: bool| {
                let origin = if initialized {
                    OwnerOrigin::Local(index)
                } else {
                    OwnerOrigin::Ambiguous
                };
                locals
                    .entry(name)
                    .and_modify(|existing| *existing = OwnerOrigin::Ambiguous)
                    .or_insert(origin);
            };
            match statement {
                Stmt::Let {
                    binding,
                    initializer,
                    ..
                } => {
                    register(&binding.name, initializer.is_some());
                }
                Stmt::LetDestructure { bindings, .. } => {
                    for binding in bindings {
                        register(&binding.name, false);
                    }
                }
                Stmt::Guard {
                    success_binding,
                    success_bindings,
                    ..
                } => {
                    if let Some(name) = success_binding {
                        register(name, false);
                    }
                    for binding in success_bindings {
                        register(&binding.name, false);
                    }
                }
                _ => {}
            }
            visit_statement(statement, false, &mut |name, obscured| {
                uses.insert(name, index);
                if obscured {
                    obscured_owners.insert(name);
                }
            });
        }

        let deaths = backwards_deaths(statements, &locals);
        let mut reuse_sources: BTreeMap<usize, Vec<&str>> = BTreeMap::new();
        let mut dead_on_exit: BTreeMap<usize, Vec<&str>> = BTreeMap::new();
        for (&name, &origin) in &locals {
            if obscured_owners.contains(name) {
                continue;
            }
            let last_read = deaths.get(&(origin, name)).copied();
            let (last_use, read_after_initialization) = match origin {
                OwnerOrigin::Local(index) => (
                    last_read.unwrap_or(index).max(index),
                    last_read.is_some_and(|read| read > index),
                ),
                OwnerOrigin::Inherited => {
                    let Some(last) = last_read else {
                        if let Some(index) = first {
                            reuse_sources.entry(index).or_default().push(name);
                        }
                        continue;
                    };
                    (last, true)
                }
                OwnerOrigin::Ambiguous => continue,
            };
            if read_after_initialization {
                dead_on_exit.entry(last_use).or_default().push(name);
            }
            if let Some(&next) = following.get(&last_use) {
                reuse_sources.entry(next).or_default().push(name);
            }
        }
        let plan = Self {
            registrations: obligations::registration_order(&locals),
            reuse_sources,
            dead_on_exit,
        };
        plan.verify(&uses, statements.len())?;
        obligations::verify(&plan, statements, &locals, &uses, &obscured_owners)?;
        Ok(plan)
    }

    /// Cross-check release edges against forward reads before generating IR.
    fn verify(&self, reads: &BTreeMap<&str, usize>, len: usize) -> Result<(), &'static str> {
        for (edges, after) in [(&self.reuse_sources, false), (&self.dead_on_exit, true)] {
            let mut consumed = BTreeSet::new();
            for (&index, names) in edges {
                for &name in names {
                    if index >= len
                        || !consumed.insert(name)
                        || reads
                            .get(name)
                            .is_some_and(|&last| last > index || (!after && last == index))
                    {
                        return Err("invalid RC edge: duplicate, unreachable, or still-live owner");
                    }
                }
            }
        }
        Ok(())
    }

    /// Sources dead on either normal edge surrounding an allocation statement.
    pub fn reuse_sources(&self, index: usize) -> ReuseSources<'ast, '_> {
        ReuseSources {
            before: self.reuse_sources.get(&index).map_or(&[], Vec::as_slice),
            after: self.dead_on_exit.get(&index).map_or(&[], Vec::as_slice),
        }
    }
}

/// A slot stays live through writes (overwriting consumes its old contents).
/// Nested statements summarize upward-exposed reads; branches meet by union.
/// A loop has two successors: its continuation and its own header. Solve only
/// for outer slots here; fresh body locals get a separate plan per iteration.
fn backwards_deaths<'ast>(
    statements: &'ast [Stmt],
    locals: &BTreeMap<&'ast str, OwnerOrigin>,
) -> BTreeMap<(OwnerOrigin, &'ast str), usize> {
    let mut deaths = BTreeMap::new();
    let mut live = BTreeSet::new();
    for (index, statement) in statements.iter().enumerate().rev() {
        let mut generate = |name: &'ast str, _: bool| {
            let Some(&origin) = locals.get(name) else {
                return;
            };
            // The initializer sees the previous binding, never the one it declares.
            if origin == OwnerOrigin::Ambiguous
                || matches!(origin, OwnerOrigin::Local(start) if start >= index)
            {
                return;
            }
            let slot = (origin, name);
            if live.insert(slot) {
                deaths.insert(slot, index);
            }
        };
        match statement {
            Stmt::For { iterable, body, .. } => {
                loop_reads(None, body, &mut generate);
                // Iterable evaluation is outside the backedge.
                visit_expression(iterable, false, &mut generate);
            }
            Stmt::While {
                condition, body, ..
            } => loop_reads(Some(condition), body, &mut generate),
            Stmt::Loop { body, .. } => loop_reads(None, body, &mut generate),
            _ => visit_statement(statement, false, &mut generate),
        }
    }
    deaths
}

/// Solve the header/body cycle for upward-exposed reads. The continuation
/// is already in the enclosing live set, so propagate only the delta. Break
/// and continue operands count as reads even when they bypass the tail.
fn loop_reads<'ast>(
    condition: Option<&'ast Expr>,
    body: &'ast Stmt,
    generate: &mut impl FnMut(&'ast str, bool),
) {
    let mut header = BTreeSet::new();
    let mut body_entry = BTreeSet::new();
    if let Some(expr) = condition {
        visit_expression(expr, false, &mut |name, _| {
            header.insert(name);
        });
    }
    visit_statement(body, false, &mut |name, _| {
        body_entry.insert(name);
    });
    // Slot writes also read the old owner. No outer slot is killed by a
    // local declaration, so the two monotone transfers require only unions.
    loop {
        let previous = (header.len(), body_entry.len());
        body_entry.extend(header.iter().copied());
        header.extend(body_entry.iter().copied());
        if previous == (header.len(), body_entry.len()) {
            break;
        }
    }
    for name in header {
        generate(name, false);
    }
}

/// Walk runtime uses, treating a nested lambda as a possible escaping capture.
fn visit_statement<'ast>(
    statement: &'ast Stmt,
    closure: bool,
    visit: &mut impl FnMut(&'ast str, bool),
) {
    match statement {
        Stmt::Testing { statement, .. } => {
            for expr in statement.expressions() {
                visit_expression(expr, closure, visit);
            }
        }
        Stmt::Let { initializer, .. } => {
            if let Some(expr) = initializer {
                visit_expression(expr, closure, visit);
            }
        }
        Stmt::LetDestructure {
            initializer: expr, ..
        }
        | Stmt::Defer { expr, .. }
        | Stmt::Expression { expr, .. } => {
            visit_expression(expr, closure, visit);
        }
        Stmt::Assignment { target, value, .. } => {
            visit_expression(target, closure, visit);
            visit_expression(value, closure, visit);
        }
        Stmt::Return { values, .. }
        | Stmt::Break { values, .. }
        | Stmt::Continue { values, .. } => {
            for value in values {
                visit_expression(&value.value, closure, visit);
            }
        }
        Stmt::Block { statements, .. } => {
            for nested in statements {
                visit_statement(nested, closure, visit);
            }
        }
        Stmt::If {
            condition,
            then_branch,
            else_branch,
            ..
        } => {
            visit_expression(condition, closure, visit);
            visit_statement(then_branch, closure, visit);
            if let Some(branch) = else_branch {
                visit_statement(branch, closure, visit);
            }
        }
        Stmt::For {
            iterable: expression,
            body,
            ..
        }
        | Stmt::While {
            condition: expression,
            body,
            ..
        }
        | Stmt::Using {
            acquisition: expression,
            body,
            ..
        } => {
            visit_expression(expression, closure, visit);
            visit_statement(body, closure, visit);
        }
        Stmt::Guard {
            expression,
            else_body,
            ..
        } => {
            visit_expression(expression, closure, visit);
            visit_statement(else_body, closure, visit);
        }
        Stmt::PropagateGuardError { error_binding, .. } => visit(error_binding, closure),
        Stmt::Loop { body, .. } => visit_statement(body, closure, visit),
        Stmt::Comment { .. } => {}
    }
}

/// Visit uses inside expressions and nested executable blocks.
#[expect(
    clippy::too_many_lines,
    reason = "exhaustively accounts for uses in every expression kind"
)]
fn visit_expression<'ast>(
    expr: &'ast Expr,
    closure: bool,
    visit: &mut impl FnMut(&'ast str, bool),
) {
    match expr {
        Expr::Identifier { name, .. } => visit(name, closure),
        Expr::Literal { .. } => {}
        Expr::Binary { left, right, .. }
        | Expr::Index {
            object: left,
            index: right,
            ..
        }
        | Expr::Refinement {
            value: left,
            variant: right,
            ..
        } => {
            visit_expression(left, closure, visit);
            visit_expression(right, closure, visit);
        }
        Expr::Unary { operand: expr, .. }
        | Expr::Member { object: expr, .. }
        | Expr::Constrain { value: expr, .. }
        | Expr::BorrowArgument { target: expr, .. }
        | Expr::Cast { expr, .. }
        | Expr::TypeOf { expr, .. }
        | Expr::Parenthesized { expr, .. } => visit_expression(expr, closure, visit),
        Expr::Call { callee, args, .. } => {
            visit_expression(callee, closure, visit);
            for arg in args {
                visit_expression(arg, closure, visit);
            }
        }
        Expr::Constructor {
            callee: receiver,
            fields,
            ..
        }
        | Expr::RecordUpdate {
            receiver, fields, ..
        } => {
            visit_expression(receiver, closure, visit);
            for field in fields {
                visit_expression(&field.value, closure, visit);
            }
        }
        Expr::Array { elements, .. } => {
            for element in elements {
                visit_expression(element, closure, visit);
            }
        }
        Expr::StringInterpolation { parts, .. } => {
            for part in parts {
                if let StringPart::Expression(interpolation) = part {
                    visit_expression(interpolation, closure, visit);
                }
            }
        }
        Expr::If {
            condition,
            then_branch,
            else_branch,
            ..
        } => {
            visit_expression(condition, closure, visit);
            visit_statement(then_branch, closure, visit);
            if let Some(branch) = else_branch {
                visit_statement(branch, closure, visit);
            }
        }
        Expr::Match {
            scrutinee, arms, ..
        } => {
            visit_expression(scrutinee, closure, visit);
            for arm in arms {
                if let Some(guard) = &arm.guard {
                    visit_expression(guard, closure, visit);
                }
                visit_expression(&arm.body, closure, visit);
            }
        }
        Expr::Loop { body, .. } => visit_statement(body, closure, visit),
        Expr::Lambda {
            body,
            captured_variables,
            ..
        } => {
            for name in captured_variables {
                visit(name, true);
            }
            match body {
                LambdaBody::Expression(body_expr) => visit_expression(body_expr, true, visit),
                LambdaBody::Block(statements) => {
                    for statement in statements {
                        visit_statement(statement, true, visit);
                    }
                }
            }
        }
        Expr::Guard {
            expr: guarded,
            binding_name,
            else_branch,
            ..
        } => {
            visit_expression(guarded, closure, visit);
            visit_statement(else_branch, closure, visit);
            // Evaluation publishes a new binding that can shadow a donor.
            visit(binding_name, true);
        }
        Expr::Propagate { call, cause, .. } => {
            visit_expression(call, closure, visit);
            if let Some(cause_expr) = cause {
                visit_expression(cause_expr, closure, visit);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    extern crate alloc;
    use super::{BTreeMap, RcAnalysis};
    #[test]
    fn rejects_premature_or_duplicate_ownership_edges() {
        let reads = BTreeMap::from([("slot", 1)]);
        let mut plan = RcAnalysis {
            registrations: alloc::vec![],
            reuse_sources: BTreeMap::from([(1, alloc::vec!["slot"])]),
            dead_on_exit: BTreeMap::new(),
        };
        assert!(plan.verify(&reads, 3).is_err());
        plan.reuse_sources = BTreeMap::from([(2, alloc::vec!["slot", "slot"])]);
        assert!(plan.verify(&reads, 3).is_err());
    }
}
