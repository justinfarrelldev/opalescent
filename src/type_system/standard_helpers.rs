//! Shared language signatures for explicitly imported `standard` helpers.

extern crate alloc;
use crate::type_system::{
    error_families::stdlib_error_core_type, symbol_table::SymbolType, types::CoreType,
};
use alloc::{boxed::Box, string::String, vec::Vec};

/// Closed set of types supported by these native declarations.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// One C boolean, including when used as a callback.
    Boolean,
    /// Scalar offset or count.
    Int64,
    /// Managed UTF-8 text.
    Text,
    /// Managed array of owned strings.
    Strings,
    /// Unsigned byte value, distinct from the boolean ABI.
    Byte,
    /// Opaque managed byte buffer.
    Bytes,
    /// Filesystem path passed using its string representation.
    Path,
}
use Kind::{Boolean, Byte, Bytes, Int64, Path, Strings, Text};

impl Kind {
    /// Construct heap-backed type nodes only when needed by the compiler.
    pub fn core(self) -> CoreType {
        match self {
            Boolean => CoreType::Boolean,
            Int64 => CoreType::Int64,
            Text => CoreType::String,
            Strings => CoreType::Array(Box::new(CoreType::String)),
            Byte => CoreType::UInt8,
            Bytes | Path => CoreType::Generic {
                name: String::from(if self == Bytes {
                    "Bytes"
                } else {
                    "FilesystemPath"
                }),
                type_args: Vec::new(),
            },
        }
    }
}

/// Each row describes a non-generic function with one result.
pub struct Helper {
    /// Public import name, distinct from the native entry point.
    pub name: &'static str,
    /// Parameters in source order.
    pub inputs: &'static [Kind],
    /// Success type, before any ABI conversion.
    pub result: Kind,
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
            parameters: item.inputs.iter().copied().map(Kind::core).collect(),
            return_types: vec![item.result.core()],
            error_types: item
                .errors
                .iter()
                .map(|name| stdlib_error_core_type(name))
                .collect(),
        };
        (String::from(item.name), signature, SymbolType::Function)
    })
}

/// Compact table constructor. Empty error lists describe infallible calls.
const fn helper(
    name: &'static str,
    inputs: &'static [Kind],
    result: Kind,
    errors: &'static [&'static str],
) -> Helper {
    Helper {
        name,
        inputs,
        result,
        errors,
    }
}

/// Transformations which also accept empty inputs.
const ALLOC: &[&str] = &["AllocationFailureError"];
/// Validate input before interpreting the pattern.
const PATTERN: &[&str] = &[
    "StringEmptyInputError",
    "StringEmptySearchTextError",
    "AllocationFailureError",
];
/// Runtime and type-checker contract for the standard helper family.
static HELPERS: &[Helper] = &[
    helper("string_starts_with", &[Text, Text], Boolean, &[]),
    helper("string_ends_with", &[Text, Text], Boolean, &[]),
    helper("string_contains", &[Text, Text], Boolean, &[]),
    helper("string_count", &[Text, Text], Int64, &[]),
    helper(
        "string_find_last_index_or",
        &[Text, Text, Int64],
        Int64,
        &[],
    ),
    helper("string_is_ascii", &[Text], Boolean, &[]),
    helper("string_is_ascii_letter", &[Text], Boolean, &[]),
    helper("string_is_unicode_letter", &[Text], Boolean, &[]),
    helper("string_is_ascii_digit", &[Text], Boolean, &[]),
    helper("string_is_ascii_digits", &[Text], Boolean, &[]),
    helper(
        "string_equals_ignoring_ascii_case",
        &[Text, Text],
        Boolean,
        &[],
    ),
    helper("string_strip_prefix", &[Text, Text], Text, PATTERN),
    helper("string_strip_suffix", &[Text, Text], Text, PATTERN),
    helper("string_trim_leading_whitespace", &[Text], Text, ALLOC),
    helper("string_trim_trailing_whitespace", &[Text], Text, ALLOC),
    helper("string_to_ascii_lowercase", &[Text], Text, ALLOC),
    helper("string_to_ascii_uppercase", &[Text], Text, ALLOC),
    helper("locality_supported", &[], Boolean, &[]),
    helper(
        "approximate_locality",
        &[Boolean],
        Strings,
        &[
            "LocalityDeniedError",
            "LocalityUnsupportedError",
            "LocalityUnavailableError",
            "AllocationFailureError",
        ],
    ),
    helper("uri_encode_component", &[Text], Text, ALLOC),
    helper("bytes_encode_utf8", &[Text], Bytes, ALLOC),
    helper(
        "bytes_decode_utf8",
        &[Bytes],
        Text,
        &[
            "InvalidUtf8Error",
            "EmbeddedNulError",
            "AllocationFailureError",
        ],
    ),
    helper("string_split", &[Text, Text], Strings, PATTERN),
    helper(
        "string_split_whitespace",
        &[Text],
        Strings,
        &["StringEmptyInputError", "AllocationFailureError"],
    ),
    helper("string_replace_all", &[Text, Text, Text], Text, PATTERN),
    helper(
        "string_repeat",
        &[Text, Int64],
        Text,
        &[
            "StringEmptyInputError",
            "StringNegativeCountError",
            "AllocationFailureError",
        ],
    ),
    helper("string_array_contains", &[Strings, Text], Boolean, &[]),
    helper(
        "string_array_find_index_or",
        &[Strings, Text, Int64],
        Int64,
        &[],
    ),
    helper("bytes_contains", &[Bytes, Byte], Boolean, &[]),
    helper("bytes_find_index_or", &[Bytes, Byte, Int64], Int64, &[]),
    helper(
        "bytes_find_last_index_or",
        &[Bytes, Byte, Int64],
        Int64,
        &[],
    ),
    helper("bytes_equals", &[Bytes, Bytes], Boolean, &[]),
    helper("bytes_starts_with", &[Bytes, Bytes], Boolean, &[]),
    helper("bytes_ends_with", &[Bytes, Bytes], Boolean, &[]),
    helper(
        "bytes_at",
        &[Bytes, Int64],
        Byte,
        &["IndexOutOfBoundsError"],
    ),
    helper(
        "file_size_sync",
        &[Path],
        Int64,
        &[
            "FileNotFoundError",
            "PermissionDeniedError",
            "MetadataUnavailableError",
            "InvalidPathError",
        ],
    ),
];
