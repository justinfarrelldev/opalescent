#![allow(
    clippy::all,
    clippy::missing_docs_in_private_items,
    clippy::needless_pass_by_ref_mut,
    reason = "internal codegen scope tracking and cleanup module"
)]

extern crate alloc;
mod checked;
mod deferred;
#[cfg(test)]
mod identity_tests;
mod operands;

use crate::ast::{Expr, LetBinding, Stmt};
use crate::codegen::context::CodegenContext;
use crate::codegen::error::CodegenError;
use crate::codegen::expressions::CodegenEnv;
use crate::codegen::expressions_array::infer_expression_core_type;
use crate::type_system::type_mapping::ast_type_to_core_type;
use crate::type_system::types::CoreType;
use alloc::borrow::ToOwned;
use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::vec::Vec;
use inkwell::AddressSpace;
use inkwell::types::BasicType;

pub(crate) const MALLOC_STRING_CLEANUP_KEY: &str = "__opal_cleanup_kind__";
pub(crate) const MALLOC_STRING_CLEANUP_VALUE: &str = "malloc_string";

/// Ownership and visibility state for one lexical frame.
#[derive(Clone, Debug, Default)]
pub struct OwnershipFrame<'context> {
    /// Lowered storage identity is stable even when a shadow changes its name.
    bindings: Vec<(String, Option<inkwell::values::PointerValue<'context>>)>,
    /// Lexical template aliases require no runtime slot or cleanup.
    pub(super) templates: BTreeMap<String, String>,
    /// Deferred actions paired with the owner prefix at registration.
    deferred: Vec<(usize, Expr)>,
    /// Accumulator whose sibling destinations depend on a pending stop poll.
    pub(super) pending_cleanup: Option<inkwell::values::PointerValue<'context>>,
    /// Cold operands committed to cleanup, not abandoned body work.
    cleanup_inputs: Vec<inkwell::values::PointerValue<'context>>,
    /// Already retired before lexical actions. Preserve registration positions.
    retired_early: Vec<inkwell::values::PointerValue<'context>>,
    /// Synthetic frames protect temporaries but never introduce lexical names.
    operand_frame: bool,
    /// Initial jump into a repeated expression, before its first evaluation.
    repetition: Option<operands::Repetition<'context>>,
    /// Temporary slots whose owners transfer on successful construction only.
    transfers: Vec<String>,
    /// Declared result ABI of the nearest source function, when available.
    fallible: Option<bool>,
    /// Caller slots protected by a readonly parameter contract. Match by
    /// address, not by name: a local may shadow a readonly parameter.
    readonly: Vec<inkwell::values::PointerValue<'context>>,
    // Retained for a deferred close, not authority to start a new pull.
    close_borrows: Vec<inkwell::values::PointerValue<'context>>,
    /// Hidden outer bindings, restored when this frame is left.
    shadows: BTreeMap<String, ShadowedSlot<'context>>,
}

/// Storage and field metadata of an outer binding hidden by a declaration.
#[derive(Clone, Debug)]
struct ShadowedSlot<'context> {
    /// The original storage and type, not a second ownership reference.
    binding: crate::codegen::expressions::VariableBinding<'context>,
    /// Field access metadata of the original value.
    field_indices: Option<BTreeMap<String, u32>>,
    /// Field and cleanup annotations of the original value.
    field_aliases: Option<BTreeMap<String, String>>,
    /// Resource cleanup registered for this particular slot, if any.
    using_cleanup: Option<crate::codegen::expressions::UsingCleanupObligation<'context>>,
}

impl OwnershipFrame<'_> {
    /// Test whether this frame owns the visible binding name.
    pub fn contains(&self, name: &str) -> bool {
        self.bindings.iter().any(|owner| owner.0 == name)
    }

    /// Never donate or release a same-named replacement for a planned slot.
    pub(super) fn owns(&self, name: &str, address: inkwell::values::PointerValue<'_>) -> bool {
        self.bindings
            .iter()
            .any(|owner| owner.0 == name && owner.1 == Some(address))
    }
}

impl<'context> CodegenEnv<'context> {
    #[must_use]
    pub fn enter_scope(&mut self) -> usize {
        self.scope_stack.push(OwnershipFrame::default());
        self.scope_stack.len()
    }

    #[must_use]
    pub fn current_scope_depth(&self) -> usize {
        self.scope_stack.len()
    }

    /// Static template aliases and runtime variables both take precedence
    /// over intrinsics and builtin result types with the same spelling.
    pub(super) fn shadows_import(&self, name: &str) -> bool {
        self.variables.contains_key(name)
            || self
                .scope_stack
                .iter()
                .rev()
                .any(|frame| frame.templates.contains_key(name))
    }

    pub fn enter_function_frame(&mut self, fallible: bool) {
        self.scope_stack.push(OwnershipFrame {
            fallible: Some(fallible),
            ..OwnershipFrame::default()
        });
    }

    pub fn declared_fallibility(&self) -> Option<bool> {
        self.scope_stack
            .iter()
            .rev()
            .find_map(|frame| frame.fallible)
    }

    pub fn register_readonly_parameter(&mut self, slot: inkwell::values::PointerValue<'context>) {
        if let Some(frame) = self.scope_stack.last_mut() {
            frame.readonly.push(slot);
        }
    }

    pub fn is_readonly_parameter(&self, slot: inkwell::values::PointerValue<'context>) -> bool {
        self.scope_stack
            .iter()
            .any(|frame| frame.readonly.contains(&slot))
    }

    pub fn register_scope_binding(&mut self, name: &str) {
        let Some(frame) = self.scope_stack.last_mut() else {
            return;
        };
        if !frame.contains(name) {
            frame.bindings.push((
                name.to_owned(),
                self.variables.get(name).map(|binding| binding.alloca),
            ));
        }
    }

    /// Preserve the previous owner before publishing a scoped declaration.
    pub(super) fn prepare_binding_shadow(&mut self, name: &str) {
        let Some(redeclared) = self.scope_stack.last().map(|frame| frame.contains(name)) else {
            return;
        };
        let Some(previous_binding) = self.variables.remove(name) else {
            return;
        };
        let using_cleanup = self
            .using_cleanup_obligations
            .iter()
            .rposition(|obligation| obligation.binding_name == name)
            .map(|index| self.using_cleanup_obligations.remove(index));
        let saved = ShadowedSlot {
            binding: previous_binding,
            field_indices: self.variable_field_indices.remove(name),
            field_aliases: self.variable_field_aliases.remove(name),
            using_cleanup,
        };
        if redeclared {
            // A same-frame declaration ends visibility, not ownership. Keep
            // the old slot independently tracked until that frame is cleaned.
            let hidden = self.next_name("__opal_shadow_owner");
            if let Some(old_name) = self.scope_stack.last_mut().and_then(|frame| {
                frame
                    .bindings
                    .iter_mut()
                    .find(|owner| owner.0 == name)
                    .map(|owner| &mut owner.0)
            }) {
                // Preserve creation order: the new declaration is appended by
                // its caller; the hidden binding keeps its old position.
                old_name.clone_from(&hidden);
            }
            self.restore_shadowed_slot(hidden, saved);
        } else if let Some(frame) = self.scope_stack.last_mut() {
            frame.shadows.insert(name.to_owned(), saved);
        }
    }

    /// Drop only compiler metadata on an already-terminated control-flow edge.
    pub(super) fn discard_scope(&mut self) {
        if let Some(frame) = self.scope_stack.pop() {
            for (name, _) in frame.bindings {
                self.variables.remove(&name);
                self.variable_field_indices.remove(&name);
                self.variable_field_aliases.remove(&name);
                self.using_cleanup_obligations
                    .retain(|obligation| obligation.binding_name != name);
            }
            self.restore_frame_shadows(frame.shadows);
        }
    }

    /// Publish storage and field metadata again once an inner binding is gone.
    fn restore_shadowed_slot(&mut self, name: String, saved: ShadowedSlot<'context>) {
        if let Some(indices) = saved.field_indices {
            self.variable_field_indices.insert(name.clone(), indices);
        }
        if let Some(aliases) = saved.field_aliases {
            self.variable_field_aliases.insert(name.clone(), aliases);
        }
        if let Some(mut obligation) = saved.using_cleanup {
            obligation.binding_name.clone_from(&name);
            self.using_cleanup_obligations.push(obligation);
        }
        self.variables.insert(name, saved.binding);
    }

    /// Restore the enclosing scope's view after leaving a lexical frame.
    fn restore_frame_shadows(&mut self, shadows: BTreeMap<String, ShadowedSlot<'context>>) {
        for (name, saved) in shadows {
            self.restore_shadowed_slot(name, saved);
        }
    }

    pub fn register_using_cleanup_obligation(
        &mut self,
        binding_name: &str,
        cleanup_operation: &str,
        cleanup_errors: &[&str],
        transfer: Option<(&str, &str, &str)>,
    ) {
        self.using_cleanup_obligations
            .push(crate::codegen::expressions::UsingCleanupObligation {
                binding_name: binding_name.to_owned(),
                cleanup_operation: cleanup_operation.to_owned(),
                cleanup_errors: cleanup_errors
                    .iter()
                    .map(|error| (*error).to_owned())
                    .collect(),
                transfer: transfer.map(|(operation, error_family, variant)| {
                    crate::codegen::expressions::UsingCleanupTransfer {
                        operation: operation.to_owned(),
                        error_family: error_family.to_owned(),
                        variant: variant.to_owned(),
                    }
                }),
                consumed: false,
                runtime_consumed_flag: None,
            });
    }

    pub fn consume_using_cleanup_obligation(&mut self, binding_name: &str) {
        if let Some(obligation) = self
            .using_cleanup_obligations
            .iter_mut()
            .rev()
            .find(|obligation| obligation.binding_name == binding_name)
        {
            obligation.consumed = true;
        }
    }

    pub fn set_using_cleanup_runtime_consumed_flag(
        &mut self,
        binding_name: &str,
        flag: inkwell::values::PointerValue<'context>,
    ) {
        if let Some(obligation) = self
            .using_cleanup_obligations
            .iter_mut()
            .rev()
            .find(|obligation| obligation.binding_name == binding_name)
        {
            obligation.runtime_consumed_flag = Some(flag);
        }
    }

    fn enter_using_cleanup_runtime_guard(
        &mut self,
        codegen_context: &CodegenContext<'context>,
        flag: inkwell::values::PointerValue<'context>,
    ) -> Result<inkwell::basic_block::BasicBlock<'context>, CodegenError> {
        let current_block = codegen_context.builder.get_insert_block().ok_or_else(|| {
            CodegenError::new(String::from("using cleanup missing insertion block"))
        })?;
        let current_fn = current_block.get_parent().ok_or_else(|| {
            CodegenError::new(String::from("using cleanup missing current function"))
        })?;
        let cleanup_block = codegen_context
            .context
            .append_basic_block(current_fn, self.next_name("using.cleanup.run").as_str());
        let skip_block = codegen_context
            .context
            .append_basic_block(current_fn, self.next_name("using.cleanup.skip").as_str());
        let merge_block = codegen_context
            .context
            .append_basic_block(current_fn, self.next_name("using.cleanup.merge").as_str());
        let consumed_flag = codegen_context
            .builder
            .build_load(flag, self.next_name("using.cleanup.consumed.load").as_str())?
            .into_int_value();
        codegen_context.builder.build_conditional_branch(
            consumed_flag,
            skip_block,
            cleanup_block,
        )?;
        codegen_context.builder.position_at_end(skip_block);
        codegen_context
            .builder
            .build_unconditional_branch(merge_block)?;
        codegen_context.builder.position_at_end(cleanup_block);
        Ok(merge_block)
    }

    fn release_using_cleanup_obligation(
        &mut self,
        codegen_context: &CodegenContext<'context>,
        name: &str,
        transferred_names: &[String],
        primary_cleanup_error: Option<inkwell::values::PointerValue<'context>>,
    ) -> Result<(), CodegenError> {
        if transferred_names
            .iter()
            .any(|transferred_name| transferred_name == name)
        {
            return Ok(());
        }
        let Some(index) = self
            .using_cleanup_obligations
            .iter()
            .rposition(|obligation| obligation.binding_name == name)
        else {
            return Ok(());
        };
        let obligation = self.using_cleanup_obligations.remove(index);
        if obligation.consumed {
            return Ok(());
        }
        let Some(binding) = self.variables.get(name) else {
            return Ok(());
        };
        let loaded_value = codegen_context.builder.build_load(
            binding.alloca,
            self.next_name("using.cleanup.load").as_str(),
        )?;
        if !loaded_value.is_pointer_value() {
            return Err(CodegenError::new(format!(
                "using cleanup obligation '{name}' did not lower to an opaque resource pointer"
            )));
        }
        let cleanup_merge = obligation
            .runtime_consumed_flag
            .map(|flag| self.enter_using_cleanup_runtime_guard(codegen_context, flag))
            .transpose()?;

        self.close_registered(
            codegen_context,
            &obligation,
            loaded_value.into_pointer_value(),
            primary_cleanup_error,
        )?;
        if let Some(merge_block) = cleanup_merge {
            codegen_context
                .builder
                .build_unconditional_branch(merge_block)?;
            codegen_context.builder.position_at_end(merge_block);
        }
        Ok(())
    }

    pub fn release_scope_binding_value(
        &mut self,
        codegen_context: &CodegenContext<'context>,
        name: &str,
        transferred_names: &[String],
    ) -> Result<(), CodegenError> {
        if transferred_names
            .iter()
            .any(|transferred_name| transferred_name == name)
        {
            if let Some(binding) = self.variables.get(name) {
                super::suspension::ownership::clear(codegen_context, binding, true)?;
            }
            return Ok(());
        }

        let Some(binding) = self.variables.remove(name) else {
            return Err(CodegenError::new(format!(
                "missing cleanup binding: {name}"
            )));
        };
        let _removed_indices = self.variable_field_indices.remove(name);
        let _removed_aliases = self.variable_field_aliases.remove(name);

        super::binding_store::retire_binding(codegen_context, &binding)
    }

    pub fn exit_scope_cleanup(
        &mut self,
        codegen_context: &CodegenContext<'context>,
        transferred_names: &[String],
    ) -> Result<(), CodegenError> {
        self.exit_scope_cleanup_with_error_slot(codegen_context, transferred_names, None)
    }

    fn exit_scope_cleanup_with_error_slot(
        &mut self,
        codegen_context: &CodegenContext<'context>,
        transferred_names: &[String],
        primary_cleanup_error: Option<inkwell::values::PointerValue<'context>>,
    ) -> Result<(), CodegenError> {
        let Some(frame) = self.scope_stack.pop() else {
            return Ok(());
        };

        if let Some(ref repeat) = frame.repetition {
            let block = codegen_context
                .builder
                .get_insert_block()
                .ok_or_else(|| CodegenError::new("missing repeated condition exit"))?;
            repeat.exits.borrow_mut().push(operands::Exit {
                block,
                previous: block.get_last_instruction(),
            });
        }
        self.retire_frame(
            codegen_context,
            frame,
            transferred_names,
            primary_cleanup_error,
        )
    }

    pub fn cleanup_all_scopes_for_return(
        &mut self,
        codegen_context: &CodegenContext<'context>,
        transferred_names: &[String],
    ) -> Result<(), CodegenError> {
        self.cleanup_scopes_to_depth(codegen_context, 0, transferred_names)
    }

    pub fn cleanup_scopes_to_depth(
        &mut self,
        codegen_context: &CodegenContext<'context>,
        target_depth: usize,
        transferred_names: &[String],
    ) -> Result<(), CodegenError> {
        // A nonterminal cleanup may have suspended with a pending stop.
        // Retire the entire exiting prefix before polling the remaining one.
        let resume = target_depth != 0 && self.needs_staged_exit(target_depth);
        if target_depth != 0 && self.has_checked_cleanup(target_depth) {
            self.checked_success(codegen_context, target_depth, transferred_names, None)?;
        } else {
            self.cleanup_scopes_to_depth_with_error_slot(
                codegen_context,
                target_depth,
                transferred_names,
                None,
            )?;
        }
        if resume {
            super::suspension::loop_checkpoint(codegen_context, self)?;
        }
        Ok(())
    }

    pub(crate) fn cleanup_scopes_to_depth_with_error_slot(
        &mut self,
        codegen_context: &CodegenContext<'context>,
        target_depth: usize,
        transferred_names: &[String],
        primary_cleanup_error: Option<inkwell::values::PointerValue<'context>>,
    ) -> Result<(), CodegenError> {
        self.drain_frames(
            codegen_context,
            target_depth,
            transferred_names,
            primary_cleanup_error,
            target_depth == 0,
        )
    }

    /// A checked exit leaves its accumulator alive below the retiring prefix.
    fn drain_frames(
        &mut self,
        codegen_context: &CodegenContext<'context>,
        target_depth: usize,
        transferred_names: &[String],
        primary_cleanup_error: Option<inkwell::values::PointerValue<'context>>,
        terminal: bool,
    ) -> Result<(), CodegenError> {
        // Normalizing one name to its current slot distinguishes a returned
        // shadow from an outer owner that becomes visible during unwinding.
        let transferred_slots: Vec<_> = transferred_names
            .iter()
            .filter_map(|name| {
                self.variables
                    .get(name)
                    .map(|binding| (name, binding.alloca))
            })
            .collect();
        if terminal {
            use crate::type_system::async_types::{is_started, outcome, settlement};
            self.retire_unobserved(codegen_context, &transferred_slots, |ty| {
                outcome(ty).is_some() && !is_started(ty)
            })?;
            if self.has_started_bindings() {
                super::suspension::start::drain(codegen_context)?;
            }
            self.retire_unobserved(codegen_context, &transferred_slots, |ty| {
                settlement(ty).is_some()
            })?;
            let established = primary_cleanup_error.filter(|&slot| !self.pending_decision(slot));
            super::suspension::start::commit_notes(codegen_context, established)?;
        }
        while self.scope_stack.len() > target_depth {
            let active_transfers: Vec<_> = transferred_slots
                .iter()
                .filter(|&&(name, slot)| {
                    self.variables
                        .get(name)
                        .is_some_and(|binding| binding.alloca == slot)
                })
                .map(|&(name, _)| name.clone())
                .collect();
            self.exit_scope_cleanup_with_error_slot(
                codegen_context,
                &active_transfers,
                primary_cleanup_error,
            )?;
        }
        Ok(())
    }
}

/// Shared close ABI for lexical registrations and late producer packets.
pub(super) fn emit_resource_close<'ctx>(
    cg: &CodegenContext<'ctx>,
    operation: &str,
    fallible: bool,
    handle: inkwell::values::PointerValue<'ctx>,
    displaced: bool,
) -> Result<Option<inkwell::values::PointerValue<'ctx>>, CodegenError> {
    if matches!(operation, "file_close" | "download_close" | "download_end") {
        return super::suspension::completed::close_io(cg, operation, handle, displaced);
    }
    if operation == "task_group_close" {
        super::suspension::group::transfer(cg, handle, false)?;
        return Ok(None);
    }
    let close = declare_using_cleanup_scaffold(cg, operation, fallible);
    let shield = super::suspension::can_unwind(super::expressions::current_function(cg)?);
    if shield {
        super::suspension::shield(cg, true)?;
    }
    let call = cg
        .builder
        .build_call(close, &[handle.into()], "using.cleanup.call")?;
    if displaced {
        super::suspension::ownership::displaced_close(cg, call)?;
    }
    if shield {
        super::suspension::shield(cg, false)?;
    }
    if !fallible {
        return Ok(None);
    }
    let error = call.try_as_basic_value().basic().ok_or_else(|| {
        CodegenError::new(format!(
            "fallible using cleanup '{operation}' did not return an error pointer"
        ))
    })?;
    Ok(Some(error.into_pointer_value()))
}

fn declare_using_cleanup_scaffold<'ctx>(
    cg: &CodegenContext<'ctx>,
    operation: &str,
    fallible: bool,
) -> inkwell::values::FunctionValue<'ctx> {
    let name = format!("__opal_using_cleanup_{operation}");
    let raw = cg.context.i8_type().ptr_type(AddressSpace::default());
    let params = &[raw.as_basic_type_enum().into()];
    let signature = if fallible {
        raw.fn_type(params, false)
    } else {
        cg.context.void_type().fn_type(params, false)
    };
    super::suspension::declare(&cg.module, &name, signature)
}

pub(crate) fn cleanup_return_scopes_preserving_codegen_env<'context>(
    codegen_context: &CodegenContext<'context>,
    env: &mut CodegenEnv<'context>,
    transferred_names: &[String],
) -> Result<(), CodegenError> {
    cleanup_scopes_to_depth_preserving_codegen_env(codegen_context, env, 0, transferred_names)
}

pub(crate) fn cleanup_return_scopes_preserving_codegen_env_with_error<'context>(
    codegen_context: &CodegenContext<'context>,
    env: &mut CodegenEnv<'context>,
    transferred_names: &[String],
) -> Result<inkwell::values::PointerValue<'context>, CodegenError> {
    let i8_ptr = codegen_context
        .context
        .i8_type()
        .ptr_type(AddressSpace::default());
    let primary_cleanup_error = codegen_context
        .builder
        .build_alloca(i8_ptr, env.next_name("using.cleanup.primary").as_str())?;
    codegen_context
        .builder
        .build_store(primary_cleanup_error, i8_ptr.const_null())?;

    env.preserving_owners(|exit| {
        cleanup_scopes_to_depth_with_error_slot(
            codegen_context,
            exit,
            0,
            transferred_names,
            Some(primary_cleanup_error),
        )
    })?;
    codegen_context
        .builder
        .build_load(
            primary_cleanup_error,
            env.next_name("using.cleanup.primary.final").as_str(),
        )
        .map(|value| value.into_pointer_value())
        .map_err(CodegenError::from)
}

pub(crate) fn expr_requires_malloc_string_cleanup<'context>(
    codegen_context: &CodegenContext<'context>,
    env: &CodegenEnv<'context>,
    expr: &Expr,
    local_malloc_string_bindings: &BTreeMap<String, bool>,
) -> bool {
    match expr {
        &Expr::Identifier { ref name, .. } => local_malloc_string_bindings
            .get(name)
            .copied()
            .unwrap_or_else(|| {
                env.variable_field_aliases
                    .get(name)
                    .and_then(|metadata| metadata.get(MALLOC_STRING_CLEANUP_KEY))
                    .is_some_and(|value| value == MALLOC_STRING_CLEANUP_VALUE)
            }),
        &Expr::StringInterpolation { .. } => true,
        &Expr::Call { ref callee, .. } => {
            call_returns_owned_string(codegen_context, env, callee.as_ref())
        }
        &Expr::Index { ref object, .. } => {
            expression_yields_owned_string_value(env, object.as_ref())
        }
        &Expr::BorrowArgument { ref target, .. } => expr_requires_malloc_string_cleanup(
            codegen_context,
            env,
            target.as_ref(),
            local_malloc_string_bindings,
        ),
        &Expr::Constrain { ref value, .. } => expr_requires_malloc_string_cleanup(
            codegen_context,
            env,
            value.as_ref(),
            local_malloc_string_bindings,
        ),
        &Expr::Refinement {
            ref value,
            ref variant,
            ..
        } => {
            expr_requires_malloc_string_cleanup(
                codegen_context,
                env,
                value.as_ref(),
                local_malloc_string_bindings,
            ) || expr_requires_malloc_string_cleanup(
                codegen_context,
                env,
                variant.as_ref(),
                local_malloc_string_bindings,
            )
        }
        &Expr::Propagate {
            ref call,
            ref cause,
            ..
        } => {
            expr_requires_malloc_string_cleanup(
                codegen_context,
                env,
                call.as_ref(),
                local_malloc_string_bindings,
            ) || cause.as_ref().is_some_and(|cause_expr| {
                expr_requires_malloc_string_cleanup(
                    codegen_context,
                    env,
                    cause_expr.as_ref(),
                    local_malloc_string_bindings,
                )
            })
        }
        &Expr::Parenthesized { ref expr, .. } => expr_requires_malloc_string_cleanup(
            codegen_context,
            env,
            expr.as_ref(),
            local_malloc_string_bindings,
        ),
        _ => false,
    }
}

fn call_returns_owned_string<'context>(
    _codegen_context: &CodegenContext<'context>,
    env: &CodegenEnv<'context>,
    callee: &Expr,
) -> bool {
    match *callee {
        Expr::Identifier { ref name, .. } => {
            runtime_returns_owned_string(name)
                || env
                    .imported_functions
                    .get(name)
                    .is_some_and(|runtime_name| runtime_returns_owned_string(runtime_name.as_str()))
                || env
                    .owned_string_functions
                    .get(name)
                    .copied()
                    .unwrap_or(false)
        }
        Expr::Member {
            ref object,
            ref member,
            ..
        } if member == "at" => expression_yields_owned_string_value(env, object.as_ref()),
        _ => false,
    }
}

fn expression_yields_owned_string_value(env: &CodegenEnv<'_>, expr: &Expr) -> bool {
    match infer_expression_core_type(env, expr) {
        Some(CoreType::String) => true,
        Some(CoreType::Array(element_type)) => element_type.as_ref() == &CoreType::String,
        _ => false,
    }
}

pub(crate) fn runtime_returns_owned_string(name: &str) -> bool {
    if let Some(helper) = crate::standard_helpers::lookup_native(name) {
        return helper.result == crate::standard_helpers::Kind::Text;
    }
    matches!(
        name,
        "string_join"
            | "string_trim_whitespace"
            | "string_take_prefix"
            | "string_take_suffix"
            | "string_extract_range"
            | "string_insert_at"
            | "string_delete_range"
            | "string_replace_range"
            | "terminal_text_clip_to_cells"
            | "string_builder_finish"
            | "take_input"
            | "bytes_to_hex"
            | "path_file_name"
            | "path_file_extension"
            | "path_to_string"
            | "temporary_directory_file"
            | "attempt_file"
            | "terminal_process_row"
            | "terminal_process_transcript"
            | "read_text_sync"
            | "read_first_line_sync"
            | "get_environment_variable"
            | "get_environment_variable_or"
            | "int8_to_string"
            | "int16_to_string"
            | "int32_to_string"
            | "int64_to_string"
            | "uint8_to_string"
            | "uint16_to_string"
            | "uint32_to_string"
            | "uint64_to_string"
            | "float32_to_string"
            | "float64_to_string"
            | "bool_to_string"
    )
}

pub(crate) fn infer_loop_break_binding_requires_malloc_string_cleanup<'context>(
    codegen_context: &CodegenContext<'context>,
    env: &CodegenEnv<'context>,
    stmt: &Stmt,
    bindings: &[LetBinding],
    binding_name: &str,
) -> bool {
    let mut local_malloc_string_bindings = BTreeMap::new();
    infer_loop_break_binding_requires_malloc_string_cleanup_with_locals(
        codegen_context,
        env,
        stmt,
        bindings,
        binding_name,
        &mut local_malloc_string_bindings,
    )
}

#[expect(
    clippy::too_many_lines,
    reason = "Statement traversal keeps loop-break cleanup cases together for auditability"
)]
fn infer_loop_break_binding_requires_malloc_string_cleanup_with_locals<'context>(
    codegen_context: &CodegenContext<'context>,
    env: &CodegenEnv<'context>,
    stmt: &Stmt,
    bindings: &[LetBinding],
    binding_name: &str,
    local_malloc_string_bindings: &mut BTreeMap<String, bool>,
) -> bool {
    match stmt {
        &Stmt::Break { ref values, .. } => {
            let selected_value = if bindings.len() == 1 {
                values.first()
            } else {
                values
                    .iter()
                    .find(|value| value.label == binding_name)
                    .or_else(|| {
                        bindings
                            .iter()
                            .position(|binding| binding.name == binding_name)
                            .and_then(|index| values.get(index))
                    })
            };
            selected_value.is_some_and(|value| {
                expr_requires_malloc_string_cleanup(
                    codegen_context,
                    env,
                    &value.value,
                    local_malloc_string_bindings,
                )
            })
        }
        &Stmt::Block { ref statements, .. } => {
            let mut scoped = local_malloc_string_bindings.clone();
            for statement in statements {
                if infer_loop_break_binding_requires_malloc_string_cleanup_with_locals(
                    codegen_context,
                    env,
                    statement,
                    bindings,
                    binding_name,
                    &mut scoped,
                ) {
                    return true;
                }
                register_local_malloc_string_binding(codegen_context, env, statement, &mut scoped);
            }
            false
        }
        &Stmt::If {
            ref then_branch,
            ref else_branch,
            ..
        } => {
            let mut then_scoped = local_malloc_string_bindings.clone();
            if infer_loop_break_binding_requires_malloc_string_cleanup_with_locals(
                codegen_context,
                env,
                then_branch.as_ref(),
                bindings,
                binding_name,
                &mut then_scoped,
            ) {
                return true;
            }
            else_branch.as_deref().is_some_and(|else_stmt| {
                let mut else_scoped = local_malloc_string_bindings.clone();
                infer_loop_break_binding_requires_malloc_string_cleanup_with_locals(
                    codegen_context,
                    env,
                    else_stmt,
                    bindings,
                    binding_name,
                    &mut else_scoped,
                )
            })
        }
        &Stmt::Guard { ref else_body, .. }
        | &Stmt::Using {
            body: ref else_body,
            ..
        }
        | &Stmt::Loop {
            body: ref else_body,
            ..
        } => {
            let mut nested = local_malloc_string_bindings.clone();
            infer_loop_break_binding_requires_malloc_string_cleanup_with_locals(
                codegen_context,
                env,
                else_body.as_ref(),
                bindings,
                binding_name,
                &mut nested,
            )
        }
        &Stmt::While { ref body, .. } | &Stmt::For { ref body, .. } => {
            let mut nested = local_malloc_string_bindings.clone();
            infer_loop_break_binding_requires_malloc_string_cleanup_with_locals(
                codegen_context,
                env,
                body.as_ref(),
                bindings,
                binding_name,
                &mut nested,
            )
        }
        _ => false,
    }
}

fn register_local_malloc_string_binding<'context>(
    codegen_context: &CodegenContext<'context>,
    env: &CodegenEnv<'context>,
    stmt: &Stmt,
    local_malloc_string_bindings: &mut BTreeMap<String, bool>,
) {
    if let &Stmt::Let {
        ref binding,
        initializer: Some(ref initializer),
        ..
    } = stmt
    {
        let requires_cleanup = binding.type_annotation.as_ref().is_some_and(|annotation| {
            ast_type_to_core_type(annotation).ok() == Some(CoreType::String)
        }) || expr_requires_malloc_string_cleanup(
            codegen_context,
            env,
            initializer,
            local_malloc_string_bindings,
        );
        if requires_cleanup {
            local_malloc_string_bindings.insert(binding.name.clone(), true);
        }
    }
}

pub(crate) fn mark_binding_malloc_string_cleanup(env: &mut CodegenEnv<'_>, binding_name: &str) {
    let metadata = env
        .variable_field_aliases
        .entry(binding_name.to_owned())
        .or_default();
    metadata.insert(
        String::from(MALLOC_STRING_CLEANUP_KEY),
        String::from(MALLOC_STRING_CLEANUP_VALUE),
    );
}

pub(crate) fn cleanup_scopes_to_depth_with_malloc_string_release<'context>(
    codegen_context: &CodegenContext<'context>,
    env: &mut CodegenEnv<'context>,
    target_depth: usize,
    transferred_names: &[String],
) -> Result<(), CodegenError> {
    env.cleanup_scopes_to_depth(codegen_context, target_depth, transferred_names)
}

pub(crate) fn cleanup_scopes_to_depth_with_error_slot<'context>(
    codegen_context: &CodegenContext<'context>,
    env: &mut CodegenEnv<'context>,
    target_depth: usize,
    transferred_names: &[String],
    primary_cleanup_error: Option<inkwell::values::PointerValue<'context>>,
) -> Result<(), CodegenError> {
    env.cleanup_scopes_to_depth_with_error_slot(
        codegen_context,
        target_depth,
        transferred_names,
        primary_cleanup_error,
    )
}

pub(crate) fn cleanup_scopes_to_depth_preserving_codegen_env<'context>(
    codegen_context: &CodegenContext<'context>,
    env: &mut CodegenEnv<'context>,
    target_depth: usize,
    transferred_names: &[String],
) -> Result<(), CodegenError> {
    env.preserving_owners(|exit| {
        exit.cleanup_scopes_to_depth(codegen_context, target_depth, transferred_names)
    })
}
