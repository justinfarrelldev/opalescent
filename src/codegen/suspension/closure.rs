//! Async function values use an RC payload `{ factory_thunk, captures... }`.
//! No lexical address survives the defining scope. The thunk borrows the
//! payload for the duration of construction only: the generated cold factory
//! acquires its own shares before the indirect call returns. Even an empty
//! environment has a drop callback, so the RC allocation pins its module.
use super::{CodegenContext, CodegenEnv, CodegenError, index};
use crate::codegen::{adts, binding_store, rc_emitter::RcEmitter, types::core_type_to_llvm};
use crate::type_system::{async_types, types::CoreType};
use inkwell::{
    AddressSpace,
    module::Linkage,
    types::{BasicType, FunctionType, StructType},
    values::{BasicMetadataValueEnum, BasicValueEnum, FunctionValue, PointerValue},
};

/// Supply the environment as a final hidden argument. Keep the original
/// result ABI (native test outcome or plain application task) unchanged.
pub(in crate::codegen) fn signature<'ctx>(
    cg: &CodegenContext<'ctx>,
    factory: FunctionType<'ctx>,
    arity: usize,
) -> Result<FunctionType<'ctx>, CodegenError> {
    let mut params = factory.get_param_types();
    if params.len() < arity {
        return Err(CodegenError::new("invalid lifted callback arity"));
    }
    params.truncate(arity);
    params.push(
        cg.context
            .i8_type()
            .ptr_type(AddressSpace::default())
            .into(),
    );
    Ok(factory
        .get_return_type()
        .ok_or_else(|| CodegenError::new("async factory has no task result"))?
        .fn_type(&params, false))
}

/// Read the provider's executable address, not the heap receiver address.
pub(in crate::codegen) fn code<'ctx>(
    cg: &CodegenContext<'ctx>,
    receiver: PointerValue<'ctx>,
) -> Result<PointerValue<'ctx>, CodegenError> {
    let address = cg.builder.build_pointer_cast(
        receiver,
        receiver.get_type().ptr_type(AddressSpace::default()),
        "closure.entry",
    )?;
    Ok(cg
        .builder
        .build_load(address, "closure.code")?
        .into_pointer_value())
}

/// Adapt an opaque receiver argument to the lifted factory's typed captures.
fn thunk<'ctx>(
    cg: &CodegenContext<'ctx>,
    target: FunctionValue<'ctx>,
    layout: StructType<'ctx>,
    captures: usize,
) -> Result<FunctionValue<'ctx>, CodegenError> {
    let arity = target
        .get_type()
        .get_param_types()
        .len()
        .checked_sub(captures)
        .ok_or_else(|| CodegenError::new("invalid async capture prefix"))?;
    let ty = signature(cg, target.get_type(), arity)?;
    let wrapper = cg
        .module
        .add_function("__opal.closure.invoke", ty, Some(Linkage::Internal));
    let b = cg.context.create_builder();
    b.position_at_end(cg.context.append_basic_block(wrapper, "entry"));
    let receiver = wrapper
        .get_last_param()
        .ok_or_else(|| CodegenError::new("missing closure receiver"))?
        .into_pointer_value();
    let data = b.build_pointer_cast(
        receiver,
        layout.ptr_type(AddressSpace::default()),
        "environment",
    )?;
    let mut args: Vec<BasicMetadataValueEnum<'ctx>> = wrapper
        .get_param_iter()
        .take(arity)
        .map(Into::into)
        .collect();
    for i in 1..=captures {
        let slot = b.build_struct_gep(data, index(i)?, "capture.slot")?;
        args.push(b.build_load(slot, "capture")?.into());
    }
    let result = b
        .build_call(target, &args, "factory.result")?
        .try_as_basic_value()
        .basic()
        .ok_or_else(|| CodegenError::new("missing lifted async result"))?;
    b.build_return(Some(&result))?;
    Ok(wrapper)
}

/// Build one independently owned callback with a typed child-drop visitor.
pub(in crate::codegen) fn create<'ctx>(
    cg: &CodegenContext<'ctx>,
    env: &CodegenEnv<'ctx>,
    factory: FunctionValue<'ctx>,
    names: &[String],
) -> Result<BasicValueEnum<'ctx>, CodegenError> {
    let raw = cg.context.i8_type().ptr_type(AddressSpace::default());
    // A private opaque code pointer is never an RC child. Only data fields
    // participate in the ordinary iterative Perceus drop worklist.
    let mut fields = vec![(
        "code".to_owned(),
        CoreType::Generic {
            name: "$code".to_owned(),
            type_args: Vec::new(),
        },
    )];
    for name in names {
        let binding = env
            .variables
            .get(name)
            .ok_or_else(|| CodegenError::new("missing async capture"))?;
        if binding.is_mutable || async_types::outcome(&binding.core_type).is_some() {
            return Err(CodegenError::new(
                "async closure cannot capture mutable or linear storage",
            ));
        }
        fields.push((name.clone(), binding.core_type.clone()));
    }
    // Trailing provider owners are not lifted arguments. The thunk loads
    // only the original prefix; the generated drop visitor sees both.
    let capture_end = fields.len();
    let mut providers = Vec::new();
    for &(ref name, ref ty) in fields.iter().skip(1) {
        if matches!(*ty, CoreType::Function { .. }) && !async_types::is_async_callable(ty) {
            providers.push(name.clone());
        }
    }
    for name in providers {
        fields.push((
            name,
            CoreType::Generic {
                name: "$provider".to_owned(),
                type_args: Vec::new(),
            },
        ));
    }
    let types = fields
        .iter()
        .map(|field| core_type_to_llvm(cg.context, &field.1))
        .collect::<Vec<_>>();
    let layout = cg.context.struct_type(&types, false);
    let entry = thunk(cg, factory, layout, names.len())?;
    let identity = CoreType::Generic {
        name: format!("$closure.{}", entry.get_name().to_string_lossy()),
        type_args: Vec::new(),
    };
    let drop = adts::declare_or_get_nominal_drop_children_fn(cg, &identity, &fields)?;
    let size = layout
        .size_of()
        .ok_or_else(|| CodegenError::new("unsized async closure"))?;
    let rc = RcEmitter::new(&cg.builder, &cg.module);
    let payload = rc.emit_alloc(
        size,
        Some(drop.as_global_value().as_pointer_value().const_cast(raw)),
    )?;
    let data = cg.builder.build_pointer_cast(
        payload,
        layout.ptr_type(AddressSpace::default()),
        "closure.payload",
    )?;
    let head = cg.builder.build_struct_gep(data, 0, "closure.thunk")?;
    cg.builder.build_store(
        head,
        entry.as_global_value().as_pointer_value().const_cast(raw),
    )?;
    for (i, &(ref name, ref ty)) in fields.iter().enumerate().skip(1) {
        let value = cg
            .builder
            .build_load(env.variables[name].alloca, "closure.capture")?;
        let adapter = if i >= capture_end {
            Some("opal_rc_capture_provider")
        } else if *ty == CoreType::String {
            Some("opal_string_capture")
        } else if async_types::channels::message(ty, "send").is_some() {
            Some("opal_std_channel_capture_sender")
        } else {
            None
        };
        let value = if let Some(symbol) = adapter {
            let capture = super::declare(&cg.module, symbol, raw.fn_type(&[raw.into()], false));
            cg.builder
                .build_call(capture, &[value.into()], "capture.owned")?
                .try_as_basic_value()
                .basic()
                .ok_or_else(|| CodegenError::new("missing owned closure capture"))?
        } else {
            binding_store::retain_new_binding_value_if_needed(cg, ty, value)?;
            value
        };
        let slot = cg
            .builder
            .build_struct_gep(data, index(i)?, "closure.field")?;
        cg.builder.build_store(slot, value)?;
    }
    Ok(payload.into())
}
