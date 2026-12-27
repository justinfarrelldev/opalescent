//! Resolve heterogeneous submissions by lexical owner, not by method spelling.
//! Discover the union before checking exact request signatures, including
//! observations preceding submissions or occurring on a different branch.
use super::{TypeChecker, TypeError, async_effects::invalid};
use crate::ast::{AstNode, Expr, LetBinding, Stmt, Type};
use crate::token::Span;
use crate::type_system::{async_types, types::CoreType};
extern crate alloc;
use alloc::collections::BTreeMap;

/// Inferred errors for the active outer group and its nested managers.
#[derive(Clone, Default)]
pub(super) struct Groups {
    /// No effects, moves, diagnostics or inferred bindings from this pass escape.
    discovering: bool,
    /// Binding offsets distinguish nested scopes that reuse a name.
    errors: BTreeMap<usize, Vec<CoreType>>,
}

impl Groups {
    /// A guard on an early observation has only the intrinsic request
    /// failures until all submitted jobs have been visited. The final pass
    /// must still check the variant against the converged union.
    pub(super) fn pending_request_errors(&self, errors: &[CoreType]) -> bool {
        self.discovering && errors.iter().any(|error| {
            matches!(*error, CoreType::Generic {ref name,..} if name == "TaskGroupReentryError")
        })
    }

    /// During discovery only, request errors are lower bounds. Keep the
    /// cold void shape exact and defer equality of the provisional sets.
    pub(super) fn provisional(&self, left: &CoreType, right: &CoreType) -> bool {
        self.discovering
            && [left, right].into_iter().all(|ty| {
                let Some((&[CoreType::Unit], errors)) = async_types::outcome(ty) else {
                    return false;
                };
                !async_types::is_started(ty) && self.pending_request_errors(errors)
            })
    }
}

impl TypeChecker {
    /// Group cleanup is an implicit observation even without an explicit finish.
    pub(super) fn check_group_scope(
        &mut self,
        binding: &LetBinding,
        acquisition: &Expr,
        body: &Stmt,
        expected: Option<&[CoreType]>,
    ) -> Result<(), TypeError> {
        let key = binding.span.start.offset;
        if self.context.groups.discovering {
            self.context.groups.errors.entry(key).or_default();
            return self.type_check_stmt_with_return(body, expected);
        }
        let outer = self.context.groups.errors.is_empty();
        if outer {
            // Submitting another group's request introduces a dependency.
            // Monotone union of the finite submitted leaves also handles
            // cycles; restart from the same lexical state on every pass.
            let mut known = BTreeMap::new();
            loop {
                let mut probe = self.clone();
                probe.context.groups.discovering = true;
                probe.context.groups.errors.clone_from(&known);
                probe.check_group_scope(binding, acquisition, body, expected)?;
                if probe.context.groups.errors == known {
                    self.context.groups.errors = known;
                    break;
                }
                known = probe.context.groups.errors;
            }
        }
        let errors = self
            .context
            .groups
            .errors
            .get(&key)
            .cloned()
            .unwrap_or_default();
        let result = self.type_check_stmt_with_return(body, expected);
        if outer {
            self.context.groups.errors.clear();
        }
        result?;
        if !errors.is_empty() {
            self.ensure_escaping_errors_allowed(binding.span, &errors, binding.span)?;
        }
        // The outer propagate expression identifies the lexical registration,
        // distinct from the constructor's own limit-validation signature.
        self.context.batch_layouts.record(
            acquisition,
            async_types::promise(CoreType::Unit, errors, false),
        );
        Ok(())
    }

    /// Resolve before operand checking: a forwarding call snapshots actual
    /// effects before the callee's checked packet layout is available.
    pub(super) fn group_receiver<'ast>(
        &self,
        callee: &'ast Expr,
    ) -> Option<(&'ast Expr, &'ast str, usize)> {
        let Expr::Member {
            ref object,
            ref member,
            ..
        } = *callee.direct_callee()
        else {
            return None;
        };
        let Expr::Identifier {
            name: ref local, ..
        } = *object.direct_callee()
        else {
            return None;
        };
        let binding = self.symbol_table.lookup(local)?;
        let CoreType::Generic {
            ref name,
            ref type_args,
        } = binding.core_type
        else {
            return None;
        };
        (name == "TaskGroup" && type_args.is_empty()).then_some((
            object,
            member,
            binding.source_location.start.offset,
        ))
    }

    /// Only a registered, directly bound manager may originate a request.
    pub(super) fn check_group_call(
        &mut self,
        callee: &Expr,
        generics: Option<&[Type]>,
        args: &[Expr],
        span: Span,
    ) -> Result<Option<CoreType>, TypeError> {
        let Some((object, member, key)) = self.group_receiver(callee) else {
            return Ok(None);
        };
        if !self.context.groups.errors.contains_key(&key) || generics.is_some() {
            return Err(invalid(span, "use a scoped task group directly"));
        }
        self.type_check_expr(object)?;
        match (member, args) {
            ("submit", &[ref job]) => {
                let ty = self.type_check_expr(job)?;
                let Some((&[CoreType::Unit], errors)) = async_types::outcome(&ty) else {
                    return Err(invalid(
                        job.span(),
                        "group.submit requires a cold void operation",
                    ));
                };
                if async_types::is_started(&ty) {
                    return Err(invalid(
                        job.span(),
                        "group.submit requires cold work, not a started handle",
                    ));
                }
                if self.context.groups.discovering {
                    let union = self.context.groups.errors.entry(key).or_default();
                    union.extend_from_slice(errors);
                    *union = async_types::canonical_errors(core::mem::take(union));
                }
                self.context.batch_layouts.record(job, ty);
                self.freeze_operand(job);
            }
            ("finish", &[]) => {}
            ("finish", &[_]) | ("shutdown_gracefully", &[_, _]) => {
                for duration in args {
                    self.check_milliseconds(
                        duration,
                        "shutdown budgets must be int32 milliseconds",
                    )?;
                }
            }
            _ => {
                return Err(invalid(
                    span,
                    "expected group.submit(work()), group.finish(), group.finish(report_ms) or group.shutdown_gracefully(grace_ms, cleanup_ms)",
                ));
            }
        }
        let mut errors = self
            .context
            .groups
            .errors
            .get(&key)
            .cloned()
            .unwrap_or_default();
        if member != "submit" && !args.is_empty() {
            errors.push(CoreType::Generic {
                name: "InvalidDurationError".to_owned(),
                type_args: Vec::new(),
            });
        }
        // A cold method can run after lexical close or inside a
        // descendant of this manager. Even a group with only infallible
        // members therefore uses the checked request packet ABI.
        for failure in ["TaskGroupClosedError", "TaskGroupReentryError"] {
            errors.push(CoreType::Generic {
                name: failure.to_owned(),
                type_args: Vec::new(),
            });
        }
        let request =
            async_types::promise(CoreType::Unit, async_types::canonical_errors(errors), false);
        self.context
            .operations
            .requests
            .insert(callee.node_id().0, key);
        self.context.batch_layouts.record(callee, request.clone());
        Ok(Some(request))
    }
}
