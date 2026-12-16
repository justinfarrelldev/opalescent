extern crate alloc;

use crate::codegen::error::CodegenError;
use inkwell::AddressSpace;
use inkwell::builder::Builder;
use inkwell::module::{Linkage, Module};
use inkwell::values::{BasicMetadataValueEnum, BasicValueEnum, IntValue, PointerValue};

/// Emits RC runtime calls for strong and weak reference operations.
///
/// Memory model notes:
/// - Strong references use `opal_rc_*` and track payload liveness.
/// - Weak references use `opal_weak_*` and point at the RC header.
/// - `opal_weak_upgrade` returns payload `i8*` when alive, otherwise null.
pub struct RcEmitter<'builder, 'context> {
    /// LLVM instruction builder for emitting IR.
    builder: &'builder Builder<'context>,
    /// LLVM module for function declarations.
    module: &'builder Module<'context>,
}

impl<'builder, 'context> RcEmitter<'builder, 'context> {
    /// Creates a new RC emitter.
    #[must_use]
    pub const fn new(
        builder: &'builder Builder<'context>,
        module: &'builder Module<'context>,
    ) -> Self {
        Self { builder, module }
    }

    /// Emits an RC increment call.
    pub fn emit_inc(&self, ptr_value: PointerValue<'context>) -> Result<(), CodegenError> {
        let function = self.declare_or_get("opal_rc_inc");
        let casted = self.cast_to_i8_ptr(ptr_value, "rc.inc.cast")?;
        let args: [BasicMetadataValueEnum<'context>; 1] = [casted.into()];
        let _call = self.builder.build_call(function, &args, "rc.inc")?;
        Ok(())
    }

    /// Emits an RC decrement call.
    pub fn emit_dec(&self, ptr_value: PointerValue<'context>) -> Result<(), CodegenError> {
        let function = self.declare_or_get("opal_rc_dec");
        let casted = self.cast_to_i8_ptr(ptr_value, "rc.dec.cast")?;
        let args: [BasicMetadataValueEnum<'context>; 1] = [casted.into()];
        let _call = self.builder.build_call(function, &args, "rc.dec")?;
        Ok(())
    }

    /// Emits an RC iterative drop call.
    pub fn emit_drop(&self, ptr_value: PointerValue<'context>) -> Result<(), CodegenError> {
        let function = self.declare_or_get("opal_rc_drop_iterative");
        let casted = self.cast_to_i8_ptr(ptr_value, "rc.drop.cast")?;
        let args: [BasicMetadataValueEnum<'context>; 1] = [casted.into()];
        let _call = self.builder.build_call(function, &args, "rc.drop")?;
        Ok(())
    }

    /// Emits a strong-uniqueness predicate call.
    pub fn emit_is_unique(
        &self,
        ptr_value: PointerValue<'context>,
    ) -> Result<IntValue<'context>, CodegenError> {
        self.emit_ownership_predicate(ptr_value, "opal_rc_is_unique")
    }

    /// Emits a reuse-eligibility predicate call.
    pub fn emit_is_reuse_eligible(
        &self,
        ptr_value: PointerValue<'context>,
    ) -> Result<IntValue<'context>, CodegenError> {
        self.emit_ownership_predicate(ptr_value, "opal_rc_is_reuse_eligible")
    }

    /// Call a single-pointer C ownership predicate, shared by the reuse lowerings.
    pub(crate) fn emit_ownership_predicate(
        &self,
        value: PointerValue<'context>,
        symbol: &str,
    ) -> Result<IntValue<'context>, CodegenError> {
        let function = self.declare_or_get_boolean_predicate(symbol);
        let value = self.cast_to_i8_ptr(value, "rc.predicate.cast")?;
        let call = self
            .builder
            .build_call(function, &[value.into()], "rc.predicate")?;
        call.try_as_basic_value()
            .basic()
            .map(BasicValueEnum::into_int_value)
            .ok_or_else(|| CodegenError::new(alloc::format!("{symbol} returned no value")))
    }

    /// Create a weak reference from a strong RC payload pointer.
    pub fn emit_weak_alloc(
        &self,
        strong_ptr: PointerValue<'context>,
    ) -> Result<PointerValue<'context>, CodegenError> {
        self.emit_weak_alloc_call(strong_ptr, "opal_weak_alloc")
    }

    /// Observe a managed string or a process-lifetime literal.
    pub fn emit_weak_alloc_string(
        &self,
        string_ptr: PointerValue<'context>,
    ) -> Result<PointerValue<'context>, CodegenError> {
        self.emit_weak_alloc_call(string_ptr, "opal_weak_alloc_string")
    }

    /// Both weak allocators return an owned weak handle.
    fn emit_weak_alloc_call(
        &self,
        strong_ptr: PointerValue<'context>,
        symbol: &str,
    ) -> Result<PointerValue<'context>, CodegenError> {
        let function = self.declare_or_get_weak_alloc(symbol);
        let casted = self.cast_to_i8_ptr(strong_ptr, "weak.alloc.cast")?;
        let args: [BasicMetadataValueEnum<'context>; 1] = [casted.into()];
        let call_site = self.builder.build_call(function, &args, "weak.alloc")?;
        let returned = call_site.try_as_basic_value().basic().ok_or_else(|| {
            CodegenError::new(alloc::string::String::from(
                "opal_weak_alloc returned no value",
            ))
        })?;
        Ok(returned.into_pointer_value())
    }

    /// Attempt to upgrade a weak reference to a strong payload pointer.
    pub fn emit_weak_upgrade(
        &self,
        weak_ptr: PointerValue<'context>,
    ) -> Result<PointerValue<'context>, CodegenError> {
        self.weak_result(weak_ptr, "opal_weak_upgrade")
    }

    /// Upgrade a weak string to one owned share, materializing module text
    /// before releasing its last pin when necessary.
    pub(super) fn upgrade_owned_string(
        &self,
        weak_ptr: PointerValue<'context>,
    ) -> Result<PointerValue<'context>, CodegenError> {
        self.weak_result(weak_ptr, "opal_weak_upgrade_string")
    }

    /// Both upgrade paths accept an opaque weak handle and return null on expiry.
    fn weak_result(
        &self,
        weak_ptr: PointerValue<'context>,
        symbol: &str,
    ) -> Result<PointerValue<'context>, CodegenError> {
        let function = self.declare_or_get_weak_upgrade(symbol);
        let casted = self.cast_to_i8_ptr(weak_ptr, "weak.upgrade.cast")?;
        let args: [BasicMetadataValueEnum<'context>; 1] = [casted.into()];
        let call_site = self.builder.build_call(function, &args, "weak.upgrade")?;
        let returned = call_site.try_as_basic_value().basic().ok_or_else(|| {
            CodegenError::new(alloc::string::String::from(
                "opal_weak_upgrade returned no value",
            ))
        })?;
        Ok(returned.into_pointer_value())
    }

    /// Decrement and release a weak reference handle.
    pub fn emit_weak_dec(&self, weak_ptr: PointerValue<'context>) -> Result<(), CodegenError> {
        let function = self.declare_or_get_weak_dec();
        let casted = self.cast_to_i8_ptr(weak_ptr, "weak.dec.cast")?;
        let args: [BasicMetadataValueEnum<'context>; 1] = [casted.into()];
        let _call = self.builder.build_call(function, &args, "weak.dec")?;
        Ok(())
    }

    /// Allocate an RC-tracked payload via runtime `opal_rc_alloc`.
    ///
    /// `drop_fn_ptr` is passed as an opaque pointer argument (`i8*`), matching
    /// runtime C ABI expectations for function pointers.
    pub fn emit_alloc(
        &self,
        payload_size: IntValue<'context>,
        drop_fn_ptr: Option<PointerValue<'context>>,
    ) -> Result<PointerValue<'context>, CodegenError> {
        self.emit_alloc_reusing(payload_size, drop_fn_ptr, None)
    }

    /// Replace the dead owner when available, using the ordinary allocation fallback otherwise.
    pub fn emit_alloc_reusing(
        &self,
        payload_size: IntValue<'context>,
        drop_fn_ptr: Option<PointerValue<'context>>,
        previous: Option<PointerValue<'context>>,
    ) -> Result<PointerValue<'context>, CodegenError> {
        let i8_ptr = self
            .module
            .get_context()
            .i8_type()
            .ptr_type(AddressSpace::default());
        let drop_ptr = drop_fn_ptr.unwrap_or_else(|| i8_ptr.const_null());
        let call_site = if let Some(old) = previous {
            let alloc = self.declare_or_get_alloc(true);
            let previous_payload = self.cast_to_i8_ptr(old, "rc.reuse.cast")?;
            self.builder.build_call(
                alloc,
                &[
                    previous_payload.into(),
                    payload_size.into(),
                    drop_ptr.into(),
                ],
                "rc.reuse",
            )?
        } else {
            let alloc = self.declare_or_get_alloc(false);
            self.builder
                .build_call(alloc, &[payload_size.into(), drop_ptr.into()], "rc.alloc")?
        };
        let returned = call_site.try_as_basic_value().basic().ok_or_else(|| {
            CodegenError::new(alloc::string::String::from(
                "opal_rc_alloc returned no value",
            ))
        })?;
        let payload = returned.into_pointer_value();
        self.require_allocation(payload)?;
        if drop_fn_ptr.is_some() {
            self.mark_visitor(payload)?;
        }
        Ok(payload)
    }

    /// Compare exact allocation extents when multiple owners could donate.
    pub(crate) fn donor_extent(
        &self,
        payload: PointerValue<'context>,
        string: bool,
    ) -> Result<IntValue<'context>, CodegenError> {
        let symbol = if string {
            "opal_string_capacity"
        } else {
            "opal_array_cap"
        };
        let pointer = self.cast_to_i8_ptr(payload, "reuse.payload")?;
        let function = self.module.get_function(symbol).unwrap_or_else(|| {
            let ty = self
                .module
                .get_context()
                .i64_type()
                .fn_type(&[pointer.get_type().into()], false);
            self.module.add_function(symbol, ty, None)
        });
        self.builder
            .build_call(function, &[pointer.into()], "reuse.extent")?
            .try_as_basic_value()
            .basic()
            .map(BasicValueEnum::into_int_value)
            .ok_or_else(|| CodegenError::new("missing reuse extent"))
    }

    /// Only generated child enumerators are safe for a non-destructive walk.
    pub(crate) fn mark_visitor(&self, payload: PointerValue<'context>) -> Result<(), CodegenError> {
        let mark = self.declare_or_get("opal_rc_mark_visitor");
        let pointer = self.cast_to_i8_ptr(payload, "visitor.payload")?;
        let _call = self.builder.build_call(mark, &[pointer.into()], "")?;
        Ok(())
    }

    /// Infallible language operations must not observe a null allocation.
    pub(crate) fn require_allocation(
        &self,
        ptr: PointerValue<'context>,
    ) -> Result<(), CodegenError> {
        let guard = self.declare_or_get("opal_require_allocation");
        let _call = self
            .builder
            .build_call(guard, &[ptr.into()], "allocation.checked")?;
        Ok(())
    }

    /// Cast a pointer value to `i8*` for C ABI compatibility.
    fn cast_to_i8_ptr(
        &self,
        ptr_value: PointerValue<'context>,
        name: &str,
    ) -> Result<PointerValue<'context>, CodegenError> {
        let i8_ptr = self
            .module
            .get_context()
            .i8_type()
            .ptr_type(AddressSpace::default());
        self.builder
            .build_pointer_cast(ptr_value, i8_ptr, name)
            .map_err(CodegenError::from)
    }

    /// Declare or get an existing RC function by name.
    fn declare_or_get(&self, name: &str) -> inkwell::values::FunctionValue<'context> {
        if let Some(existing) = self.module.get_function(name) {
            return existing;
        }

        let ctx = self.module.get_context();
        let i8_ptr = ctx.i8_type().ptr_type(AddressSpace::default());
        let fn_type = ctx.void_type().fn_type(&[i8_ptr.into()], false);
        self.module
            .add_function(name, fn_type, Some(Linkage::External))
    }

    /// Declare or get the `opal_rc_alloc` function.
    fn declare_or_get_alloc(&self, reuse: bool) -> inkwell::values::FunctionValue<'context> {
        let symbol = if reuse {
            "opal_rc_alloc_reusing"
        } else {
            "opal_rc_alloc"
        };
        if let Some(existing) = self.module.get_function(symbol) {
            return existing;
        }

        let ctx = self.module.get_context();
        let i8_ptr = ctx.i8_type().ptr_type(AddressSpace::default());
        let i64_type = ctx.i64_type();
        let fn_type = if reuse {
            i8_ptr.fn_type(&[i8_ptr.into(), i64_type.into(), i8_ptr.into()], false)
        } else {
            i8_ptr.fn_type(&[i64_type.into(), i8_ptr.into()], false)
        };
        self.module
            .add_function(symbol, fn_type, Some(Linkage::External))
    }

    /// Declare or get an `int`-returning RC predicate function.
    fn declare_or_get_boolean_predicate(
        &self,
        name: &str,
    ) -> inkwell::values::FunctionValue<'context> {
        if let Some(existing) = self.module.get_function(name) {
            return existing;
        }

        let ctx = self.module.get_context();
        let i8_ptr = ctx.i8_type().ptr_type(AddressSpace::default());
        let fn_type = ctx.i32_type().fn_type(&[i8_ptr.into()], false);
        self.module
            .add_function(name, fn_type, Some(Linkage::External))
    }

    /// Declare or get the `opal_weak_alloc` function.
    fn declare_or_get_weak_alloc(&self, symbol: &str) -> inkwell::values::FunctionValue<'context> {
        if let Some(existing) = self.module.get_function(symbol) {
            return existing;
        }

        let ctx = self.module.get_context();
        let i8_ptr = ctx.i8_type().ptr_type(AddressSpace::default());
        let fn_type = i8_ptr.fn_type(&[i8_ptr.into()], false);
        self.module
            .add_function(symbol, fn_type, Some(Linkage::External))
    }

    /// Declare or get the `opal_weak_upgrade` function.
    fn declare_or_get_weak_upgrade(
        &self,
        symbol: &str,
    ) -> inkwell::values::FunctionValue<'context> {
        if let Some(existing) = self.module.get_function(symbol) {
            return existing;
        }

        let ctx = self.module.get_context();
        let i8_ptr = ctx.i8_type().ptr_type(AddressSpace::default());
        let fn_type = i8_ptr.fn_type(&[i8_ptr.into()], false);
        self.module
            .add_function(symbol, fn_type, Some(Linkage::External))
    }

    /// Declare or get the `opal_weak_dec` function.
    fn declare_or_get_weak_dec(&self) -> inkwell::values::FunctionValue<'context> {
        if let Some(existing) = self.module.get_function("opal_weak_dec") {
            return existing;
        }

        let ctx = self.module.get_context();
        let i8_ptr = ctx.i8_type().ptr_type(AddressSpace::default());
        let fn_type = ctx.void_type().fn_type(&[i8_ptr.into()], false);
        self.module
            .add_function("opal_weak_dec", fn_type, Some(Linkage::External))
    }
}
