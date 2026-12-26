//! Canonical declaration layout queries shared by ordinary and native lowering.
use super::expressions::CodegenEnv;
use crate::type_system::types::CoreType;
extern crate alloc;
use super::{context::CodegenContext, error::CodegenError};
use alloc::collections::BTreeMap;
use inkwell::values::{BasicValueEnum, IntValue};

/// Read the declaration tag while the caller keeps the nominal payload live.
pub(super) fn variant_tag<'ctx>(
    cg: &CodegenContext<'ctx>,
    value: BasicValueEnum<'ctx>,
) -> Result<IntValue<'ctx>, CodegenError> {
    if value.is_struct_value() {
        return Ok(cg
            .builder
            .build_extract_value(value.into_struct_value(), 0, "variant.tag")?
            .into_int_value());
    }
    if !value.is_pointer_value() {
        return Err(CodegenError::new(
            "nominal variant has no tagged value representation",
        ));
    }
    let pointer = cg.builder.build_pointer_cast(
        value.into_pointer_value(),
        cg.context
            .i64_type()
            .ptr_type(inkwell::AddressSpace::default()),
        "variant.tag.pointer",
    )?;
    Ok(cg
        .builder
        .build_load(pointer, "variant.tag")?
        .into_int_value())
}

impl CodegenEnv<'_> {
    /// Ordinary expression reads transfer an operation or an endpoint owner.
    pub(super) fn moves_on_read(&self, ty: &CoreType) -> bool {
        crate::type_system::async_types::linear(ty) || self.endpoint_owner(ty)
    }

    /// Match the checker's move decision using canonical physical fields.
    pub(super) fn endpoint_owner(&self, ty: &CoreType) -> bool {
        crate::type_system::async_types::channels::owns_endpoint(ty, |name| {
            self.adt_field_layout(name)
                .map(|fields| fields.iter().map(|field| &field.1))
        })
    }

    /// A source annotation names the family of an error, not necessarily
    /// its representation. The guard ABI delivers a string, not a sum.
    pub(super) fn is_tagged_sum(&self, ty: &CoreType) -> bool {
        let CoreType::Generic { ref name, .. } = *ty else {
            return false;
        };
        let prefix = format!("{}.", self.adt_layout_key(name));
        self.adt_variant_discriminants
            .keys()
            .any(|key| key.starts_with(&prefix))
    }

    /// Resolve a local ADT owner or variant name to its canonical layout key.
    #[must_use]
    pub fn adt_layout_key<'name>(&'name self, owner: &'name str) -> &'name str {
        self.adt_layout_aliases
            .get(owner)
            .or_else(|| self.transitive_layouts.get(owner))
            .map_or(owner, String::as_str)
    }

    /// Look up ordered field layout metadata for a local or canonical ADT owner.
    #[must_use]
    pub fn adt_field_layout(&self, owner: &str) -> Option<&Vec<(String, CoreType)>> {
        let key = self.adt_layout_key(owner);
        if key == crate::type_system::async_types::HTTP_REQUEST {
            static REQUEST: std::sync::OnceLock<Vec<(String, CoreType)>> =
                std::sync::OnceLock::new();
            return Some(REQUEST.get_or_init(crate::type_system::async_types::request_fields));
        }
        if key == crate::type_system::async_types::HTTP_EXCHANGE {
            // Read-only prefix of OpalServerExchange. The remaining session
            // state is private, never reconstructed by a record update.
            static EXCHANGE: std::sync::OnceLock<Vec<(String, CoreType)>> =
                std::sync::OnceLock::new();
            return Some(EXCHANGE.get_or_init(|| {
                vec![
                    ("method".to_owned(), CoreType::String),
                    ("uri".to_owned(), CoreType::String),
                    (
                        "headers".to_owned(),
                        CoreType::Generic {
                            name: crate::type_system::async_types::HTTP_HEADERS.to_owned(),
                            type_args: Vec::new(),
                        },
                    ),
                ]
            }));
        }
        if key == crate::type_system::async_types::HTTP_RESPONSE {
            static FIELDS: std::sync::OnceLock<Vec<(String, CoreType)>> =
                std::sync::OnceLock::new();
            return Some(FIELDS.get_or_init(crate::type_system::async_types::response_fields));
        }
        self.adt_field_layouts
            .get(key)
            .or_else(|| self.adt_field_layouts.get(owner))
    }

    /// Look up field indices for a local or canonical ADT owner.
    #[must_use]
    pub fn adt_field_indices_for(&self, owner: &str) -> Option<&BTreeMap<String, u32>> {
        let key = self.adt_layout_key(owner);
        if key == crate::type_system::async_types::HTTP_REQUEST {
            static REQUEST: std::sync::OnceLock<BTreeMap<String, u32>> = std::sync::OnceLock::new();
            return Some(REQUEST.get_or_init(|| BTreeMap::from([("body".to_owned(), 0)])));
        }
        if key == crate::type_system::async_types::HTTP_EXCHANGE {
            static EXCHANGE: std::sync::OnceLock<BTreeMap<String, u32>> =
                std::sync::OnceLock::new();
            return Some(EXCHANGE.get_or_init(|| {
                BTreeMap::from([
                    ("method".to_owned(), 0),
                    ("uri".to_owned(), 1),
                    ("headers".to_owned(), 2),
                ])
            }));
        }
        if key == crate::type_system::async_types::HTTP_RESPONSE {
            static INDICES: std::sync::OnceLock<BTreeMap<String, u32>> = std::sync::OnceLock::new();
            return Some(INDICES.get_or_init(|| {
                (0_u32..)
                    .zip(crate::type_system::async_types::response_fields())
                    .map(|(index, (name, _))| (name, index))
                    .collect()
            }));
        }
        self.adt_field_indices
            .get(key)
            .or_else(|| self.adt_field_indices.get(owner))
    }

    /// Look up a sum variant discriminant for a local or canonical variant owner.
    #[must_use]
    pub fn adt_variant_discriminant(&self, owner: &str) -> Option<i64> {
        let key = self.adt_layout_key(owner);
        self.adt_variant_discriminants
            .get(key)
            .copied()
            .or_else(|| self.adt_variant_discriminants.get(owner).copied())
    }
}
