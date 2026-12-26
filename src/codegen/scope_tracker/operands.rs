//! Synthetic ownership scopes do not define source-level visibility.
use super::{CodegenContext, CodegenEnv, CodegenError, OwnershipFrame, ToOwned};
use crate::codegen::binding_store::{
    release_binding_value_if_needed, retain_new_binding_value_if_needed,
};
use crate::codegen::expressions::VariableBinding;
use crate::type_system::types::CoreType;
use inkwell::basic_block::BasicBlock;
use inkwell::values::{BasicValueEnum, InstructionValue};

impl OwnershipFrame<'_> {
    /// The lexical plan counts all declarations. A template is accounted
    /// for by its compile-time identity, never by a fake managed slot.
    pub fn declaration_count(&self) -> usize {
        self.bindings.len().saturating_add(self.templates.len())
    }
}

/// Preserve the cleanup cursor, not just the terminator: cancellation has
/// its own terminal marker before the LLVM unreachable instruction.
#[derive(Debug)]
pub(super) struct Exit<'ctx> {
    pub(super) block: BasicBlock<'ctx>,
    pub(super) previous: Option<InstructionValue<'ctx>>,
}

/// Insertion points for one-time initialization and per-evaluation cleanup.
#[derive(Clone, Debug)]
pub(super) struct Repetition<'ctx> {
    // Unwind emits cleanup in a cloned environment. Share the exit list so
    // slots discovered later can also be retired on those earlier exits.
    pub(super) exits: super::alloc::rc::Rc<core::cell::RefCell<Vec<Exit<'ctx>>>>,
    initial_jump: InstructionValue<'ctx>,
    header: BasicBlock<'ctx>,
}

impl<'ctx> CodegenEnv<'ctx> {
    /// Visibility does not determine ownership: a shadow keeps its slot,
    /// while a retained method receiver is only a cleanup borrow.
    pub(in crate::codegen) fn receiver_owners(
        &self,
    ) -> impl Iterator<Item = &VariableBinding<'ctx>> {
        let hidden = self
            .scope_stack
            .iter()
            .flat_map(|frame| frame.shadows.values().map(|shadow| &shadow.binding));
        self.variables.values().chain(hidden).filter(|binding| {
            let ty = &binding.core_type;
            crate::type_system::async_types::channels::is_endpoint(ty)
                && matches!(*ty, CoreType::Generic { ref name, .. } if name == "Receiver")
                && !self
                    .scope_stack
                    .iter()
                    .any(|frame| frame.close_borrows.contains(&binding.alloca))
        })
    }

    /// Hidden observation rights still belong to the current function.
    pub(super) fn has_started_bindings(&self) -> bool {
        let started = |binding: &VariableBinding<'ctx>| {
            crate::type_system::async_types::is_started(&binding.core_type)
        };
        self.variables.values().any(started)
            || self.scope_stack.iter().any(|frame| {
                frame
                    .shadows
                    .values()
                    .any(|shadow| started(&shadow.binding))
            })
    }

    /// The callee has taken this operand. Retire the caller registration
    /// before any outgoing edge (abort, helper stop, or normal completion).
    pub(in crate::codegen) fn commit_call_transfer(
        &mut self,
        cg: &CodegenContext<'ctx>,
        name: &str,
    ) -> Result<(), CodegenError> {
        let binding = self
            .variables
            .remove(name)
            .ok_or_else(|| CodegenError::new("missing provisional call argument"))?;
        let frame = self
            .scope_stack
            .last_mut()
            .filter(|frame| frame.operand_frame)
            .ok_or_else(|| CodegenError::new("call transfer outside operand scope"))?;
        let index = frame
            .bindings
            .iter()
            .position(|&(ref key, slot)| key == name && slot == Some(binding.alloca))
            .ok_or_else(|| CodegenError::new("call argument is not in current operand scope"))?;
        frame.bindings.remove(index);
        crate::codegen::suspension::ownership::clear(cg, &binding, true)
    }

    /// Temporaries unwind on failure, but lexical declarations made while
    /// evaluating operands belong to the nearest real source scope.
    pub fn enter_operand_scope(&mut self) {
        self.scope_stack.push(OwnershipFrame {
            operand_frame: true,
            ..OwnershipFrame::default()
        });
    }

    /// The first jump dominates every iteration. Guard bindings introduced
    /// here live through the last false test or an explicit break.
    pub fn enter_repeated_operand_scope(
        &mut self,
        initial_jump: InstructionValue<'ctx>,
        header: BasicBlock<'ctx>,
    ) {
        self.scope_stack.push(OwnershipFrame {
            operand_frame: true,
            repetition: Some(Repetition {
                initial_jump,
                header,
                exits: super::alloc::rc::Rc::default(),
            }),
            ..OwnershipFrame::default()
        });
    }

    /// Publish a guard result only after merging its success and fallback.
    /// Temporarily hide the operand frames so that normal shadow bookkeeping
    /// applies to the lexical frame, even inside nested constructors.
    pub fn publish_guard_binding(
        &mut self,
        codegen: &CodegenContext<'ctx>,
        name: &str,
        core_type: CoreType,
        result: BasicValueEnum<'ctx>,
    ) -> Result<(), CodegenError> {
        let depth = self
            .scope_stack
            .iter()
            .rposition(|frame| !frame.operand_frame)
            .map_or(0, |index| index.saturating_add(1));
        let operands = self.scope_stack.split_off(depth);
        let builder = &codegen.builder;
        let repetition = operands.iter().find_map(|frame| frame.repetition.as_ref());
        let slot = if let Some(repeat) = repetition {
            // An earlier operand may propagate before this name is published.
            // Retire the old share before evaluating *any* part of the condition.
            let resume = builder
                .get_insert_block()
                .ok_or_else(|| CodegenError::new("missing guard merge"))?;
            let first = repeat
                .header
                .get_first_instruction()
                .ok_or_else(|| CodegenError::new("missing condition evaluation"))?;
            builder.position_before(&repeat.initial_jump);
            let slot = builder.build_alloca(result.get_type(), "guard.bind")?;
            let empty = result.get_type().const_zero();
            let init = builder.build_store(slot, empty)?;
            crate::codegen::suspension::ownership::publish(codegen, &core_type, init)?;
            builder.position_before(&first);
            let previous = builder.build_load(slot, "guard.previous")?;
            builder.build_store(slot, empty)?;
            release_binding_value_if_needed(codegen, &core_type, previous, "guard.retry")?;
            // The header cleared this slot before any operand ran. Earlier
            // condition exits cannot own a result yet, but must still retire
            // the initialized null registration. Never release it twice.
            let binding = VariableBinding {
                alloca: slot,
                core_type: core_type.clone(),
                length: None,
                capacity: None,
                is_mutable: false,
            };
            for exit in repeat.exits.borrow().iter() {
                let end = exit
                    .previous
                    .map_or_else(
                        || exit.block.get_first_instruction(),
                        InstructionValue::get_next_instruction,
                    )
                    .ok_or_else(|| CodegenError::new("unfinished condition exit"))?;
                builder.position_before(&end);
                crate::codegen::suspension::ownership::clear(codegen, &binding, false)?;
            }
            builder.position_at_end(resume);
            slot
        } else {
            builder.build_alloca(result.get_type(), "guard.bind")?
        };
        retain_new_binding_value_if_needed(codegen, &core_type, result)?;
        let store = builder.build_store(slot, result)?;
        if repetition.is_none() {
            crate::codegen::suspension::ownership::publish(codegen, &core_type, store)?;
        }
        self.prepare_binding_shadow(name);
        self.variables.insert(
            name.to_owned(),
            VariableBinding {
                alloca: slot,
                core_type,
                length: None,
                capacity: None,
                is_mutable: false,
            },
        );
        self.register_scope_binding(name);
        self.scope_stack.extend(operands);
        Ok(())
    }

    /// Discharge a receiver snapshot before choosing storage. Remove the exact
    /// obligation as well, so the normal unwind cannot consume it a second time.
    pub fn retire_snapshot(
        &mut self,
        codegen: &CodegenContext<'ctx>,
        name: &str,
    ) -> Result<(), CodegenError> {
        let frame = self
            .scope_stack
            .last_mut()
            .filter(|frame| frame.operand_frame)
            .ok_or_else(|| CodegenError::new("missing operand scope"))?;
        let slot = self
            .variables
            .get(name)
            .ok_or_else(|| CodegenError::new("missing receiver snapshot"))?;
        if !frame.owns(name, slot.alloca) {
            return Err(CodegenError::new("unregistered receiver snapshot"));
        }
        frame.bindings.retain(|owner| owner.0 != name);
        frame.transfers.retain(|binding| binding != name);
        self.release_scope_binding_value(codegen, name, &[])
    }

    /// Successful construction transfers these slots, not every owner in scope.
    pub fn register_provisional_owner(&mut self, name: &str) {
        self.register_scope_binding(name);
        if let Some(frame) = self.scope_stack.last_mut() {
            frame.transfers.push(name.to_owned());
        }
    }

    /// The consumer now owns the operands. Forget their compiler-only slots
    /// without emitting a second release for the transferred values.
    pub fn finish_construction(
        &mut self,
        codegen: &CodegenContext<'ctx>,
    ) -> Result<(), CodegenError> {
        let frame = self
            .scope_stack
            .last_mut()
            .filter(|frame| frame.operand_frame)
            .ok_or_else(|| CodegenError::new("missing construction scope"))?;
        let transfers = core::mem::take(&mut frame.transfers);
        self.exit_scope_cleanup(codegen, &transfers)?;
        for name in transfers {
            self.variables.remove(&name);
            self.variable_field_indices.remove(&name);
            self.variable_field_aliases.remove(&name);
        }
        Ok(())
    }
}
