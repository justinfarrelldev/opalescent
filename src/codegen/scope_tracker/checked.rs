//! Error ownership while executing checked cleanup. The accumulator is an
//! ordinary provisional string owner, outside the lexical prefix it drains.
use super::{CodegenContext, CodegenEnv, CodegenError, Expr};
use crate::codegen::{binding_store, expressions::current_function, functions_call, suspension};
use crate::type_system::types::CoreType;
use inkwell::values::{BasicValueEnum, PointerValue};

impl<'ctx> CodegenEnv<'ctx> {
    /// Only registered task groups need an asynchronous join. Displaced
    /// acquisition packets still contain cold, unattached managers.
    pub(super) fn close_registered(
        &self,
        cg: &CodegenContext<'ctx>,
        obligation: &crate::codegen::expressions::UsingCleanupObligation<'ctx>,
        handle: PointerValue<'ctx>,
        primary: Option<PointerValue<'ctx>>,
    ) -> Result<(), CodegenError> {
        let binding = self
            .variables
            .get(&obligation.binding_name)
            .ok_or_else(|| CodegenError::new("missing registered cleanup slot"))?;
        let error = if obligation.cleanup_operation == "task_group_close" {
            Some(suspension::group::close(
                cg,
                binding,
                handle,
                primary,
                self.cleanup.aborting(),
            )?)
        } else {
            suspension::ownership::retire_registered(cg, binding, &obligation.cleanup_operation)?;
            super::emit_resource_close(
                cg,
                &obligation.cleanup_operation,
                !obligation.cleanup_errors.is_empty(),
                handle,
                false,
            )?
        };
        if let Some(error) = error {
            suspension::completed::record_close(cg, self, primary, error)?;
        }
        Ok(())
    }

    /// One authority bit per registered owner, never per close attempt.
    /// Its initializing store must dominate both sides of every branch.
    pub(in crate::codegen) fn close_authority(
        &mut self,
        cg: &CodegenContext<'ctx>,
        name: &str,
    ) -> Result<PointerValue<'ctx>, CodegenError> {
        if let Some(flag) = self
            .using_cleanup_obligations
            .iter()
            .rev()
            .find(|close| close.binding_name == name)
            .and_then(|close| close.runtime_consumed_flag)
        {
            return Ok(flag);
        }
        let bit = cg.context.bool_type();
        let flag = cg
            .builder
            .build_alloca(bit, &self.next_name("using.cleanup.consumed"))?;
        cg.builder.build_store(flag, bit.const_zero())?;
        self.set_using_cleanup_runtime_consumed_flag(name, flag);
        Ok(flag)
    }

    /// A shadow hides the name, but not the close obligation on its storage.
    fn any_close(
        &self,
        depth: usize,
        matches: impl Fn(&crate::codegen::expressions::UsingCleanupObligation<'ctx>) -> bool,
    ) -> bool {
        let exiting = |name: &str, slot| {
            self.scope_stack
                .iter()
                .skip(depth)
                .any(|frame| frame.owns(name, slot))
        };
        let active = |close: &crate::codegen::expressions::UsingCleanupObligation<'ctx>| {
            !close.consumed && matches(close)
        };
        self.using_cleanup_obligations.iter().any(|close| {
            active(close)
                && self
                    .variables
                    .get(&close.binding_name)
                    .is_some_and(|binding| exiting(&close.binding_name, binding.alloca))
        }) || self.scope_stack.iter().skip(depth).any(|frame| {
            frame.shadows.iter().any(|(name, saved)| {
                saved.using_cleanup.as_ref().is_some_and(active)
                    && exiting(name, saved.binding.alloca)
            })
        })
    }

    /// Include hidden bindings on the lexical exit path.
    pub(super) fn has_close(&self, depth: usize, checked_only: bool) -> bool {
        self.any_close(depth, |close| {
            !checked_only || !close.cleanup_errors.is_empty()
        })
    }

    /// Lexical joins deliver child notes after ordinary starts have drained.
    /// Defer attachment until both sources can be sorted by admission.
    pub(in crate::codegen) fn joins_managers(&self) -> bool {
        self.any_close(0, |close| {
            matches!(
                close.cleanup_operation.as_str(),
                "task_group_close" | "stream_end"
            )
        })
    }

    /// Both direct propagation and guard forwarding must preserve the primary
    /// through even an infallible manager close: a body error selects cancel.
    pub(in crate::codegen) fn stages_body_error(&self) -> bool {
        self.has_checked_cleanup(0) || self.joins_managers()
    }

    /// Check the remaining action list, not already consumed registrations.
    pub(in crate::codegen) fn has_checked_cleanup(&self, depth: usize) -> bool {
        self.has_close(depth, true)
            || self.scope_stack.iter().skip(depth).any(|frame| {
                frame
                    .deferred
                    .iter()
                    .any(|entry| matches!(entry.1, Expr::Propagate { .. }))
            })
    }

    /// Keep an initialized, nullable error slot live through every wait. An
    /// assertion sees the slot on its own cleanup edge; only a completed
    /// drain transfers the final primary back to the enclosing return.
    fn drain_checked(
        &mut self,
        cg: &CodegenContext<'ctx>,
        depth: usize,
        transfers: &[String],
        body: Option<PointerValue<'ctx>>,
        pending_decision: bool,
    ) -> Result<PointerValue<'ctx>, CodegenError> {
        let initial = body.unwrap_or_else(|| {
            cg.context
                .i8_type()
                .ptr_type(inkwell::AddressSpace::default())
                .const_null()
        });
        self.enter_operand_scope();
        let slot =
            binding_store::hold_managed_value(cg, self, &CoreType::String, initial.into(), false)?
                .ok_or_else(|| CodegenError::new("missing cleanup error owner"))?;
        let mut frame = self
            .scope_stack
            .pop()
            .ok_or_else(|| CodegenError::new("missing cleanup accumulator frame"))?;
        frame.pending_cleanup = pending_decision.then_some(slot);
        self.scope_stack.insert(depth, frame);
        self.drain_frames(
            cg,
            depth.saturating_add(1),
            transfers,
            Some(slot),
            depth == 0,
        )?;
        let error = cg
            .builder
            .build_load(slot, "cleanup.outgoing")?
            .into_pointer_value();
        self.finish_construction(cg)?;
        Ok(error)
    }

    /// A source return emits a terminal edge, not a change in the compiler's
    /// view of sibling paths.
    pub(in crate::codegen) fn checked_return(
        &mut self,
        cg: &CodegenContext<'ctx>,
        transfers: &[String],
        body: Option<PointerValue<'ctx>>,
    ) -> Result<PointerValue<'ctx>, CodegenError> {
        // Managers are joined by lexical cleanup, after ordinary starts.
        // Keep all sibling notes staged until the last manager has delivered
        // its cancelled members, including when the body already failed.
        let managers = self.joins_managers();
        let error =
            self.preserving_owners(|env| env.drain_checked(cg, 0, transfers, body, managers))?;
        if managers {
            return Ok(suspension::supervision::attach_joined(cg, error)?.into_pointer_value());
        }
        Ok(error)
    }

    /// Preserve the compile-time lexical prefix while emitting an exit branch.
    pub(super) fn preserving_owners<R>(&mut self, emit: impl FnOnce(&mut Self) -> R) -> R {
        let variables = self.variables.clone();
        let indices = self.variable_field_indices.clone();
        let aliases = self.variable_field_aliases.clone();
        let scopes = self.scope_stack.clone();
        let obligations = self.using_cleanup_obligations.clone();
        let result = emit(self);
        self.variables = variables;
        self.variable_field_indices = indices;
        self.variable_field_aliases = aliases;
        self.scope_stack = scopes;
        self.using_cleanup_obligations = obligations;
        result
    }

    /// A provisional identity can still lose to inherited cancellation.
    /// Keep both child notes and cleanup siblings independent until then.
    pub(in crate::codegen) fn pending_decision(&self, slot: PointerValue<'ctx>) -> bool {
        self.scope_stack
            .iter()
            .rev()
            .any(|frame| frame.pending_cleanup == Some(slot))
    }

    /// The acquisition packet may already have closed a late handle. Root
    /// its private failure before joining children or invoking other cleanup.
    pub(in crate::codegen) fn checked_stop(
        &mut self,
        cg: &CodegenContext<'ctx>,
        late: Option<PointerValue<'ctx>>,
    ) -> Result<(), CodegenError> {
        let error = self.preserving_owners(|env| env.drain_checked(cg, 0, &[], late, true))?;
        self.arbitrate_cleanup(cg, 0, error, None)
    }

    /// A failing cleanup displaces every staged success share. A nested
    /// lexical exit instead propagates through the still-live outer scopes.
    pub(in crate::codegen) fn checked_success(
        &mut self,
        cg: &CodegenContext<'ctx>,
        depth: usize,
        transfers: &[String],
        staged: Option<(BasicValueEnum<'ctx>, &[CoreType])>,
    ) -> Result<(), CodegenError> {
        let function = current_function(cg)?;
        let pending = suspension::can_unwind(function);
        let error = if depth == 0 {
            self.preserving_owners(|env| env.drain_checked(cg, 0, transfers, None, pending))?
        } else {
            self.drain_checked(cg, depth, transfers, None, true)?
        };
        self.arbitrate_cleanup(cg, depth, error, staged)
    }

    /// Stop and success share one error arbitration path after the drain.
    fn arbitrate_cleanup(
        &mut self,
        cg: &CodegenContext<'ctx>,
        depth: usize,
        error: PointerValue<'ctx>,
        staged: Option<(BasicValueEnum<'ctx>, &[CoreType])>,
    ) -> Result<(), CodegenError> {
        let function = current_function(cg)?;
        let failed = cg.context.append_basic_block(function, "cleanup.failed");
        let success = cg.context.append_basic_block(function, "cleanup.success");
        let ok = cg.builder.build_is_null(error, "cleanup.ok")?;
        cg.builder.build_conditional_branch(ok, success, failed)?;
        cg.builder.position_at_end(failed);
        if let Some((value, types)) = staged {
            suspension::completed::drop_success(cg, value, types, false)?;
        }
        if depth == 0 {
            if suspension::can_unwind(function) {
                suspension::poll_drained(cg, self, Some(error), None)?;
                // Only the async frame publishes joined child failures. It
                // commits pending siblings after those children, not here.
                if !suspension::needs_frame(function) {
                    suspension::completed::commit_cleanup(cg, error)?;
                }
            }
            functions_call::emit_function_default_return(cg, function, Some(error))?;
        } else {
            suspension::poll_scope_exit(cg, self, Some(error))?;
            // The outer terminal drain must join children before attaching
            // these siblings. Synchronous frames have no child list.
            if !suspension::needs_frame(function) {
                suspension::completed::commit_cleanup(cg, error)?;
            }
            functions_call::emit_cleanup_aware_error_return(cg, self, function, Some(error), &[])?;
        }
        cg.builder.position_at_end(success);
        Ok(())
    }

    /// A checked action can replace the pointer with a private identity.
    /// Infallible actions preserve the original aggregate unchanged.
    pub(in crate::codegen) fn emit_error_return(
        &mut self,
        cg: &CodegenContext<'ctx>,
        error: PointerValue<'ctx>,
        aggregate: BasicValueEnum<'ctx>,
    ) -> Result<(), CodegenError> {
        if self.stages_body_error() {
            return functions_call::emit_cleanup_aware_error_return(
                cg,
                self,
                current_function(cg)?,
                Some(error),
                &[],
            );
        }
        self.cleanup_error(
            cg,
            error,
            &[],
            super::cleanup_return_scopes_preserving_codegen_env,
        )?;
        cg.emit_application_return(Some(aggregate))?;
        Ok(())
    }

    /// Void returns have no displaced success payload to drop.
    pub(in crate::codegen) fn cleanup_void(
        &mut self,
        cg: &CodegenContext<'ctx>,
    ) -> Result<(), CodegenError> {
        let staged = self.needs_staged_exit(0);
        if self.has_checked_cleanup(0) {
            self.checked_success(cg, 0, &[], None)?;
        } else {
            super::cleanup_return_scopes_preserving_codegen_env(cg, self, &[])?;
        }
        if staged {
            suspension::poll_drained(cg, self, None, None)?;
        }
        Ok(())
    }
}
