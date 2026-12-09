//! Last-use planning for compiler-owned values.
//!
//! A block is executed sequentially, even when the block itself is a loop body.
//! A candidate must be introduced in that block: reusing an outer binding from
//! a branch or loop could invalidate the untaken path or the next iteration.
//! Nested uses conservatively keep a value live until their enclosing statement
//! finishes. The allocator separately checks ownership, layout, and uniqueness.
#![allow(
    clippy::pattern_type_mismatch,
    reason = "destructure borrowed AST nodes without copying them"
)]

use crate::ast::{Expr, LambdaBody, Stmt, StringPart};
extern crate alloc;
use alloc::collections::{BTreeMap, BTreeSet};
use alloc::vec::Vec;

/// Binding names whose lifetime can end immediately before each statement.
pub struct RcAnalysis<'ast> {
    /// A candidate must resolve to its original local owner during lowering.
    reuse_sources: BTreeMap<usize, Vec<&'ast str>>,
}

impl<'ast> RcAnalysis<'ast> {
    /// Plan reuse at statement boundaries, ignoring non-executable comments.
    pub fn analyze_block(statements: &'ast [Stmt]) -> Self {
        let mut locals = BTreeMap::new();
        let mut uses = BTreeMap::new();
        let mut captured = BTreeSet::new();
        let mut following = BTreeMap::new();
        let mut previous = None;
        for (index, statement) in statements.iter().enumerate() {
            if matches!(statement, Stmt::Comment { .. }) {
                continue;
            }
            if let Some(earlier) = previous.replace(index) {
                following.insert(earlier, index);
            }
            let mut register = |name: &'ast str, initialized: bool| {
                locals
                    .entry(name)
                    .and_modify(|origin| *origin = None)
                    .or_insert_with(|| initialized.then_some(index));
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
            visit_statement(statement, false, &mut |name, inside_closure| {
                uses.insert(name, index);
                if inside_closure {
                    captured.insert(name);
                }
            });
        }

        let mut reuse_sources: BTreeMap<usize, Vec<&str>> = BTreeMap::new();
        for (name, origin) in locals {
            let Some(origin_index) = origin else { continue };
            if captured.contains(name) {
                continue;
            }
            let last_use = uses
                .get(name)
                .copied()
                .unwrap_or(origin_index)
                .max(origin_index);
            if let Some(&next) = following.get(&last_use) {
                reuse_sources.entry(next).or_default().push(name);
            }
        }
        Self { reuse_sources }
    }

    /// Sources dead on the normal edge into this statement.
    pub fn reuse_sources(&self, index: usize) -> &[&'ast str] {
        self.reuse_sources.get(&index).map_or(&[], Vec::as_slice)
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
            else_branch,
            ..
        } => {
            visit_expression(guarded, closure, visit);
            visit_statement(else_branch, closure, visit);
        }
        Expr::Propagate { call, cause, .. } => {
            visit_expression(call, closure, visit);
            if let Some(cause_expr) = cause {
                visit_expression(cause_expr, closure, visit);
            }
        }
    }
}
