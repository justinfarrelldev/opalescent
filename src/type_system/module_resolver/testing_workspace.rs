//! Explicit test-only workspaces reuse ordinary filesystem values and errors.
use crate::ast::BorrowKind;
use crate::type_system::module_resolver::{ModuleAvailability, ModuleInterface, ModuleResolver};
use crate::type_system::{
    symbol_table::{SymbolType, Visibility},
    types::CoreType,
};

#[path = "testing_terminal.rs"]
mod terminal;

/// Register the minimal public temporary-directory contract used by native suites.
pub(super) fn register(resolver: &mut ModuleResolver) {
    let mut interface = ModuleInterface::with_availability(
        "standard.testing".to_owned(),
        ModuleAvailability::TestOnly,
    );
    let directory = named("TemporaryDirectory");
    interface
        .register_symbol(ModuleResolver::module_symbol(
            "TemporaryDirectory".to_owned(),
            SymbolType::Type,
            directory.clone(),
            Visibility::Public,
        ))
        .expect("unique testing type");
    register_specs(&mut interface, directory);
    register_http_scripts(&mut interface);
    register_attachments(&mut interface);
    terminal::register(&mut interface);
    resolver.register_module_interface(interface);
}

/// A named test capability always has explicit parameter ownership modes.
fn register_specs(interface: &mut ModuleInterface, directory: CoreType) {
    let specs = [
        (
            "scripted_peer",
            vec![
                CoreType::String,
                named("Bytes"),
                CoreType::Int64,
                CoreType::Boolean,
            ],
            CoreType::Unit,
            vec![],
            vec![BorrowKind::Owned; 4],
        ),
        (
            "captured_frames",
            vec![CoreType::String],
            named("Bytes"),
            vec![named("AllocationFailureError")],
            vec![BorrowKind::Owned],
        ),
        (
            "script_connect",
            vec![CoreType::String, named("Bytes")],
            CoreType::Unit,
            vec![],
            vec![BorrowKind::Owned; 2],
        ),
        (
            "connection_attempts",
            vec![CoreType::String],
            CoreType::Int64,
            vec![],
            vec![BorrowKind::Owned],
        ),
        (
            "pending_connections",
            vec![],
            CoreType::Int64,
            vec![],
            vec![],
        ),
        (
            "script_storage",
            vec![named("FilesystemPath"), CoreType::String],
            CoreType::Unit,
            vec![named("InvalidStorageScriptError")],
            vec![BorrowKind::Owned, BorrowKind::Owned],
        ),
        (
            "attempt_file",
            vec![CoreType::String],
            CoreType::String,
            vec![named("InvalidPathError")],
            vec![BorrowKind::Owned],
        ),
        (
            "temporary_directory_create",
            vec![],
            directory.clone(),
            vec![named("CreateFailureError"), named("AllocationFailureError")],
            vec![],
        ),
        (
            "temporary_directory_file",
            vec![directory.clone(), CoreType::String],
            CoreType::String,
            vec![],
            vec![BorrowKind::Ref, BorrowKind::Owned],
        ),
        (
            "temporary_directory_remove",
            vec![directory],
            CoreType::Unit,
            vec![
                named("DeleteFailureError"),
                named("PermissionDeniedError"),
                named("InvalidPathError"),
                named("DirectoryNotFoundError"),
                named("IsNotADirectoryError"),
                named("DirectoryNotEmptyError"),
            ],
            vec![BorrowKind::MutableRef],
        ),
    ];
    for (name, parameters, result, error_types, borrows) in specs {
        register_function(interface, name, parameters, result, error_types, borrows);
    }
}

/// Script declarations record configuration failures for attempt verification.
fn register_http_scripts(interface: &mut ModuleInterface) {
    let specs = [
        (
            "script_http_get",
            vec![
                CoreType::String,
                CoreType::Int32,
                CoreType::String,
                CoreType::Int32,
            ],
            CoreType::Unit,
        ),
        (
            "script_http_failure",
            vec![CoreType::String, CoreType::Int32],
            CoreType::Unit,
        ),
        (
            "script_http_response",
            vec![
                CoreType::String,
                CoreType::String,
                named("Bytes"),
                CoreType::Int32,
                named("Bytes"),
                named("Bytes"),
                CoreType::Int32,
            ],
            CoreType::Unit,
        ),
        (
            "script_http_disconnect",
            vec![
                CoreType::String,
                CoreType::String,
                named("Bytes"),
                CoreType::Int32,
            ],
            CoreType::Unit,
        ),
        (
            "expect_http_denied",
            vec![CoreType::String, CoreType::String],
            CoreType::Unit,
        ),
        (
            "http_headers_equal",
            vec![
                named(crate::type_system::async_types::HTTP_HEADERS),
                named("Bytes"),
            ],
            CoreType::Boolean,
        ),
        ("http_attempts", vec![], CoreType::Int64),
        ("pending_http_requests", vec![], CoreType::Int64),
    ];
    for (name, parameters, result) in specs {
        let borrows = vec![BorrowKind::Owned; parameters.len()];
        register_function(interface, name, parameters, result, vec![], borrows);
    }
}

/// Keep signatures and borrow modes in the same module interface.
fn register_function(
    interface: &mut ModuleInterface,
    name: &str,
    parameters: Vec<CoreType>,
    result: CoreType,
    error_types: Vec<CoreType>,
    borrows: Vec<BorrowKind>,
) {
    interface
        .register_symbol(ModuleResolver::module_symbol(
            name.to_owned(),
            SymbolType::Function,
            CoreType::Function {
                generic_params: vec![],
                parameters,
                return_types: vec![result],
                error_types,
            },
            Visibility::Public,
        ))
        .expect("unique testing function");
    interface.register_function_borrow_kinds(name.to_owned(), borrows);
}

/// Attachments require a mutable context borrow, not a stored test handle.
fn register_attachments(interface: &mut ModuleInterface) {
    interface
        .register_symbol(ModuleResolver::module_symbol(
            "attach_text".to_owned(),
            SymbolType::Function,
            CoreType::Function {
                generic_params: vec![],
                parameters: vec![
                    named("__opal_testing::TestContext"),
                    CoreType::String,
                    CoreType::String,
                ],
                return_types: vec![CoreType::Unit],
                error_types: vec![],
            },
            Visibility::Public,
        ))
        .expect("unique context attachment API");
    interface.register_function_borrow_kinds(
        "attach_text".to_owned(),
        vec![BorrowKind::MutableRef, BorrowKind::Owned, BorrowKind::Owned],
    );
}

/// Built-in nominal identities are shared with the native runtime ABI.
fn named(name: &str) -> CoreType {
    CoreType::Generic {
        name: name.to_owned(),
        type_args: vec![],
    }
}
