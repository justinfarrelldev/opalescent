//! Checked packet layouts for lexical file borrows. These private identities
//! cannot be named by a source record or passed as transferable parameters.
use super::{CoreType, nominal, promise};

/// A descriptor closed after every scoped operation has joined.
pub const READER: &str = "$FileReader";
/// The only owner of a sequential file write cursor.
pub const WRITER: &str = "$FileWriter";

/// Recover the checked receiver identity, never a method spelling alone.
pub fn identity(ty: &CoreType) -> Option<&str> {
    match ty {
        CoreType::Generic { name, type_args }
            if type_args.is_empty() && matches!(name.as_str(), READER | WRITER) =>
        {
            Some(name)
        }
        _ => None,
    }
}

/// Expected input, if any, followed by the cold operation type. The worker
/// translates system errors through the same table as whole-file I/O.
pub fn method(owner: &str, member: &str) -> Option<(Option<CoreType>, CoreType)> {
    let (input, result, family) = match (owner, member) {
        (READER, "read_text") => (None, CoreType::String, "FilesystemTextReadErrors"),
        (WRITER, "write_text" | "write_bytes") => {
            let value = if member == "write_text" {
                CoreType::String
            } else {
                nominal("Bytes")
            };
            (Some(value), CoreType::Unit, "FilesystemOverwriteErrors")
        }
        _ => return None,
    };
    let errors = crate::type_system::error_families::stdlib_error_family(family)
        .expect("registered file errors");
    Some((
        input,
        promise(
            result,
            errors.members.iter().map(|error| nominal(error)).collect(),
            false,
        ),
    ))
}
