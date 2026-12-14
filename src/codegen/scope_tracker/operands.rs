//! Synthetic ownership scopes do not define source-level visibility.
use super::{CodegenContext, CodegenEnv, CodegenError, OwnershipFrame, ToOwned};
use crate::codegen::binding_store::{
    release_binding_value_if_needed, retain_new_binding_value_if_needed,
};
use crate::codegen::expressions::VariableBinding;
use crate::type_system::types::CoreType;
use inkwell::basic_block::BasicBlock;
use inkwell::values::{BasicValueEnum, InstructionValue};

/// Insertion points for one-time initialization and per-evaluation cleanup.
#[derive(Clone, Copy, Debug)]
pub(super) struct Repetition<'ctx> {
    initial_jump: InstructionValue<'ctx>,
    header: BasicBlock<'ctx>,
}

impl<'ctx> CodegenEnv<'ctx> {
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
        let slot = if let Some(repeat) = operands.iter().find_map(|frame| frame.repetition) {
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
            builder.build_store(slot, empty)?;
            builder.position_before(&first);
            let previous = builder.build_load(slot, "guard.previous")?;
            builder.build_store(slot, empty)?;
            release_binding_value_if_needed(codegen, &core_type, previous, "guard.retry")?;
            builder.position_at_end(resume);
            slot
        } else {
            builder.build_alloca(result.get_type(), "guard.bind")?
        };
        retain_new_binding_value_if_needed(codegen, &core_type, result)?;
        builder.build_store(slot, result)?;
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
