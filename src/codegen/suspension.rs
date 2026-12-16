//! Stackless suspension lowering shared by application and native-test roots.
//!
//! Emit ordinary control flow first so the existing lexical cleanup and Perceus
//! schedule remain attached to their original edges. A suspension is a split
//! edge, *not* a scope exit. Before adding alternate entries, demote cross-block
//! SSA values to slots. Relocate those slots, including managed tombstones and
//! partly evaluated operands, to one stable allocation for this activation.
//! This conservative layout retains storage, not additional owning shares.
extern crate alloc;
use super::{context::CodegenContext, error::CodegenError, expressions::CodegenEnv};
use crate::ast::Expr;
use alloc::vec::Vec;
use inkwell::{
    AddressSpace,
    basic_block::BasicBlock,
    module::{Linkage, Module},
    passes::PassManager,
    types::{BasicTypeEnum, FunctionType, StructType},
    values::{
        AsValueRef, BasicValue, BasicValueEnum, CallSiteValue, FunctionValue, InstructionOpcode,
        InstructionValue,
    },
};

pub(super) mod captures;
pub(super) mod closure;
pub(super) mod cold;
pub(super) mod completed;
pub(super) mod ownership;
pub(super) mod polling;
pub(super) mod start;
pub(super) mod supervision;
#[cfg(test)]
mod tests;
mod unwind;
pub(super) use unwind::{
    after_helper, can_unwind, is_helper, loop_checkpoint, mark_helper, poll_scope_exit,
};

/// Mask cancellation only while invoking a registered cleanup action.
pub(super) fn shield(cg: &CodegenContext<'_>, enter: bool) -> Result<(), CodegenError> {
    let name = if enter {
        "opal_async_shield_enter"
    } else {
        "opal_async_shield_leave"
    };
    let function = declare(&cg.module, name, cg.context.void_type().fn_type(&[], false));
    cg.builder.build_call(function, &[], "")?;
    Ok(())
}

/// Roots require a scheduler even without an explicit suspension: diagnostic
/// admission and child ownership are scoped to that invocation.
pub(super) fn mark_root(cg: &CodegenContext<'_>, function: FunctionValue<'_>) {
    function.add_attribute(
        inkwell::attributes::AttributeLoc::Function,
        cg.context.create_string_attribute("opal.async.root", ""),
    );
}

/// Only the C wrapper can establish ownership of the argument buffer.
/// A pointer parameter alone might instead be the borrowed legacy argv.
const OWNED_ARGV: &str = "opal.async.wrapper.argv";

/// Preserve the wrapper's cleanup obligation when splitting the entry CFG.
pub(super) fn mark_owned_argv(cg: &CodegenContext<'_>, entry: FunctionValue<'_>) {
    if needs_frame(entry) {
        entry.add_attribute(
            inkwell::attributes::AttributeLoc::Param(0),
            cg.context.create_string_attribute(OWNED_ARGV, ""),
        );
    }
}

/// A lifted synchronous lambda can inherit the enclosing function's symbol
/// prefix. Only its own declaration metadata can identify a cold body.
pub(super) fn mark_cold(cg: &CodegenContext<'_>, function: FunctionValue<'_>, factory: &str) {
    function.add_attribute(
        inkwell::attributes::AttributeLoc::Function,
        cg.context
            .create_string_attribute("opal.async.factory", factory),
    );
}

/// Only tagged private bodies publish through the cold result ABI.
pub(super) fn is_cold(function: FunctionValue<'_>) -> bool {
    function
        .get_string_attribute(
            inkwell::attributes::AttributeLoc::Function,
            "opal.async.factory",
        )
        .is_some()
}

/// Synchronous functions must retain their existing stack and return ABI.
pub(super) fn needs_frame(function: FunctionValue<'_>) -> bool {
    is_cold(function)
        || function
            .get_string_attribute(
                inkwell::attributes::AttributeLoc::Function,
                "opal.async.root",
            )
            .is_some()
}

/// A private compiler marker, never linked as a runtime call.
const YIELD: &str = "__opal.suspend.yield";
/// Factory symbol for a named, aliased or forwarded yield operation.
pub(super) const YIELD_FACTORY: &str = "opal_async_yield_now";

/// Import the cold factory, preserving aliases for the direct-await fast path.
pub(super) fn import_scheduler<'ctx>(
    cg: &CodegenContext<'ctx>,
    env: &mut CodegenEnv<'ctx>,
    name: &str,
    local: String,
) {
    let task = cg.context.i8_type().ptr_type(AddressSpace::default());
    let symbol = format!("opal_async_{name}");
    let signature = crate::type_system::async_types::scheduler_signature(name);
    if let crate::type_system::types::CoreType::Function { ref parameters, .. } = signature {
        let args = parameters
            .iter()
            .map(|ty| super::types::core_type_to_llvm(cg.context, ty).into())
            .collect::<Vec<_>>();
        let abi = if name == "diagnostic" {
            cg.context.void_type().fn_type(&args, false)
        } else {
            task.fn_type(&args, false)
        };
        declare(&cg.module, &symbol, abi);
    }
    env.imported_signatures.insert(local.clone(), signature);
    env.imported_functions.insert(local, symbol);
}

/// Intrinsics are resolved by import identity. Lexical shadows are ordinary
/// callable values, even if their spelling matches a scheduler function.
pub(super) fn consumer(
    env: &CodegenEnv<'_>,
    callee: &Expr,
) -> Option<crate::type_system::async_types::Consumer> {
    let name = match *callee {
        Expr::Identifier { ref name, .. } => name.clone(),
        Expr::Member {
            ref object,
            ref member,
            ..
        } => {
            let Expr::Identifier { ref name, .. } = **object else {
                return None;
            };
            format!("{name}.{member}")
        }
        _ => return None,
    };
    if env.variables.contains_key(&name) {
        return None;
    }
    crate::type_system::async_types::Consumer::from_type(env.imported_signatures.get(&name)?)
}

pub(super) use crate::type_system::async_types::generic_print;

/// `print_async` uses the same static numeric formats as `print`, but all
/// factory variants return a cold handle rather than performing I/O inline.
pub(super) fn print_factory<'ctx>(
    cg: &CodegenContext<'ctx>,
    env: &CodegenEnv<'ctx>,
    arg: &Expr,
    value: BasicValueEnum<'ctx>,
    diagnostic: bool,
) -> Result<FunctionValue<'ctx>, CodegenError> {
    let ty = super::statements::inference::infer_core_type_from_expr(cg, env, arg);
    typed_print(cg, &ty, value.get_type(), diagnostic)
}

/// Specialize both direct calls and first-class scheduler function values.
pub(super) fn typed_print<'ctx>(
    cg: &CodegenContext<'ctx>,
    ty: &crate::type_system::types::CoreType,
    input: BasicTypeEnum<'ctx>,
    diagnostic: bool,
) -> Result<FunctionValue<'ctx>, CodegenError> {
    use crate::type_system::types::CoreType;
    // Computed expressions need not have a lexical type hint. The actual
    // lowered ABI decides width and kind, just as for synchronous print.
    let suffix = match input {
        BasicTypeEnum::PointerType(_) if *ty == CoreType::String => "string",
        BasicTypeEnum::IntType(int) if int.get_bit_width() == 1 => "bool",
        BasicTypeEnum::IntType(int) => {
            super::functions_call::integer_print(int.get_bit_width(), Some(ty)).1
        }
        BasicTypeEnum::FloatType(float) if float.get_bit_width() == 32 => "f32",
        BasicTypeEnum::FloatType(_) => "f64",
        _ => {
            return Err(CodegenError::new(format!(
                "cannot format {ty} for print_async"
            )));
        }
    };
    let task = cg.context.i8_type().ptr_type(AddressSpace::default());
    let args = [input.into()];
    let (kind, signature) = if diagnostic {
        ("diagnostic", cg.context.void_type().fn_type(&args, false))
    } else {
        ("print", task.fn_type(&args, false))
    };
    Ok(declare(
        &cg.module,
        &format!("opal_async_{kind}_{suffix}"),
        signature,
    ))
}

/// Direct yield splits the CFG before any code following the await is emitted.
pub(super) fn emit_await<'ctx>(
    cg: &CodegenContext<'ctx>,
    env: &mut CodegenEnv<'ctx>,
    operand: &Expr,
) -> Result<BasicValueEnum<'ctx>, CodegenError> {
    if let Expr::Call {
        ref callee,
        ref args,
        ..
    } = *operand
    {
        if let Expr::Identifier { ref name, .. } = **callee {
            if env
                .imported_functions
                .get(name)
                .is_some_and(|target| target == YIELD_FACTORY)
                && !env.variables.contains_key(name)
                // Keep even a cleanup yield on the shielded child wait path.
                && !env.shielded_cleanup
                && args.is_empty()
            {
                let marker = declare(
                    &cg.module,
                    YIELD,
                    cg.context.void_type().fn_type(&[], false),
                );
                let function = super::expressions::current_function(cg)?;
                let continuation = cg.context.append_basic_block(function, "after.yield");
                cg.builder.build_call(marker, &[], "")?;
                cg.builder.build_unconditional_branch(continuation)?;
                cg.builder.position_at_end(continuation);
                unwind::checkpoint(cg, env, None)?;
                return Ok(cg.context.struct_type(&[], false).const_zero().into());
            }
        }
    }
    cold::observe(cg, env, operand)
}

/// Declare an ABI function exactly once per module.
fn declare<'ctx>(module: &Module<'ctx>, name: &str, ty: FunctionType<'ctx>) -> FunctionValue<'ctx> {
    module
        .get_function(name)
        .unwrap_or_else(|| module.add_function(name, ty, None))
}

/// Only transform functions containing suspension edges. Synchronous-only
/// modules never run the SSA demotion pass.
pub fn lower<'ctx>(
    module: &Module<'ctx>,
    native: Option<&CodegenContext<'ctx>>,
) -> Result<(), CodegenError> {
    if module.get_function(YIELD).is_none()
        && module.get_function(cold::WAIT).is_none()
        && !module.get_functions().any(needs_frame)
    {
        return Ok(());
    }
    module.verify().map_err(|message| {
        CodegenError::new(format!("invalid IR before suspension lowering: {message}"))
    })?;
    let roots: Vec<_> = module
        .get_functions()
        .filter(|f| {
            needs_frame(*f)
                || f.get_basic_block_iter()
                    .any(|b| b.get_instructions().any(|i| suspension_kind(i).is_some()))
        })
        .collect();
    let passes = PassManager::create(module);
    passes.add_demote_memory_to_register_pass();
    passes.initialize();
    for root in roots {
        ownership::verify(root)?;
        passes.run_on(&root);
        lower_root(module, root, native)?;
    }
    passes.finalize();
    module.verify().map_err(|message| {
        CodegenError::new(format!("invalid IR after suspension lowering: {message}"))
    })
}

/// Resume ABI statuses shared with `runtime/opal_async.c`. Status zero is a
/// terminal return; only the following statuses create new resume entries.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Suspension {
    /// Requeue the current activation at the tail.
    Yield,
    /// Wake the parent only when its child publishes a terminal result.
    Wait,
    /// Terminal cancellation after generated owner cleanup, never resumable.
    Cancel,
}

impl Suspension {
    /// Encode the C scheduler status explicitly; marker order has no ABI meaning.
    const fn status(self) -> u64 {
        match self {
            Self::Yield => 1,
            Self::Wait => 2,
            Self::Cancel => 5,
        }
    }
}

/// Match the declaration, not a source-level spelling or a block name.
fn suspension_kind(inst: InstructionValue<'_>) -> Option<Suspension> {
    let target = CallSiteValue::try_from(inst).ok()?.get_called_fn_value()?;
    match target.get_name().to_str().ok()? {
        YIELD => Some(Suspension::Yield),
        cold::WAIT => Some(Suspension::Wait),
        unwind::CANCEL_EXIT => Some(Suspension::Cancel),
        _ => None,
    }
}

/// Program counter, arguments, fixed slots, then optional terminal result.
struct Layout<'ctx> {
    /// Concrete frame type used by both constructor and resumer.
    ty: StructType<'ctx>,
    /// Original fixed allocas in relocation order, including SSA spills.
    slots: Vec<InstructionValue<'ctx>>,
    /// Index of the terminal packet, absent for an LLVM void return.
    result: Option<u32>,
}

/// Frame indices are LLVM struct indices; never truncate them.
fn index(n: usize) -> Result<u32, CodegenError> {
    u32::try_from(n).map_err(|error| {
        CodegenError::new(format!("async frame exceeds LLVM index range: {error}"))
    })
}

impl<'ctx> Layout<'ctx> {
    /// Do not let dynamic stack storage escape into another invocation.
    fn new(module: &Module<'ctx>, root: FunctionValue<'ctx>) -> Result<Self, CodegenError> {
        let ctx = module.get_context();
        let mut fields: Vec<BasicTypeEnum<'ctx>> = vec![ctx.i32_type().into()];
        fields.extend(root.get_param_iter().map(|arg| arg.get_type()));
        let mut slots = Vec::new();
        for instruction in root
            .get_basic_block_iter()
            .flat_map(BasicBlock::get_instructions)
        {
            if instruction.get_opcode() != InstructionOpcode::Alloca {
                continue;
            }
            let count = instruction
                .get_operand(0)
                .and_then(inkwell::values::Operand::value)
                .and_then(|v| v.into_int_value().get_zero_extended_constant());
            if count != Some(1) {
                return Err(CodegenError::new("dynamic storage cannot cross suspension"));
            }
            fields.push(
                instruction
                    .get_allocated_type()
                    .map_err(|error| CodegenError::new(format!("missing slot type: {error:?}")))?,
            );
            slots.push(instruction);
        }
        let result = if let Some(ty) = root.get_type().get_return_type() {
            let field = index(fields.len())?;
            fields.push(ty);
            Some(field)
        } else {
            None
        };
        Ok(Self {
            ty: ctx.struct_type(&fields, false),
            slots,
            result,
        })
    }
}

/// Replace the compiler marker and its terminating branch together. A cancel
/// edge already drained the current cleanup prefix, so it has no resume PC.
fn rewrite_suspend<'ctx>(
    module: &Module<'ctx>,
    data: inkwell::values::PointerValue<'ctx>,
    pc: inkwell::values::PointerValue<'ctx>,
    cases: &mut Vec<(inkwell::values::IntValue<'ctx>, BasicBlock<'ctx>)>,
    marker: InstructionValue<'ctx>,
    end: InstructionValue<'ctx>,
    kind: Suspension,
) -> Result<(), CodegenError> {
    let ctx = module.get_context();
    let builder = ctx.create_builder();
    builder.position_before(&end);
    if kind == Suspension::Cancel {
        if end.get_opcode() != InstructionOpcode::Unreachable {
            return Err(CodegenError::new("cancellation must have no successor"));
        }
    } else {
        let target = end
            .get_operand(0)
            .and_then(inkwell::values::Operand::block)
            .ok_or_else(|| CodegenError::new("missing resume target"))?;
        let state = ctx
            .i32_type()
            .const_int(u64::from(index(cases.len())?), false);
        cases.push((state, target));
        builder.build_store(pc, state)?;
        if kind == Suspension::Wait {
            let child = marker
                .get_operand(0)
                .and_then(inkwell::values::Operand::value)
                .ok_or_else(|| CodegenError::new("wait without a child"))?;
            let raw = data.get_type();
            let wait = declare(
                module,
                "opal_async_wait",
                ctx.void_type().fn_type(&[raw.into(), raw.into()], false),
            );
            builder.build_call(wait, &[data.into(), child.into()], "")?;
        }
    }
    builder.build_return(Some(&ctx.i32_type().const_int(kind.status(), false)))?;
    marker.erase_from_basic_block();
    end.erase_from_basic_block();
    Ok(())
}

/// Resolve the preparation function only for a compiler-marked cold body.
fn constructor_for<'ctx>(
    module: &Module<'ctx>,
    root: FunctionValue<'ctx>,
) -> Result<Option<FunctionValue<'ctx>>, CodegenError> {
    let Some(attr) = root.get_string_attribute(
        inkwell::attributes::AttributeLoc::Function,
        "opal.async.factory",
    ) else {
        return Ok(None);
    };
    let name = attr
        .get_string_value()
        .to_str()
        .map_err(|error| CodegenError::new(format!("invalid async factory name: {error}")))?;
    let factory = module
        .get_function(&format!("{}{name}", cold::PREPARE))
        .ok_or_else(|| CodegenError::new("missing frame constructor"))?;
    Ok(Some(factory))
}

/// Split off a resume function, leaving the root ABI (including native test
/// abort outcomes) intact. The scheduler never reads the application result.
fn lower_root<'ctx>(
    module: &Module<'ctx>,
    root: FunctionValue<'ctx>,
    native: Option<&CodegenContext<'ctx>>,
) -> Result<(), CodegenError> {
    let ctx = module.get_context();
    let builder = ctx.create_builder();
    let layout = Layout::new(module, root)?;
    let constructor = constructor_for(module, root)?;
    let raw = ctx.i8_type().ptr_type(AddressSpace::default());
    let poll_type = ctx.i32_type().fn_type(&[raw.into()], false);
    let poll = module.add_function("__opal.resume", poll_type, Some(Linkage::Internal));
    let dispatch = ctx.append_basic_block(poll, "dispatch");
    builder.position_at_end(dispatch);
    let data = poll
        .get_first_param()
        .ok_or_else(|| CodegenError::new("missing frame"))?
        .into_pointer_value();
    let frame =
        builder.build_pointer_cast(data, layout.ty.ptr_type(AddressSpace::default()), "frame")?;
    let pc = builder.build_struct_gep(frame, 0, "pc")?;
    // Enter the capture prefix exactly once. On resumption a parameter may
    // already have moved or been donated; do not even reload the old bits.
    let activate = ctx.append_basic_block(poll, "activate");
    builder.position_at_end(activate);
    let mut arguments = Vec::new();
    for (n, argument) in root.get_param_iter().enumerate() {
        let addr = builder.build_struct_gep(frame, index(n.saturating_add(1))?, "arg")?;
        arguments.push(builder.build_load(addr, "input")?);
        builder.build_store(addr, argument.get_type().const_zero())?;
    }
    builder.position_at_end(dispatch);
    for (n, slot) in layout.slots.iter().enumerate() {
        let field = index(arguments.len().saturating_add(n).saturating_add(1))?;
        let addr = builder.build_struct_gep(frame, field, "slot")?;
        let inst = addr
            .as_instruction_value()
            .ok_or_else(|| CodegenError::new("missing slot address"))?;
        slot.replace_all_uses_with(&inst);
        slot.erase_from_basic_block();
    }
    let blocks = move_body(root, poll, &arguments)?;
    let first = blocks
        .first()
        .ok_or_else(|| CodegenError::new("empty async root"))?;
    builder.position_at_end(activate);
    builder.build_unconditional_branch(*first)?;
    let mut cases = vec![(ctx.i32_type().const_zero(), activate)];
    for block in blocks {
        let end = block
            .get_terminator()
            .ok_or_else(|| CodegenError::new("unterminated async block"))?;
        if let Some((suspend, kind)) = block
            .get_instructions()
            .find_map(|i| suspension_kind(i).map(|kind| (i, kind)))
        {
            rewrite_suspend(module, data, pc, &mut cases, suspend, end, kind)?;
        } else if end.get_opcode() == InstructionOpcode::Return {
            builder.position_before(&end);
            if let Some(field) = layout.result {
                let value = end
                    .get_operand(0)
                    .and_then(inkwell::values::Operand::value)
                    .ok_or_else(|| CodegenError::new("missing async result"))?;
                let destination = builder.build_struct_gep(frame, field, "result")?;
                if let (Some(cg), Some(_)) = (native, constructor) {
                    end.erase_from_basic_block();
                    cg.builder.position_at_end(block);
                    cold::publish_native(cg, root, data, destination, value.into_struct_value())?;
                    continue;
                }
                builder.build_store(destination, value)?;
                if constructor.is_some() {
                    cold::publish(module, &builder, data, destination)?;
                }
            }
            builder.build_return(Some(&ctx.i32_type().const_zero()))?;
            end.erase_from_basic_block();
        }
    }
    let invalid = ctx.append_basic_block(poll, "invalid.state");
    builder.position_at_end(invalid);
    builder.build_unreachable()?;
    builder.position_at_end(dispatch);
    let state = builder.build_load(pc, "state")?.into_int_value();
    builder.build_switch(state, invalid, &cases)?;
    if let Some(factory) = constructor {
        factory.set_linkage(Linkage::Internal);
        // Leave the emptied private body as an unused declaration.
        root.set_linkage(Linkage::External);
        return emit_driver(module, factory, poll, &layout, None, None);
    }
    let runner = if native.is_some() {
        "opal_async_run_virtual"
    } else {
        "opal_async_run"
    };
    emit_driver(module, root, poll, &layout, Some(runner), native)
}

/// Move the original blocks intact, preserving every branch and instruction
/// identity. No detached LLVM blocks survive module destruction.
fn move_body<'ctx>(
    root: FunctionValue<'ctx>,
    poll: FunctionValue<'ctx>,
    arguments: &[BasicValueEnum<'ctx>],
) -> Result<Vec<BasicBlock<'ctx>>, CodegenError> {
    use inkwell::llvm_sys::core::{LLVMAppendExistingBasicBlock, LLVMReplaceAllUsesWith};
    for (parameter, load) in root.get_param_iter().zip(arguments) {
        if parameter.get_type() != load.get_type() {
            return Err(CodegenError::new("async argument changed layout"));
        }
        // SAFETY: the replacement is a same-typed load in the same context.
        // Parameter uses initialize local storage on entry, dominated by the
        // activation block. The driver that needs the original arguments has
        // not yet been emitted. Post-lowering verification checks dominance.
        unsafe {
            LLVMReplaceAllUsesWith(parameter.as_value_ref(), load.as_value_ref());
        }
    }
    let blocks = root.get_basic_blocks();
    for block in &blocks {
        block
            .remove_from_function()
            .map_err(|()| CodegenError::new("detached async block"))?;
        // SAFETY: removal detaches but does not delete this block. Append it
        // exactly once to the resumer in the same module before doing any IR work.
        unsafe {
            LLVMAppendExistingBasicBlock(poll.as_value_ref(), block.as_mut_ptr());
        }
    }
    Ok(blocks)
}

/// A factory returns the cold task without polling. Only a synchronous root
/// drives the scheduler and transfers the terminal result back to its caller.
fn emit_driver<'ctx>(
    module: &Module<'ctx>,
    root: FunctionValue<'ctx>,
    poll: FunctionValue<'ctx>,
    layout: &Layout<'ctx>,
    runner: Option<&str>,
    native: Option<&CodegenContext<'ctx>>,
) -> Result<(), CodegenError> {
    let ctx = module.get_context();
    let b = ctx.create_builder();
    b.position_at_end(ctx.append_basic_block(root, "drive"));
    let raw = ctx.i8_type().ptr_type(AddressSpace::default());
    let resume = poll.as_global_value().as_pointer_value();
    let new = declare(
        module,
        "opal_async_new",
        raw.fn_type(&[ctx.i64_type().into(), resume.get_type().into()], false),
    );
    let data = declare(
        module,
        "opal_async_frame",
        raw.fn_type(&[raw.into()], false),
    );
    let action = ctx.void_type().fn_type(&[raw.into()], false);
    let release = declare(module, "opal_async_release", action);
    let size = layout
        .ty
        .size_of()
        .ok_or_else(|| CodegenError::new("unsized async frame"))?;
    let task = b
        .build_call(new, &[size.into(), resume.into()], "task")?
        .try_as_basic_value()
        .basic()
        .ok_or_else(|| CodegenError::new("missing task"))?;
    let ptr = b
        .build_call(data, &[task.into()], "storage")?
        .try_as_basic_value()
        .basic()
        .ok_or_else(|| CodegenError::new("missing storage"))?
        .into_pointer_value();
    let frame = b.build_pointer_cast(ptr, layout.ty.ptr_type(AddressSpace::default()), "frame")?;
    for (n, arg) in root.get_param_iter().enumerate() {
        let slot = b.build_struct_gep(frame, index(n.saturating_add(1))?, "arg")?;
        b.build_store(slot, arg)?;
    }
    let Some(runner) = runner else {
        b.build_return(Some(&task))?;
        return Ok(());
    };
    let run = declare(module, runner, action);
    b.build_call(run, &[task.into()], "")?;
    // Cancellation publishes no application value. A test must unwind via
    // its native failure ABI so the harness still tears down this attempt.
    completed::check_root(module, native, &b, root, task)?;
    let result = layout
        .result
        .map(|field| {
            let slot = b.build_struct_gep(frame, field, "result")?;
            b.build_load(slot, "take")
        })
        .transpose()?;
    b.build_call(release, &[task.into()], "")?;
    b.build_return(
        result
            .as_ref()
            .map(|value| -> &dyn BasicValue<'ctx> { value }),
    )?;
    Ok(())
}
