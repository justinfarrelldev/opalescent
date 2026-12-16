//! Registration publishes argument owners left to right. Only the completed
//! prefix is visible if a later operand exits; the action becomes live last.
use super::{CodegenContext, CodegenEnv, CodegenError, Expr, OwnershipFrame};
use crate::ast::AstNode;
use crate::codegen::{
    binding_store::{Ownership, initialize_binding_value, result_ownership},
    expressions::{VariableBinding, codegen_expression, current_function},
    statements::{codegen_discarded_expression, inference::infer_core_type_from_expr},
    suspension,
};
use crate::type_system::types::CoreType;

/// Snapshot into a normal lexical slot so all exits, including a failed
/// subsequent registration, use the same publication and retirement events.
fn capture<'ctx>(
    cg: &CodegenContext<'ctx>,
    env: &mut CodegenEnv<'ctx>,
    expr: &mut Expr,
    expected: Option<&CoreType>,
) -> Result<(), CodegenError> {
    let ty = expected
        .filter(|ty| !matches!(**ty, CoreType::Variable(_)))
        .cloned()
        .unwrap_or_else(|| infer_core_type_from_expr(cg, env, expr));
    let value = codegen_expression(cg, env, expr, Some(&ty))?;
    let retain = result_ownership(cg, env, expr, &ty) == Ownership::Borrowed;
    let name = env.next_name("defer.capture");
    let alloca = cg.builder.build_alloca(value.get_type(), &name)?;
    env.variables.insert(
        name.clone(),
        VariableBinding {
            alloca,
            core_type: ty,
            length: None,
            capacity: None,
            is_mutable: false,
        },
    );
    env.register_scope_binding(&name);
    initialize_binding_value(cg, env, &name, value, "defer.capture", retain)?;
    *expr = Expr::Identifier {
        name,
        span: expr.span(),
        id: expr.node_id(),
    };
    Ok(())
}

impl<'ctx> CodegenEnv<'ctx> {
    /// Does the exiting prefix invoke any user cleanup?
    pub(in crate::codegen) fn has_deferred_since(&self, depth: usize) -> bool {
        self.scope_stack
            .iter()
            .skip(depth)
            .any(|frame| !frame.deferred.is_empty())
    }

    /// A break's destinations are initialized but not yet visible in the
    /// outer scope. Give them temporary lexical identities on this edge only.
    pub(in crate::codegen) fn cleanup_staged_break(
        &mut self,
        cg: &CodegenContext<'ctx>,
        depth: usize,
        staged: Vec<VariableBinding<'ctx>>,
    ) -> Result<(), CodegenError> {
        let mut owners = OwnershipFrame::default();
        for binding in staged {
            let name = self.next_name("break.staged");
            owners.bindings.push((name.clone(), Some(binding.alloca)));
            self.variables.insert(name, binding);
        }
        self.scope_stack.insert(depth, owners);
        let result = super::cleanup_scopes_to_depth_preserving_codegen_env(
            cg,
            self,
            depth.saturating_add(1),
            &[],
        );
        for (name, _) in self.scope_stack.remove(depth).bindings {
            self.variables.remove(&name);
        }
        result
    }

    /// Capture call operands without executing the call itself.
    pub(in crate::codegen) fn register_defer(
        &mut self,
        cg: &CodegenContext<'ctx>,
        expr: &Expr,
    ) -> Result<(), CodegenError> {
        let mut action = expr.clone();
        let call = match action {
            Expr::Unary {
                operator: crate::ast::UnaryOp::Await,
                ref mut operand,
                ..
            } => operand.as_mut(),
            _ => &mut action,
        };
        let Expr::Call {
            ref mut callee,
            ref mut args,
            ..
        } = *call
        else {
            return Err(CodegenError::new("expected infallible cleanup call"));
        };
        let Expr::Identifier { ref name, .. } = **callee else {
            return Err(CodegenError::new("expected named cleanup function"));
        };
        let signature = infer_core_type_from_expr(cg, self, callee);
        if self.variables.contains_key(name) {
            capture(cg, self, callee, Some(&signature))?;
        }
        for (index, arg) in args.iter_mut().enumerate() {
            if matches!(*arg, Expr::BorrowArgument { .. }) {
                return Err(CodegenError::new("defer requires owned arguments"));
            }
            let expected = match signature {
                CoreType::Function { ref parameters, .. } => parameters.get(index),
                _ => None,
            };
            capture(cg, self, arg, expected)?;
        }
        let frame = self
            .scope_stack
            .last_mut()
            .ok_or_else(|| CodegenError::new("defer outside a scope"))?;
        frame.deferred.push((frame.bindings.len(), action));
        Ok(())
    }

    /// Actions and using owners share lexical order. Keep the unexecuted
    /// prefix visible to native assertion unwind, never the active action.
    pub(super) fn retire_frame(
        &mut self,
        cg: &CodegenContext<'ctx>,
        mut frame: OwnershipFrame<'ctx>,
        transfers: &[String],
        error: Option<inkwell::values::PointerValue<'ctx>>,
    ) -> Result<(), CodegenError> {
        loop {
            while frame
                .deferred
                .last()
                .is_some_and(|&(depth, _)| depth == frame.bindings.len())
            {
                let (_, action) = frame
                    .deferred
                    .pop()
                    .ok_or_else(|| CodegenError::new("missing deferred action"))?;
                self.scope_stack.push(frame);
                let shielded = suspension::can_unwind(current_function(cg)?);
                if shielded {
                    suspension::shield(cg, true)?;
                }
                let previous = core::mem::replace(&mut self.shielded_cleanup, shielded);
                let result = codegen_discarded_expression(cg, self, &action);
                self.shielded_cleanup = previous;
                result?;
                if shielded {
                    suspension::shield(cg, false)?;
                }
                frame = self
                    .scope_stack
                    .pop()
                    .ok_or_else(|| CodegenError::new("missing cleanup frame"))?;
            }
            let Some((name, expected)) = frame.bindings.pop() else {
                break;
            };
            if expected.is_none() || self.variables.get(&name).map(|owner| owner.alloca) != expected
            {
                return Err(CodegenError::new(format!(
                    "missing or replaced cleanup slot: {name}"
                )));
            }
            self.release_using_cleanup_obligation(cg, &name, transfers, error)?;
            self.release_scope_binding_value(cg, &name, transfers)?;
        }
        self.restore_frame_shadows(frame.shadows);
        Ok(())
    }
}
