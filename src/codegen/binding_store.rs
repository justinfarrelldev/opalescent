#![allow(
    clippy::all,
    clippy::missing_docs_in_private_items,
    reason = "internal codegen implementation module"
)]

extern crate alloc;

use crate::codegen::context::CodegenContext;
use crate::codegen::error::CodegenError;
use crate::codegen::expressions::CodegenEnv;
use crate::codegen::rc_emitter::RcEmitter;
use crate::codegen::string_ownership::{emit_string_release, emit_string_retain};
use crate::type_system::heap_class::{HeapClass, classify_core_type};
use crate::type_system::types::CoreType;
use alloc::borrow::Cow;
use alloc::format;
use inkwell::values::BasicValueEnum;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum StoreMode {
    Retain,
    // Only valid when the lowering site proves the stored RC value is fresh/linear.
    TakeOwned,
}

/// Publish the cache's share only on successful initialization. The root
/// list owns this share until terminal teardown, separate from accessor reads.
pub(crate) fn register_module_root<'ctx>(
    codegen: &CodegenContext<'ctx>,
    ty: &CoreType,
    value: BasicValueEnum<'ctx>,
) -> Result<(), CodegenError> {
    if !binding_requires_rc_cleanup(codegen, ty) {
        return Ok(());
    }
    if let Some(fields) = inline_fields(ty) {
        return visit_fields(codegen, fields, value, |child, field| {
            register_module_root(codegen, child, field)
        });
    }
    let symbol = if uses_string_registry(ty) {
        "opal_string_register_module_root"
    } else {
        "opal_rc_register_module_root"
    };
    let function = codegen.module.get_function(symbol).unwrap_or_else(|| {
        let pointer = codegen
            .context
            .i8_type()
            .ptr_type(inkwell::AddressSpace::default());
        codegen.module.add_function(
            symbol,
            codegen
                .context
                .void_type()
                .fn_type(&[pointer.into()], false),
            None,
        )
    });
    let _call = codegen
        .builder
        .build_call(function, &[value.into()], "module.owner")?;
    Ok(())
}

pub(crate) fn initialize_binding_value<'context>(
    codegen_context: &CodegenContext<'context>,
    env: &mut CodegenEnv<'context>,
    binding_name: &str,
    value: BasicValueEnum<'context>,
    operation: &str,
    retain_new_value: bool,
) -> Result<(), CodegenError> {
    let Some(binding_snapshot) = env.variables.get(binding_name).cloned() else {
        return Err(CodegenError::new(format!(
            "{operation} target '{binding_name}' not found"
        )));
    };

    if retain_new_value {
        retain_new_binding_value_if_needed(codegen_context, &binding_snapshot.core_type, value)?;
    }

    let initialized = codegen_context
        .builder
        .build_store(binding_snapshot.alloca, value)?;
    super::suspension::ownership::publish(
        codegen_context,
        &binding_snapshot.core_type,
        initialized,
    )?;
    clear_array_binding_metadata(env, binding_name);
    Ok(())
}

pub(crate) fn store_binding_overwrite_rc_safe<'context>(
    codegen_context: &CodegenContext<'context>,
    env: &mut CodegenEnv<'context>,
    binding_name: &str,
    value: BasicValueEnum<'context>,
    operation: &str,
) -> Result<(), CodegenError> {
    store_binding_overwrite_rc_safe_with_mode(
        codegen_context,
        env,
        binding_name,
        value,
        operation,
        StoreMode::Retain,
    )
}

pub(crate) fn store_binding_overwrite_rc_safe_with_mode<'context>(
    codegen_context: &CodegenContext<'context>,
    env: &mut CodegenEnv<'context>,
    binding_name: &str,
    value: BasicValueEnum<'context>,
    operation: &str,
    store_mode: StoreMode,
) -> Result<(), CodegenError> {
    let Some(binding_snapshot) = env.variables.get(binding_name).cloned() else {
        return Err(CodegenError::new(format!(
            "{operation} target '{binding_name}' not found"
        )));
    };

    overwrite_typed_slot(
        codegen_context,
        &binding_snapshot.core_type,
        binding_snapshot.alloca,
        value,
        operation,
        store_mode,
    )?;
    clear_array_binding_metadata(env, binding_name);
    Ok(())
}

/// The same ordinary retain/store/release policy serves bindings and field slots.
pub(crate) fn overwrite_typed_slot<'context>(
    codegen_context: &CodegenContext<'context>,
    core_type: &CoreType,
    slot: inkwell::values::PointerValue<'context>,
    value: BasicValueEnum<'context>,
    operation: &str,
    store_mode: StoreMode,
) -> Result<(), CodegenError> {
    let old_value = binding_requires_rc_cleanup(codegen_context, core_type)
        .then(|| {
            codegen_context
                .builder
                .build_load(slot, &format!("{operation}.old.load"))
        })
        .transpose()?;
    prepare_new_binding_value_for_store_mode(
        codegen_context,
        core_type,
        value,
        store_mode,
        operation,
    )?;
    codegen_context.builder.build_store(slot, value)?;
    if let Some(previous_value) = old_value {
        release_binding_value_if_needed(codegen_context, core_type, previous_value, "overwrite")?;
    }
    Ok(())
}

fn clear_array_binding_metadata(env: &mut CodegenEnv<'_>, binding_name: &str) {
    if let Some(binding) = env.variables.get_mut(binding_name) {
        if matches!(binding.core_type, CoreType::Array(_)) {
            binding.length = None;
            binding.capacity = None;
        }
    }
}

fn binding_heap_class(core_type: &CoreType) -> HeapClass {
    classify_core_type(core_type)
}

pub(crate) fn inline_fields(ty: &CoreType) -> Option<&[CoreType]> {
    match *ty {
        CoreType::Generic {
            ref name,
            ref type_args,
        } if name == "Pair" && type_args.len() == 2 => Some(type_args),
        _ => None,
    }
}

/// Transfer an owned edge into longer-lived storage. Managed pointers keep
/// their original share (and identity); an unloadable literal needs its own
/// storage. Heap children already established this invariant at construction.
pub(crate) fn aggregate_transfer<'ctx>(
    cg: &CodegenContext<'ctx>,
    ty: &CoreType,
    value: BasicValueEnum<'ctx>,
) -> Result<BasicValueEnum<'ctx>, CodegenError> {
    if let Some(fields) = inline_fields(ty) {
        let mut result = value.into_struct_value();
        for (i, field) in fields.iter().enumerate() {
            let index = u32::try_from(i)
                .map_err(|error| CodegenError::new(format!("invalid inline field: {error}")))?;
            let child = cg
                .builder
                .build_extract_value(result, index, "aggregate.child")?;
            let moved = aggregate_transfer(cg, field, child)?;
            result = cg
                .builder
                .build_insert_value(result, moved, index, "aggregate.owned")?
                .into_struct_value();
        }
        return Ok(result.into());
    }
    if !uses_string_registry(ty) {
        return Ok(value);
    }
    let symbol = "opal_string_move_to_heap";
    let function = cg.module.get_function(symbol).unwrap_or_else(|| {
        use inkwell::types::BasicType;
        let raw = value.get_type();
        cg.module
            .add_function(symbol, raw.fn_type(&[raw.into()], false), None)
    });
    cg.builder
        .build_call(function, &[value.into()], "aggregate.text")?
        .try_as_basic_value()
        .basic()
        .ok_or_else(|| CodegenError::new("missing aggregate text"))
}

/// Walk the actual lowered inline layout, never an assumed pointer stride.
pub(crate) fn visit_fields<'ctx>(
    codegen: &CodegenContext<'ctx>,
    fields: &[CoreType],
    value: BasicValueEnum<'ctx>,
    mut visit: impl FnMut(&CoreType, BasicValueEnum<'ctx>) -> Result<(), CodegenError>,
) -> Result<(), CodegenError> {
    for (index, ty) in (0_u32..).zip(fields) {
        if binding_requires_rc_cleanup(codegen, ty) {
            let child = codegen.builder.build_extract_value(
                value.into_struct_value(),
                index,
                "owner.field",
            )?;
            visit(ty, child)?;
        }
    }
    Ok(())
}

/// Error inspector results have string identity, including static sentinels.
/// Never subtract an RC header from an unregistered string address.
pub(crate) fn uses_string_registry(ty: &CoreType) -> bool {
    *ty == CoreType::String
        || matches!(*ty, CoreType::Generic { ref name, ref type_args } if name == "Error" && type_args.is_empty())
}

pub(crate) fn binding_requires_rc_cleanup(
    codegen: &CodegenContext<'_>,
    core_type: &CoreType,
) -> bool {
    inline_fields(core_type).is_some_and(|fields| {
        fields
            .iter()
            .any(|field| binding_requires_rc_cleanup(codegen, field))
    }) || uses_string_registry(core_type)
        || crate::type_system::async_types::is_async_callable(core_type)
        || matches!(binding_heap_class(core_type), HeapClass::ReferenceCounted)
        || matches!(*core_type, CoreType::Generic { ref name, ref type_args }
            if type_args.is_empty() && codegen.is_managed_nominal(name))
}

/// Decode a second-class parameter without acquiring ownership of the value.
/// The parameter stores only the raw caller address. Loading through that
/// address reads or writes the caller's slot, never a shallow local copy.
pub(crate) fn load_borrowed_address<'context>(
    codegen: &CodegenContext<'context>,
    argument: BasicValueEnum<'context>,
) -> Result<inkwell::values::PointerValue<'context>, CodegenError> {
    if !argument.is_pointer_value() {
        return Err(CodegenError::new(
            "borrowed parameter requires a raw address",
        ));
    }
    let slot = codegen
        .builder
        .build_alloca(argument.get_type(), "borrow.address")?;
    codegen.builder.build_store(slot, argument)?;
    let address = codegen.builder.build_load(slot, "borrow.address.load")?;
    Ok(address.into_pointer_value())
}

/// Ownership at the expression boundary. Owned includes aliases for which
/// the producer acquired a separate strong reference, not just allocations.
#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub(crate) enum Ownership {
    Trivial,
    Static,
    Borrowed,
    Owned,
}

pub(crate) fn value_expr_is_borrowed(env: &CodegenEnv<'_>, expr: &crate::ast::Expr) -> bool {
    managed_provenance(env, expr) == Ownership::Borrowed
}

fn managed_provenance(env: &CodegenEnv<'_>, mut expr: &crate::ast::Expr) -> Ownership {
    use crate::ast::Expr;
    loop {
        match *expr {
            Expr::Identifier { ref name, .. } => {
                // Materializing a named async function allocates an owned
                // environment. A local alias, in contrast, borrows its slot.
                let factory = env
                    .imported_signatures
                    .get(name)
                    .is_some_and(crate::type_system::async_types::is_async_callable);
                return if env.variables.contains_key(name)
                    || (!factory && !env.value_accessors.contains_key(name))
                {
                    Ownership::Borrowed
                } else {
                    Ownership::Owned
                };
            }
            Expr::Literal { .. } => return Ownership::Static,
            // A temporary receiver promotes its projected child before drop.
            Expr::Member {
                object: ref inner, ..
            }
            | Expr::BorrowArgument {
                target: ref inner, ..
            }
            | Expr::Parenthesized {
                expr: ref inner, ..
            }
            | Expr::Constrain {
                value: ref inner, ..
            } => expr = inner,
            _ => return Ownership::Owned,
        }
    }
}

pub(crate) fn result_ownership(
    codegen: &CodegenContext<'_>,
    env: &CodegenEnv<'_>,
    expr: &crate::ast::Expr,
    core: &CoreType,
) -> Ownership {
    if crate::type_system::async_types::channels::affine_value(core) {
        // Ordinary endpoint reads take and clear their slot. Only method
        // receiver loads bypass that move, including a deferred close.
        return Ownership::Owned;
    }
    if binding_requires_rc_cleanup(codegen, core) {
        // Materializing an overloaded printer for a concrete destination
        // allocates a new closure. Never borrow (or donate) the generic
        // receiver just because the source expression is an identifier.
        if let crate::ast::Expr::Identifier { ref name, .. } = *super::reuse::allocation_root(expr)
        {
            if env.variables.get(name).is_some_and(|binding| {
                super::native_callable::specialized_printer(&binding.core_type, core)
            }) {
                return Ownership::Owned;
            }
        }
        managed_provenance(env, expr)
    } else {
        Ownership::Trivial
    }
}

/// Materialize a value whose lifetime spans the surrounding operand scope.
pub(crate) fn lower_held_operand<'ctx>(
    codegen: &CodegenContext<'ctx>,
    env: &mut CodegenEnv<'ctx>,
    expr: &crate::ast::Expr,
    expected: Option<&CoreType>,
) -> Result<BasicValueEnum<'ctx>, CodegenError> {
    let value = super::expressions::codegen_expression(codegen, env, expr, expected)?;
    if value.is_pointer_value() || value.is_struct_value() {
        let core = super::statements::inference::infer_core_type_from_expr(codegen, env, expr);
        let ownership = result_ownership(codegen, env, expr, &core);
        if matches!(ownership, Ownership::Borrowed | Ownership::Owned) {
            hold_managed_initializer(codegen, env, &core, value, ownership == Ownership::Borrowed)?;
        }
    }
    Ok(value)
}

/// Use the same concrete destination for lowering and ownership. An overloaded
/// callable identifier can produce an owned specialization, not a borrowed slot.
pub(crate) fn lower_initializer<'ctx>(
    codegen: &CodegenContext<'ctx>,
    env: &mut CodegenEnv<'ctx>,
    expr: &crate::ast::Expr,
    destination: &CoreType,
) -> Result<BasicValueEnum<'ctx>, CodegenError> {
    let value = super::expressions::codegen_expression(codegen, env, expr, Some(destination))?;
    let retain = result_ownership(codegen, env, expr, destination) == Ownership::Borrowed;
    hold_managed_initializer(codegen, env, destination, value, retain)?;
    Ok(value)
}

/// Hold a managed initializer until the enclosing allocation takes ownership.
/// On a nonlocal error or return the ordinary scope cleanup releases this reference.
pub(crate) fn hold_managed_initializer<'context>(
    codegen: &CodegenContext<'context>,
    env: &mut CodegenEnv<'context>,
    core_type: &CoreType,
    value: BasicValueEnum<'context>,
    retain: bool,
) -> Result<(), CodegenError> {
    let _owner = hold_managed_value(codegen, env, core_type, value, retain)?;
    Ok(())
}

/// Register a provisional reference and return its slot for an explicit transfer.
pub(crate) fn hold_managed_value<'context>(
    codegen: &CodegenContext<'context>,
    env: &mut CodegenEnv<'context>,
    core_type: &CoreType,
    value: BasicValueEnum<'context>,
    retain: bool,
) -> Result<Option<inkwell::values::PointerValue<'context>>, CodegenError> {
    // A cold handle is linear rather than reference counted. A move already
    // cleared its source, so the provisional construction prefix must be its
    // sole owner until the entire result is ready to transfer.
    let linear = crate::type_system::async_types::linear(core_type);
    if !linear && !binding_requires_rc_cleanup(codegen, core_type) {
        return Ok(None);
    }
    let name = env.next_name("initializer.temporary");
    let alloca = codegen.builder.build_alloca(value.get_type(), &name)?;
    env.variables.insert(
        name.clone(),
        super::expressions::VariableBinding {
            alloca,
            core_type: core_type.clone(),
            length: None,
            capacity: None,
            is_mutable: false,
        },
    );
    env.register_provisional_owner(&name);
    initialize_binding_value(
        codegen,
        env,
        &name,
        value,
        "initializer.temporary",
        retain && !linear,
    )?;
    Ok(Some(alloca))
}

pub(crate) fn retain_new_binding_value_if_needed<'context>(
    codegen_context: &CodegenContext<'context>,
    core_type: &CoreType,
    value: BasicValueEnum<'context>,
) -> Result<(), CodegenError> {
    if !binding_requires_rc_cleanup(codegen_context, core_type) {
        return Ok(());
    }
    if let Some(fields) = inline_fields(core_type) {
        return visit_fields(codegen_context, fields, value, |ty, field| {
            retain_new_binding_value_if_needed(codegen_context, ty, field)
        });
    }
    if uses_string_registry(core_type) {
        return emit_string_retain(codegen_context, value, "string.binding.retain");
    }
    if !value.is_pointer_value() {
        return Err(CodegenError::new(format!(
            "RC-bearing binding type '{core_type}' expected pointer value during overwrite"
        )));
    }

    let emitter = RcEmitter::new(&codegen_context.builder, &codegen_context.module);
    emitter.emit_inc(value.into_pointer_value())
}

fn prepare_new_binding_value_for_store_mode<'context>(
    codegen_context: &CodegenContext<'context>,
    core_type: &CoreType,
    value: BasicValueEnum<'context>,
    store_mode: StoreMode,
    operation: &str,
) -> Result<(), CodegenError> {
    if !binding_requires_rc_cleanup(codegen_context, core_type) {
        return Ok(());
    }
    if !value.is_pointer_value() && inline_fields(core_type).is_none() {
        return Err(CodegenError::new(format!(
            "RC-bearing binding type '{core_type}' expected pointer value during {operation}"
        )));
    }

    match store_mode {
        StoreMode::Retain => retain_new_binding_value_if_needed(codegen_context, core_type, value),
        StoreMode::TakeOwned => Ok(()),
    }
}

/// Consume a lexical registration. A cold handle needs its capture drop,
/// not an RC decrement; both kinds clear their frame slot before callbacks.
pub(super) fn retire_binding<'ctx>(
    cg: &CodegenContext<'ctx>,
    binding: &super::expressions::VariableBinding<'ctx>,
) -> Result<(), CodegenError> {
    if crate::type_system::async_types::is_started(&binding.core_type) {
        // The owner list, not this observation right, drains unread tasks.
        // Never load a child address after join has freed its frame.
        return super::suspension::ownership::clear(cg, binding, false);
    }
    let linear = crate::type_system::async_types::linear(&binding.core_type);
    if !linear && !binding_requires_rc_cleanup(cg, &binding.core_type) {
        return Ok(());
    }
    let value = cg
        .builder
        .build_load(binding.alloca, "scope.release.load")?;
    super::suspension::ownership::clear(cg, binding, false)?;
    if linear {
        super::suspension::settled::drop_linear(cg, &binding.core_type, value)
    } else {
        release_binding_value_if_needed(cg, &binding.core_type, value, "scope cleanup")
    }
}

pub(crate) fn release_binding_value_if_needed<'context>(
    codegen_context: &CodegenContext<'context>,
    core_type: &CoreType,
    value: BasicValueEnum<'context>,
    operation: impl Into<Cow<'static, str>>,
) -> Result<(), CodegenError> {
    if !binding_requires_rc_cleanup(codegen_context, core_type) {
        return Ok(());
    }
    if let Some(fields) = inline_fields(core_type) {
        return visit_fields(codegen_context, fields, value, |ty, field| {
            release_binding_value_if_needed(codegen_context, ty, field, "inline field")
        });
    }
    if uses_string_registry(core_type) {
        return emit_string_release(codegen_context, value, "string.binding.release");
    }
    if !value.is_pointer_value() {
        let operation = operation.into();
        return Err(CodegenError::new(format!(
            "RC-bearing binding type '{core_type}' expected pointer value during {operation}"
        )));
    }

    let emitter = RcEmitter::new(&codegen_context.builder, &codegen_context.module);
    emitter.emit_dec(value.into_pointer_value())
}
