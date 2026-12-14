extern crate alloc;

use super::adts_fields::own_managed_field;
use crate::codegen::context::CodegenContext;
use crate::codegen::error::CodegenError;
use crate::codegen::expressions::{CodegenEnv, codegen_expression};
use crate::codegen::expressions_array::{declare_or_get_drop_child, requires_rc_runtime_hooks};
use crate::codegen::rc_emitter::RcEmitter;
use crate::codegen::statements::unwind_scope_without_cleanup;
use crate::codegen::string_ownership::retain_string_for_expr_boundary;
use crate::codegen::types::core_type_to_llvm;
use crate::type_system::types::CoreType;
use alloc::string::String;
use alloc::vec::Vec;
use inkwell::AddressSpace;
use inkwell::types::{BasicTypeEnum, StructType};
use inkwell::values::{BasicValue, BasicValueEnum, PointerValue};

/// One field layout determines construction, projected field addresses, and drops.
fn variant_fields_type<'context>(
    context: &'context inkwell::context::Context,
    fields: &[(String, CoreType)],
) -> StructType<'context> {
    let elements: Vec<_> = fields
        .iter()
        .map(|&(_, ref ty)| core_type_to_llvm(context, ty))
        .collect();
    context.struct_type(&elements, false)
}

/// All sum shapes start with the same tag; only the selected payload follows it.
fn tagged_variant_type<'context>(
    context: &'context inkwell::context::Context,
    payload: BasicTypeEnum<'context>,
) -> StructType<'context> {
    context.struct_type(&[context.i64_type().into(), payload], false)
}

/// Cast a pointer-backed nominal for field access, routing sum variants through their payload.
pub fn pointer_for_pointer_backed_field_access<'context>(
    codegen_context: &CodegenContext<'context>,
    env: &mut CodegenEnv<'context>,
    type_name: &str,
    object_ptr: PointerValue<'context>,
    struct_type: StructType<'context>,
) -> Result<PointerValue<'context>, CodegenError> {
    // Only the nominal suffix can be a variant path. Canonical module paths
    // can contain periods even when the payload is a product.
    let nominal_suffix = type_name.rsplit("::").next().unwrap_or(type_name);
    if nominal_suffix.contains('.')
        && !env
            .adt_product_layouts
            .contains(env.adt_layout_key(type_name))
    {
        let tagged_type = tagged_variant_type(codegen_context.context, struct_type.into());
        let tagged_ptr = codegen_context.builder.build_pointer_cast(
            object_ptr,
            tagged_type.ptr_type(AddressSpace::default()),
            &env.next_name("variant.field.tagged.cast"),
        )?;
        return codegen_context
            .builder
            .build_struct_gep(tagged_ptr, 1, &env.next_name("variant.field.payload.ptr"))
            .map_err(CodegenError::from);
    }
    codegen_context
        .builder
        .build_pointer_cast(
            object_ptr,
            struct_type.ptr_type(AddressSpace::default()),
            &env.next_name("field.ptr.cast"),
        )
        .map_err(CodegenError::from)
}

/// Lower sum variant constructors into tagged-union struct values or pointer-backed nominals.
#[expect(
    clippy::too_many_lines,
    reason = "sum constructor lowering keeps tag, payload, and copy ABI together"
)]
pub fn codegen_sum_variant_constructor<'context>(
    codegen_context: &CodegenContext<'context>,
    env: &mut CodegenEnv<'context>,
    fields: &[crate::ast::ConstructorField],
    expected_type: Option<&CoreType>,
    variant_tag: i64,
    variant_layout_name: Option<&str>,
    reuse_slot: Option<PointerValue<'context>>,
) -> Result<BasicValueEnum<'context>, CodegenError> {
    let owns_payload = matches!(expected_type, Some(&CoreType::Generic { .. }));
    let variant_field_layout = variant_layout_name
        .and_then(|name| env.adt_field_layout(name))
        .cloned();
    let payload_type = variant_field_layout
        .as_deref()
        .map(|layout| variant_fields_type(codegen_context.context, layout));
    let payload_storage = payload_type.map_or_else(
        || codegen_context.context.i8_type().array_type(64).into(),
        BasicTypeEnum::from,
    );
    let tagged_type = tagged_variant_type(codegen_context.context, payload_storage);
    let alloca = codegen_context
        .builder
        .build_alloca(tagged_type, &env.next_name("sum.alloca"))?;

    // SAFETY: GEP targets the tag field on the same stack-allocated tagged union value.
    let tag_ptr = unsafe {
        codegen_context.builder.build_in_bounds_gep(
            alloca,
            &[
                codegen_context.context.i32_type().const_zero(),
                codegen_context.context.i32_type().const_zero(),
            ],
            &env.next_name("sum.tag.ptr"),
        )?
    };
    let _store_tag = codegen_context.builder.build_store(
        tag_ptr,
        codegen_context
            .context
            .i64_type()
            .const_int(u64::try_from(variant_tag).unwrap_or_default(), true),
    )?;

    if let Some((field_layout, payload_struct_type)) =
        variant_field_layout.as_deref().zip(payload_type)
    {
        let payload_array_ptr = codegen_context.builder.build_struct_gep(
            alloca,
            1,
            &env.next_name("sum.payload.ptr"),
        )?;
        let payload_struct_ptr = codegen_context.builder.build_pointer_cast(
            payload_array_ptr,
            payload_struct_type.ptr_type(AddressSpace::default()),
            &env.next_name("sum.payload.struct.cast"),
        )?;
        // Keep provisional array owners live until all payload initializers succeed.
        if owns_payload {
            let _provisional_scope = env.enter_scope();
        }
        for (field_index, &(ref field_name, ref field_type)) in field_layout.iter().enumerate() {
            let Some(constructor_field) = fields.iter().find(|field| field.name == *field_name)
            else {
                continue;
            };
            let lowered_value = codegen_expression(
                codegen_context,
                env,
                &constructor_field.value,
                Some(field_type),
            )?;
            if owns_payload
                && crate::codegen::binding_store::binding_requires_rc_cleanup(
                    codegen_context,
                    field_type,
                )
            {
                own_managed_field(
                    codegen_context,
                    env,
                    field_type,
                    &constructor_field.value,
                    lowered_value,
                )?;
            } else if field_type == &CoreType::String {
                retain_string_for_expr_boundary(
                    codegen_context,
                    env,
                    &constructor_field.value,
                    lowered_value,
                )?;
            }
            let Ok(converted_index) = u64::try_from(field_index) else {
                continue;
            };
            // SAFETY: GEP indexes a field within the payload struct using a known layout index.
            let field_ptr = unsafe {
                codegen_context.builder.build_in_bounds_gep(
                    payload_struct_ptr,
                    &[
                        codegen_context.context.i32_type().const_zero(),
                        codegen_context
                            .context
                            .i32_type()
                            .const_int(converted_index, false),
                    ],
                    &env.next_name("sum.payload.field.ptr"),
                )?
            };
            let _store_field = codegen_context
                .builder
                .build_store(field_ptr, lowered_value)?;
        }
        if owns_payload {
            unwind_scope_without_cleanup(env);
        }
    } else {
        for field in fields {
            let _payload_value = codegen_expression(codegen_context, env, &field.value, None)?;
        }
    }

    if owns_payload {
        let drop_children_fn = match (variant_layout_name, variant_field_layout.as_deref()) {
            (Some(layout_name), Some(field_layout))
                if field_layout.iter().any(|&(_, ref field_type)| {
                    requires_rc_runtime_hooks(codegen_context, field_type)
                        || field_type == &CoreType::String
                }) =>
            {
                Some(declare_or_get_sum_variant_drop_children_fn(
                    codegen_context,
                    env,
                    layout_name,
                    field_layout,
                )?)
            }
            _ => None,
        };
        return store_sum_variant_as_nominal_payload(
            codegen_context,
            env,
            tagged_type,
            alloca,
            drop_children_fn,
            reuse_slot,
        );
    }

    codegen_context
        .builder
        .build_load(alloca, &env.next_name("sum.value"))
        .map_err(CodegenError::from)
}

/// Build or fetch a child-drop callback specialized to one immutable sum variant payload.
#[expect(
    clippy::too_many_lines,
    reason = "variant payload child-drop callback mirrors nominal product callback lowering"
)]
fn declare_or_get_sum_variant_drop_children_fn<'context>(
    codegen_context: &CodegenContext<'context>,
    _env: &mut CodegenEnv<'context>,
    layout_name: &str,
    field_layout: &[(String, CoreType)],
) -> Result<PointerValue<'context>, CodegenError> {
    let sanitized_layout_name = layout_name
        .chars()
        .map(|ch| if ch.is_ascii_alphanumeric() { ch } else { '_' })
        .collect::<String>();
    let function_name = format!("__opalescent_drop_children_sum_{sanitized_layout_name}");
    let i8_ptr_type = codegen_context
        .context
        .i8_type()
        .ptr_type(AddressSpace::default());
    if let Some(function) = codegen_context.module.get_function(function_name.as_str()) {
        return Ok(function
            .as_global_value()
            .as_pointer_value()
            .const_cast(i8_ptr_type));
    }

    let context = codegen_context.context;
    let i8_ptr_ptr_type = i8_ptr_type.ptr_type(AddressSpace::default());
    let i8_ptr_ptr_ptr_type = i8_ptr_ptr_type.ptr_type(AddressSpace::default());
    let size_t_ptr_type = context.i64_type().ptr_type(AddressSpace::default());
    let function_type = context.void_type().fn_type(
        &[
            i8_ptr_type.into(),
            i8_ptr_ptr_ptr_type.into(),
            size_t_ptr_type.into(),
            size_t_ptr_type.into(),
        ],
        false,
    );
    let function = codegen_context.module.add_function(
        function_name.as_str(),
        function_type,
        Some(inkwell::module::Linkage::Internal),
    );
    let entry = context.append_basic_block(function, "entry");
    let current_block = codegen_context.builder.get_insert_block();
    codegen_context.builder.position_at_end(entry);

    let payload = function
        .get_nth_param(0)
        .expect("sum child-drop callback should receive payload")
        .into_pointer_value();
    let stack = function
        .get_nth_param(1)
        .expect("sum child-drop callback should receive stack")
        .into_pointer_value();
    let stack_top = function
        .get_nth_param(2)
        .expect("sum child-drop callback should receive stack_top")
        .into_pointer_value();
    let stack_cap = function
        .get_nth_param(3)
        .expect("sum child-drop callback should receive stack_cap")
        .into_pointer_value();

    let payload_type = variant_fields_type(context, field_layout);
    let tagged_type = tagged_variant_type(context, payload_type.into());
    let tagged_ptr = codegen_context.builder.build_pointer_cast(
        payload,
        tagged_type.ptr_type(AddressSpace::default()),
        "sum.drop.tagged.cast",
    )?;
    let payload_struct_ptr =
        codegen_context
            .builder
            .build_struct_gep(tagged_ptr, 1, "sum.drop.payload.ptr")?;
    for (index, &(_, ref field_type)) in field_layout.iter().enumerate() {
        if !requires_rc_runtime_hooks(codegen_context, field_type)
            && field_type != &CoreType::String
        {
            continue;
        }
        let converted_index = u64::try_from(index)
            .map_err(|conversion_error| CodegenError::new(format!("{conversion_error}")))?;
        // SAFETY: GEP indexes a payload field using the manifest-provided variant layout.
        let field_ptr = unsafe {
            codegen_context.builder.build_in_bounds_gep(
                payload_struct_ptr,
                &[
                    context.i32_type().const_zero(),
                    context.i32_type().const_int(converted_index, false),
                ],
                "sum.drop.field.ptr",
            )?
        };
        let field_value = codegen_context
            .builder
            .build_load(field_ptr, "sum.drop.field.load")?
            .into_pointer_value();
        let drop_child_fn =
            declare_or_get_drop_child(codegen_context, field_type == &CoreType::String);
        let child_ptr = codegen_context.builder.build_pointer_cast(
            field_value,
            i8_ptr_type,
            "sum.drop.child.cast",
        )?;
        let _: inkwell::values::CallSiteValue = codegen_context.builder.build_call(
            drop_child_fn,
            &[
                child_ptr.into(),
                stack.into(),
                stack_top.into(),
                stack_cap.into(),
            ],
            "sum.drop.child.call",
        )?;
    }
    let _: inkwell::values::InstructionValue = codegen_context.builder.build_return(None)?;
    if let Some(block) = current_block {
        codegen_context.builder.position_at_end(block);
    }
    Ok(function
        .as_global_value()
        .as_pointer_value()
        .const_cast(i8_ptr_type))
}

/// Copy one tagged-union stack value into a pointer-backed nominal payload.
fn store_sum_variant_as_nominal_payload<'context>(
    codegen_context: &CodegenContext<'context>,
    env: &mut CodegenEnv<'context>,
    tagged_type: inkwell::types::StructType<'context>,
    alloca: inkwell::values::PointerValue<'context>,
    drop_children_fn: Option<PointerValue<'context>>,
    reuse_slot: Option<PointerValue<'context>>,
) -> Result<BasicValueEnum<'context>, CodegenError> {
    let payload_size = tagged_type.size_of().ok_or_else(|| {
        CodegenError::new(String::from(
            "could not compute payload size for sum constructor nominal payload",
        ))
    })?;
    let emitter = RcEmitter::new(&codegen_context.builder, &codegen_context.module);
    let old = reuse_slot
        .map(|slot| crate::codegen::reuse::take_eligible_slot(codegen_context, slot, false))
        .transpose()?;
    let payload_ptr = emitter.emit_alloc_reusing(payload_size, drop_children_fn, old)?;
    let typed_ptr = codegen_context.builder.build_pointer_cast(
        payload_ptr,
        tagged_type.ptr_type(AddressSpace::default()),
        &env.next_name("sum.payload.cast"),
    )?;
    let loaded = codegen_context
        .builder
        .build_load(alloca, &env.next_name("sum.copy.value"))?;
    let _store_payload = codegen_context.builder.build_store(typed_ptr, loaded)?;
    Ok(payload_ptr.as_basic_value_enum())
}
