//! Normalize fixed local storage after lowering and before LLVM verification.
use inkwell::module::Module;
use inkwell::values::InstructionOpcode;

/// A loop-local `alloca` grows the stack on every trip, even when the managed
/// value is released. Opalescent slot addresses cannot escape their activation:
/// only storage moves, never initialization, borrows, transfers or destruction.
/// Keep variable-length allocations in place since their operands need not
/// dominate entry. Both application and native-test object writers use this pass.
pub fn place_fixed_slots(module: &Module<'_>) {
    let builder = module.get_context().create_builder();
    for function in module.get_functions() {
        let Some(first) = function
            .get_first_basic_block()
            .and_then(inkwell::basic_block::BasicBlock::get_first_instruction)
        else {
            continue;
        };
        builder.position_before(&first);
        for block in function.get_basic_block_iter().skip(1) {
            for instruction in block.get_instructions() {
                if instruction.get_opcode() == InstructionOpcode::Alloca
                    && instruction
                        .get_operand(0)
                        .and_then(inkwell::values::Operand::value)
                        .is_some_and(|count| count.into_int_value().is_constant_int())
                {
                    instruction.remove_from_basic_block();
                    builder.insert_instruction(&instruction, None);
                }
            }
        }
    }
}
