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
) -> Result<Option<inkwell::values::PointerValue<'ctx>>, CodegenError> {
    let ty = expected
        .filter(|ty| !matches!(**ty, CoreType::Variable(_)))
        .cloned()
        .unwrap_or_else(|| infer_core_type_from_expr(cg, env, expr));
    let value = codegen_expression(cg, env, expr, Some(&ty))?;
    let retain = result_ownership(cg, env, expr, &ty) == Ownership::Borrowed;
    let cold = crate::type_system::async_types::outcome(&ty).is_some();
    let slot = snapshot(cg, env, expr, ty, value, retain)?;
    Ok(cold.then_some(slot))
}

/// Publish either an evaluated argument or a retained method receiver.
fn snapshot<'ctx>(
    cg: &CodegenContext<'ctx>,
    env: &mut CodegenEnv<'ctx>,
    expr: &mut Expr,
    ty: CoreType,
    value: inkwell::values::BasicValueEnum<'ctx>,
    retain: bool,
) -> Result<inkwell::values::PointerValue<'ctx>, CodegenError> {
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
    Ok(alloca)
}

/// Recover the ordered success fields from the callable, not the erased
/// packet layout. In particular an array and a string are both pointers.
fn cleanup_results<'ctx>(
    cg: &CodegenContext<'ctx>,
    env: &CodegenEnv<'ctx>,
    action: &Expr,
) -> Option<Vec<CoreType>> {
    if let Expr::Unary {
        operator: crate::ast::UnaryOp::Await,
        ref operand,
        ..
    } = *action
    {
        let handle = infer_core_type_from_expr(cg, env, operand);
        let (results, _) = crate::type_system::async_types::outcome(&handle)?;
        return Some(results.to_vec());
    }
    let Expr::Call { ref callee, .. } = *action else {
        return None;
    };
    let CoreType::Function { return_types, .. } = infer_core_type_from_expr(cg, env, callee) else {
        return None;
    };
    Some(return_types)
}

/// Discard each initialized field of a deferred multi-result call.
fn invoke_cleanup<'ctx>(
    cg: &CodegenContext<'ctx>,
    env: &mut CodegenEnv<'ctx>,
    action: &Expr,
    primary: Option<inkwell::values::PointerValue<'ctx>>,
) -> Result<(), CodegenError> {
    if let Expr::Propagate {
        ref call,
        ref cause,
        ..
    } = *action
    {
        let results = cleanup_results(cg, env, call)
            .unwrap_or_else(|| vec![infer_core_type_from_expr(cg, env, call)]);
        let packet = codegen_expression(cg, env, call, None)?;
        return suspension::completed::discard_outcome(cg, packet, &results, None, |failure| {
            let prior = cause
                .as_deref()
                .map(|expr| {
                    crate::codegen::functions_call::lower_error_pointer_expression(
                        cg,
                        env,
                        expr,
                        "deferred cause",
                    )
                })
                .transpose()?;
            let error = crate::codegen::functions_call::attach_requested_error_cause(
                cg, env, failure, prior,
            )?;
            suspension::completed::record_cleanup(cg, env, primary, error)
        });
    }
    if let Some(results) = cleanup_results(cg, env, action).filter(|fields| fields.len() > 1) {
        let packet = codegen_expression(cg, env, action, None)?;
        return suspension::completed::drop_success(cg, packet, &results, false);
    }
    codegen_discarded_expression(cg, env, action)
}

impl<'ctx> CodegenEnv<'ctx> {
    /// Can an action suspend, assert, or displace a staged success?
    pub(in crate::codegen) fn needs_staged_exit(&self, depth: usize) -> bool {
        self.scope_stack
            .iter()
            .skip(depth)
            .any(|frame| !frame.deferred.is_empty())
            || self.has_close(depth, false)
    }

    /// Keep evaluated results outside the exiting scopes. Only the normal
    /// path transfers these owners; a native abort sees them as live slots.
    pub(in crate::codegen) fn cleanup_success(
        &mut self,
        cg: &CodegenContext<'ctx>,
        value: inkwell::values::BasicValueEnum<'ctx>,
        types: &[CoreType],
        transfers: &[String],
    ) -> Result<(), CodegenError> {
        if !self.needs_staged_exit(0) {
            return super::cleanup_return_scopes_preserving_codegen_env(cg, self, transfers);
        }
        self.enter_operand_scope();
        for (index, ty) in types.iter().enumerate() {
            let field = if types.len() == 1 {
                value
            } else {
                let position =
                    u32::try_from(index).map_err(|e| CodegenError::new(e.to_string()))?;
                cg.builder.build_extract_value(
                    value.into_struct_value(),
                    position,
                    "return.staged",
                )?
            };
            // A direct local return normally transfers its slot without a
            // retain. Give it a separate share so the original can retire
            // in lexical order, even before the first cleanup suspension.
            let local = types.len() == 1
                && transfers
                    .iter()
                    .any(|name| self.scope_stack.iter().any(|frame| frame.contains(name)));
            crate::codegen::binding_store::hold_managed_initializer(cg, self, ty, field, local)?;
        }
        self.drain_staged(cg, &[], |context, env, owners| {
            if env.has_checked_cleanup(0) {
                env.checked_success(context, 0, owners, Some((value, types)))
            } else {
                super::cleanup_return_scopes_preserving_codegen_env(context, env, owners)
            }
        })?;
        suspension::poll_drained(cg, self, None, Some((value, types)))
    }

    /// An outgoing error owns one string share, including when it is a
    /// retained guard error. A native assertion can displace it before
    /// publication, independently of the success packet.
    pub(in crate::codegen) fn cleanup_error<R>(
        &mut self,
        cg: &CodegenContext<'ctx>,
        error: inkwell::values::PointerValue<'ctx>,
        transfers: &[String],
        drain: impl FnOnce(&CodegenContext<'ctx>, &mut Self, &[String]) -> Result<R, CodegenError>,
    ) -> Result<R, CodegenError> {
        if !self.needs_staged_exit(0) {
            return drain(cg, self, transfers);
        }
        self.enter_operand_scope();
        crate::codegen::binding_store::hold_managed_initializer(
            cg,
            self,
            &CoreType::String,
            error.into(),
            false,
        )?;
        self.drain_staged(cg, transfers, drain)
    }

    /// Move the provisional frame outside all lexical actions. Nested abort
    /// exits see it as owned; only this normal exit transfers its fields.
    fn drain_staged<R>(
        &mut self,
        cg: &CodegenContext<'ctx>,
        transfers: &[String],
        drain: impl FnOnce(&CodegenContext<'ctx>, &mut Self, &[String]) -> Result<R, CodegenError>,
    ) -> Result<R, CodegenError> {
        let staged = self
            .scope_stack
            .pop()
            .ok_or_else(|| CodegenError::new("missing staged return"))?;
        let owners = staged.transfers.clone();
        self.scope_stack.insert(0, staged);
        let mut outgoing = transfers.to_vec();
        outgoing.extend_from_slice(&owners);
        let result = drain(cg, self, &outgoing);
        self.scope_stack.remove(0);
        for name in owners {
            self.variables.remove(&name);
        }
        result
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

    /// Keep direct dispatch (including test doubles) without manufacturing a closure.
    fn deferred_alias(&mut self, name: &str) -> String {
        let alias = self.next_name("defer.direct");
        let symbol = self
            .imported_functions
            .get(name)
            .cloned()
            .unwrap_or_else(|| name.to_owned());
        self.imported_functions.insert(alias.clone(), symbol);
        if let Some(signature) = self.imported_signatures.get(name).cloned() {
            self.imported_signatures.insert(alias.clone(), signature);
        }
        if let Some(modes) = self.source_borrow_modes.get(name).cloned() {
            self.source_borrow_modes.insert(alias.clone(), modes);
        }
        if let Some(target) = self.native_double_calls.get(name).cloned() {
            self.native_double_calls.insert(alias.clone(), target);
        }
        alias
    }

    /// Freeze source identity before a later declaration can shadow it.
    /// Calls through stored or computed values need an owned snapshot;
    /// direct functions only need a private alias retaining their source ABI.
    fn defer_callee(
        &mut self,
        cg: &CodegenContext<'ctx>,
        callee: &mut Expr,
        generics: &mut Option<Vec<crate::ast::Type>>,
        args: &[Expr],
    ) -> Result<CoreType, CodegenError> {
        if let Expr::Identifier { ref mut name, .. } = *callee {
            if !self.variables.contains_key(name) && !self.value_accessors.contains_key(name) {
                // Specialize before replacing nested calls with hidden slots.
                if let Some(alias) = crate::codegen::native_generics::call_alias(
                    cg,
                    self,
                    name,
                    generics.as_deref(),
                    args,
                    None,
                )? {
                    *name = alias;
                    *generics = None;
                } else {
                    *name = self.deferred_alias(name);
                }
                return Ok(infer_core_type_from_expr(cg, self, callee));
            }
        }
        let signature = infer_core_type_from_expr(cg, self, callee);
        if !matches!(signature, CoreType::Function { .. }) {
            return Err(CodegenError::new(
                "deferred callee has no concrete callable ABI",
            ));
        }
        capture(cg, self, callee, Some(&signature))?;
        Ok(signature)
    }

    /// Capture call operands without executing the call itself.
    pub(in crate::codegen) fn register_defer(
        &mut self,
        cg: &CodegenContext<'ctx>,
        expr: &Expr,
    ) -> Result<(), CodegenError> {
        let mut action = expr.clone();
        let delayed = match action {
            Expr::Propagate {
                ref mut call,
                ref mut cause,
                ..
            } => {
                // Match ordinary propagation: a guard in the callee or an
                // argument may publish a new binding with the cause's name.
                if let Some(prior) = cause.as_deref_mut() {
                    capture(cg, self, prior, Some(&CoreType::String))?;
                }
                call.as_mut()
            }
            _ => &mut action,
        };
        let call = match *delayed {
            Expr::Unary {
                operator: crate::ast::UnaryOp::Await,
                ref mut operand,
                ..
            } => operand.as_mut(),
            _ => delayed,
        };
        let Expr::Call {
            ref mut callee,
            ref mut generic_args,
            ref mut args,
            ..
        } = *call
        else {
            return Err(CodegenError::new("expected a deferred call"));
        };
        if matches!(**callee, Expr::Parenthesized { .. }) {
            **callee = callee.direct_callee().clone();
        }
        let label = match **callee {
            Expr::Identifier { ref name, .. } => name.clone(),
            Expr::Member { ref member, .. } => member.clone(),
            _ => "operation".to_owned(),
        };
        // Neither a consuming literal nor a group method has a standalone
        // operand ABI. Freeze the cold owner (including its typed visitor
        // and group lease) now; only the deferred await activates it.
        if self.batch_layouts.group_request(callee).is_some()
            || matches!(
                suspension::consumer(self, callee),
                Some(crate::type_system::async_types::Consumer::Batch(_))
            )
        {
            let slot = capture(cg, self, call, None)?
                .ok_or_else(|| CodegenError::new("missing deferred operation owner"))?;
            if let Expr::Identifier { ref name, .. } = *call {
                self.deferred_labels.insert(name.clone(), label);
            }
            return self.publish_defer(action, vec![slot]);
        }
        if suspension::channel::closes(self, callee) {
            if let Expr::Member { ref mut object, .. } = **callee {
                let ty = infer_core_type_from_expr(cg, self, object);
                let owner = suspension::channel::borrow(cg, self, object)?;
                let slot = snapshot(cg, self, object, ty, owner, true)?;
                self.scope_stack
                    .last_mut()
                    .ok_or_else(|| CodegenError::new("missing deferred close scope"))?
                    .close_borrows
                    .push(slot);
            }
            return self.publish_defer(action, Vec::new());
        }
        // A reply's endpoint and message share one declaration binder.
        // Resolve both before replacing either operand with its snapshot.
        let mut signature = self.defer_callee(cg, callee, generic_args, args)?;
        if suspension::channel::reply::operation(self, callee).is_some() {
            let types = suspension::channel::reply::endpoint(cg, self, args)
                .ok_or_else(|| CodegenError::new("missing deferred reply endpoint"))?;
            if let CoreType::Function {
                ref mut parameters, ..
            } = signature
            {
                for (slot, ty) in parameters.iter_mut().zip(<[_; 2]>::from(types)) {
                    *slot = ty;
                }
            }
        }
        if let Expr::Identifier { ref name, .. } = **callee {
            self.deferred_labels.insert(name.clone(), label);
        }
        let mut cleanup_inputs = Vec::new();
        for (index, arg) in args.iter_mut().enumerate() {
            if matches!(*arg, Expr::BorrowArgument { .. }) {
                return Err(CodegenError::new("defer requires owned arguments"));
            }
            let expected = match signature {
                CoreType::Function { ref parameters, .. } => parameters.get(index),
                _ => None,
            };
            cleanup_inputs.extend(capture(cg, self, arg, expected)?);
        }
        self.publish_defer(action, cleanup_inputs)
    }

    /// A loop owns its hidden receiver binding directly. No second capture
    /// is needed: publish the close just after this binding was initialized.
    pub(in crate::codegen) fn defer_receiver_close(
        &mut self,
        receiver: Expr,
    ) -> Result<(), CodegenError> {
        let span = receiver.span();
        let id = receiver.node_id();
        let callee = Expr::Member {
            object: Box::new(receiver),
            member: "close".to_owned(),
            span,
            id,
        };
        self.publish_defer(
            Expr::Call {
                callee: Box::new(callee),
                generic_args: None,
                args: Vec::new(),
                span,
                id,
            },
            Vec::new(),
        )
    }

    /// Commit only after all capture ownership transfers are complete.
    fn publish_defer(
        &mut self,
        action: Expr,
        cleanup_inputs: Vec<inkwell::values::PointerValue<'ctx>>,
    ) -> Result<(), CodegenError> {
        let frame = self
            .scope_stack
            .last_mut()
            .ok_or_else(|| CodegenError::new("defer outside a scope"))?;
        // A failed later operand must not protect the incomplete prefix.
        frame.cleanup_inputs.extend(cleanup_inputs);
        frame.deferred.push((frame.bindings.len(), action));
        Ok(())
    }

    /// Drain selected linear slots before lexical actions. Reverse traversal
    /// retires the current iteration's detached packet before its unread tail.
    /// Match shadowed owners by storage, not spelling.
    pub(super) fn retire_unobserved(
        &mut self,
        cg: &CodegenContext<'ctx>,
        transfers: &[(&String, inkwell::values::PointerValue<'ctx>)],
        selected: impl Fn(&CoreType) -> bool,
    ) -> Result<(), CodegenError> {
        use inkwell::values::AsValueRef;
        let mut owners = self
            .variables
            .values()
            .chain(
                self.scope_stack
                    .iter()
                    .flat_map(|frame| frame.shadows.values().map(|saved| &saved.binding)),
            )
            .filter(|binding| selected(&binding.core_type))
            .filter(|binding| !transfers.iter().any(|&(_, slot)| slot == binding.alloca))
            .map(|binding| (binding.alloca.as_value_ref(), binding.clone()))
            .collect::<super::BTreeMap<_, _>>();
        if owners.is_empty() {
            return Ok(());
        }
        for frame in self.scope_stack.iter_mut().rev() {
            for slot in frame.bindings.iter().rev().filter_map(|entry| entry.1) {
                if frame.cleanup_inputs.contains(&slot) || frame.retired_early.contains(&slot) {
                    continue;
                }
                if let Some(binding) = owners.remove(&slot.as_value_ref()) {
                    crate::codegen::binding_store::retire_binding(cg, &binding)?;
                    frame.retired_early.push(slot);
                }
            }
        }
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
                let function = current_function(cg)?;
                let shielded = suspension::can_unwind(function);
                if shielded {
                    suspension::shield(cg, true)?;
                }
                let previous = self.cleanup;
                let result = crate::codegen::native_abort::invoke_action(cg, self, |env| {
                    invoke_cleanup(cg, env, &action, error)
                });
                self.cleanup = previous;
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
            if expected.is_some_and(|slot| frame.retired_early.contains(&slot)) {
                self.variables.remove(&name);
                continue;
            }
            self.release_using_cleanup_obligation(cg, &name, transfers, error)?;
            self.release_scope_binding_value(cg, &name, transfers)?;
        }
        self.restore_frame_shadows(frame.shadows);
        Ok(())
    }
}
