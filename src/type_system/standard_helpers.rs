//! Shared language signatures for explicitly imported `standard` helpers.

extern crate alloc;
use crate::type_system::{symbol_table::SymbolType, types::CoreType};
use alloc::{string::String, vec::Vec};

/// Each row describes a non-generic function with one result.
pub struct Helper {
    /// Public import name, distinct from the native entry point.
    pub name: &'static str,
    /// Parameters in source order.
    pub inputs: &'static [CoreType],
    /// Success type, before any ABI conversion.
    pub result: CoreType,
    /// Exact error leaves, empty for infallible calls.
    pub errors: &'static [&'static str],
}

/// Look up a canonical import name, never a local alias.
pub fn lookup(name: &str) -> Option<&'static Helper> {
    HELPERS.iter().find(|item| item.name == name)
}

/// Native symbols are prefixed to avoid collisions with unimported local names.
pub fn lookup_native(name: &str) -> Option<&'static Helper> {
    name.strip_prefix("opal_std_").and_then(lookup)
}

/// Build the resolver entries without installing implicit global builtins.
pub fn symbols() -> impl Iterator<Item = (String, CoreType, SymbolType)> {
    HELPERS.iter().map(|item| {
        let signature = CoreType::Function {
            generic_params: Vec::new(),
            parameters: item.inputs.to_vec(),
            return_types: vec![item.result.clone()],
            error_types: item
                .errors
                .iter()
                .map(|name| CoreType::Generic {
                    name: String::from(*name),
                    type_args: Vec::new(),
                })
                .collect(),
        };
        (String::from(item.name), signature, SymbolType::Function)
    })
}

/// Declare the common infallible case without duplicating error boilerplate.
const fn query(name: &'static str, inputs: &'static [CoreType], result: CoreType) -> Helper {
    Helper {
        name,
        inputs,
        result,
        errors: &[],
    }
}

use CoreType::{Boolean, Int64, String as Text};

/// Runtime and type-checker contract for the standard helper family.
static HELPERS: &[Helper] = &[
    query("string_starts_with", &[Text, Text], Boolean),
    query("string_ends_with", &[Text, Text], Boolean),
    query("string_contains", &[Text, Text], Boolean),
    query("string_count", &[Text, Text], Int64),
    query("string_find_last_index_or", &[Text, Text, Int64], Int64),
    query("string_is_ascii", &[Text], Boolean),
    query("string_is_ascii_letter", &[Text], Boolean),
    query("string_is_ascii_digit", &[Text], Boolean),
    query("string_is_ascii_digits", &[Text], Boolean),
    query("string_equals_ignoring_ascii_case", &[Text, Text], Boolean),
];
