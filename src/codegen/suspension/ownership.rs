//! Link the Perceus slot verifier to actual store instructions. The schedule
//! is recovered from the final CFG, not a second traversal of the source; it
//! includes generated operand, guard, abort and cleanup blocks as well.
use super::{CodegenContext, CodegenError, Suspension, needs_frame, suspension_kind};
use crate::codegen::{binding_store::binding_requires_rc_cleanup, expressions::VariableBinding};
use crate::type_system::{
    async_types,
    rc_analysis::suspension::{self, Block, Event},
    types::CoreType,
};
use inkwell::values::{
    AsValueRef, BasicValue, CallSiteValue, FunctionValue, InstructionOpcode, InstructionValue,
    Operand,
};
extern crate alloc;
use alloc::collections::BTreeMap;

/// First initialization of an owning slot.
const INIT: &str = "opal.owner.publish";
/// Null store before a final decrement or cold drop.
const DROP: &str = "opal.owner.retire";
/// Null store after transferring a share to another owner.
const MOVE: &str = "opal.owner.transfer";

/// Only the registered slot owns the close, never an immediately lent peer
/// parameter or a dispatcher's borrow. These closes cannot be transferred.
fn scoped_close(operation: &str) -> bool {
    matches!(
        operation,
        "tcp_close"
            | "http_abort"
            | "task_group_close"
            | "file_close"
            | "download_close"
            | "download_end"
            | "stream_end"
    )
}

/// Registration must immediately follow the actual initialization. Refuse
/// to certify a different slot or any intervening instruction (particularly
/// a checkpoint) rather than inserting a synthetic publication store.
pub(in crate::codegen) fn register<'ctx>(
    cg: &CodegenContext<'ctx>,
    binding: &VariableBinding<'ctx>,
    operation: &str,
) -> Result<(), CodegenError> {
    if !scoped_close(operation) {
        return Ok(());
    }
    let store = cg
        .builder
        .get_insert_block()
        .and_then(inkwell::basic_block::BasicBlock::get_last_instruction)
        .filter(|inst| {
            inst.get_opcode() == InstructionOpcode::Store
                && inst.get_operand(1).and_then(Operand::value) == Some(binding.alloca.into())
        })
        .ok_or_else(|| {
            CodegenError::new("async close registration must follow owner initialization")
        })?;
    tag(cg, store, INIT)
}

/// The scaffold consumes the loaded handle, not a second RC decrement.
pub(in crate::codegen) fn retire_registered<'ctx>(
    cg: &CodegenContext<'ctx>,
    binding: &VariableBinding<'ctx>,
    operation: &str,
) -> Result<(), CodegenError> {
    if scoped_close(operation) {
        clear_owner(cg, binding, false)?;
    }
    Ok(())
}

/// Ordinary synchronous functions have neither markers nor additional stores.
fn tracked(cg: &CodegenContext<'_>, ty: &CoreType) -> bool {
    cg.builder
        .get_insert_block()
        .and_then(inkwell::basic_block::BasicBlock::get_parent)
        .is_some_and(needs_frame)
        && (binding_requires_rc_cleanup(cg, ty) || async_types::linear(ty))
}

/// Keep the proof event attached to the store it describes.
fn tag<'ctx>(
    cg: &CodegenContext<'ctx>,
    store: InstructionValue<'ctx>,
    name: &str,
) -> Result<(), CodegenError> {
    let ctx = cg.context;
    store
        .set_metadata(ctx.metadata_node(&[]), ctx.get_kind_id(name))
        .map_err(|error| {
            CodegenError::new(format!(
                "could not record async ownership transition: {error:?}"
            ))
        })
}

/// Mark the initializing store only. Overwrites update an existing owner.
pub(in crate::codegen) fn publish<'ctx>(
    cg: &CodegenContext<'ctx>,
    ty: &CoreType,
    store: InstructionValue<'ctx>,
) -> Result<(), CodegenError> {
    if tracked(cg, ty) {
        tag(cg, store, INIT)?;
    }
    Ok(())
}

/// Clear the source before a destructor can observe it. Transfer is a clear
/// without a decrement. The result value has already been loaded into SSA.
pub(in crate::codegen) fn clear<'ctx>(
    cg: &CodegenContext<'ctx>,
    binding: &VariableBinding<'ctx>,
    transferred: bool,
) -> Result<(), CodegenError> {
    if !tracked(cg, &binding.core_type) {
        return Ok(());
    }
    clear_owner(cg, binding, transferred)
}

/// Emit the same typed null for both ordinary and registered owner slots.
fn clear_owner<'ctx>(
    cg: &CodegenContext<'ctx>,
    binding: &VariableBinding<'ctx>,
    transferred: bool,
) -> Result<(), CodegenError> {
    let alloca = binding
        .alloca
        .as_instruction_value()
        .ok_or_else(|| CodegenError::new("async owner has no activation slot"))?;
    let ty = alloca.get_allocated_type().map_err(|error| {
        CodegenError::new(format!(
            "async owner cannot alias borrowed storage: {error:?}"
        ))
    })?;
    let store = cg.builder.build_store(binding.alloca, ty.const_zero())?;
    tag(cg, store, if transferred { MOVE } else { DROP })
}

/// Check the actual stored bits, not just the producer's marker. LLVM
/// uniques constants by type within a context, so this checks a typed null
/// (including an aggregate zero) without accepting undef or a stale SSA load.
fn checked_event(
    store: InstructionValue<'_>,
    kind: usize,
    id: usize,
) -> Result<Event, CodegenError> {
    if kind == 0 {
        return Ok(Event::Publish(id));
    }
    let value = store
        .get_operand(0)
        .and_then(Operand::value)
        .ok_or_else(|| CodegenError::new("missing retirement value"))?;
    if value != value.get_type().const_zero() {
        return Err(CodegenError::new(format!(
            "async owner {id} not cleared before retirement or transfer"
        )));
    }
    Ok(if kind == 1 {
        Event::Retire(id)
    } else {
        Event::Transfer(id)
    })
}

/// The displaced-success branch never registered a lexical slot. Mark its
/// close explicitly: both loads and extracts also occur on ordinary paths.
const DISPLACED: &str = "opal.owner.displaced.close";

/// Only the typed packet disposer may request this exemption.
pub(in crate::codegen) fn displaced_close<'ctx>(
    cg: &CodegenContext<'ctx>,
    call: CallSiteValue<'ctx>,
) -> Result<(), CodegenError> {
    let inst = cg
        .builder
        .get_insert_block()
        .and_then(inkwell::basic_block::BasicBlock::get_last_instruction)
        .filter(|inst| inst.as_value_ref() == call.as_value_ref())
        .ok_or_else(|| CodegenError::new("missing displaced close instruction"))?;
    tag(cg, inst, DISPLACED)
}

/// Verify a consuming close against its actual handle operand. Slot balance
/// alone cannot detect a retirement emitted *after* the destructor. The only
/// permitted intervening operation is entry to a synchronous cleanup shield.
fn verify_close(
    call: InstructionValue<'_>,
    retire: u32,
    displaced: u32,
) -> Result<(), CodegenError> {
    let Some(target) = CallSiteValue::try_from(call)
        .ok()
        .and_then(CallSiteValue::get_called_fn_value)
    else {
        return Ok(());
    };
    let name = target.get_name().to_bytes();
    if !matches!(
        name,
        b"__opal_using_cleanup_tcp_close"
            | b"__opal_using_cleanup_http_abort"
            | b"opal_std_file_close"
            | b"opal_std_download_close"
            | b"opal_std_download_end"
            | b"opal_std_stream_end"
            | b"opal_std_group_end_close"
    ) {
        return Ok(());
    }
    let invalid = || CodegenError::new("missing exact slot retirement before consuming close");
    let load = call
        .get_operand(0)
        .and_then(Operand::value)
        .and_then(|arg| arg.as_instruction_value())
        .ok_or_else(invalid)?;
    if call.get_metadata(displaced).is_some() && name != b"opal_std_group_end_close" {
        return Ok(());
    }
    let mut store = call.get_previous_instruction().ok_or_else(invalid)?;
    if CallSiteValue::try_from(store)
        .ok()
        .and_then(CallSiteValue::get_called_fn_value)
        .is_some_and(|f| f.get_name().to_bytes() == b"opal_async_shield_enter")
    {
        store = store.get_previous_instruction().ok_or_else(invalid)?;
    }
    if load.get_opcode() != InstructionOpcode::Load
        || store.get_opcode() != InstructionOpcode::Store
        || store.get_metadata(retire).is_none()
        || load.get_operand(0).and_then(Operand::value)
            != store.get_operand(1).and_then(Operand::value)
    {
        return Err(invalid());
    }
    Ok(())
}

/// Use dense indices for reproducible errors instead of leaking LLVM pointer
/// values into diagnostics. Every store targets the exact alloca, not a name.
pub(super) fn verify(root: FunctionValue<'_>) -> Result<(), CodegenError> {
    let blocks = root.get_basic_blocks();
    let indices: BTreeMap<_, _> = blocks
        .iter()
        .enumerate()
        .map(|(i, b)| (b.as_mut_ptr(), i))
        .collect();
    let mut slots = BTreeMap::new();
    let mut graph = Vec::with_capacity(blocks.len());
    let ctx = root.get_type().get_context();
    let displaced = ctx.get_kind_id(DISPLACED);
    let retire = ctx.get_kind_id(DROP);
    let tags = [ctx.get_kind_id(INIT), retire, ctx.get_kind_id(MOVE)];
    for block in blocks {
        let mut events = Vec::new();
        for inst in block.get_instructions() {
            if let Some(kind) = suspension_kind(inst) {
                events.push(if kind == Suspension::Cancel {
                    Event::Terminal
                } else {
                    Event::Suspend
                });
            } else if inst.get_opcode() == InstructionOpcode::Call {
                verify_close(inst, retire, displaced)?;
            } else if inst.get_opcode() == InstructionOpcode::Return {
                events.push(Event::Terminal);
            } else if inst.get_opcode() == InstructionOpcode::Store {
                if let Some(kind) = tags.iter().position(|&id| inst.get_metadata(id).is_some()) {
                    let addr = inst
                        .get_operand(1)
                        .and_then(Operand::value)
                        .ok_or_else(|| CodegenError::new("missing owner destination"))?;
                    let next = slots.len();
                    let id = *slots.entry(addr.as_value_ref()).or_insert(next);
                    events.push(checked_event(inst, kind, id)?);
                }
            }
        }
        let end = block
            .get_terminator()
            .ok_or_else(|| CodegenError::new("missing async terminator"))?;
        // Cancellation already has a semantic Terminal before its LLVM
        // unreachable. Do not excuse live owners on that recoverable edge.
        if end.get_opcode() == InstructionOpcode::Unreachable
            && !matches!(events.last(), Some(&Event::Terminal))
        {
            events.push(Event::Fatal);
        }
        let mut successors = Vec::new();
        for target in end.get_operands().flatten().filter_map(Operand::block) {
            successors.push(
                *indices
                    .get(&target.as_mut_ptr())
                    .ok_or_else(|| CodegenError::new("foreign async successor"))?,
            );
        }
        graph.push(Block { events, successors });
    }
    suspension::verify(&graph).map_err(|error| {
        CodegenError::new(format!("async ownership {:?}: {error}", root.get_name()))
    })
}
