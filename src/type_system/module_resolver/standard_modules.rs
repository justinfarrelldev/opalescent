extern crate alloc;

use self::standard_symbols_numeric::standard_symbols_numeric_conversions;
use super::ModuleErrorSetDeclaration;
use super::ModuleInterface;
use super::ModuleResolver;
use super::standard_symbols_core_io_and_bytes::standard_symbols_core_io_and_bytes;
use super::standard_symbols_filesystem_operations::standard_symbols_filesystem_operations;
use super::standard_symbols_filesystem_types_and_errors::standard_symbols_filesystem_types_and_errors;
use super::standard_symbols_process::standard_symbols_process;
use super::terminal_proposal_modules::register_terminal_proposal_modules;
use super::terminal_proposal_symbols::register_terminal_proposal_symbols;
use crate::ast::Visibility as AstVisibility;
use crate::token::{Position, Span};
use crate::type_system::error_families::stdlib_error_families;
use crate::type_system::symbol_table::{SymbolInfo, SymbolType, Visibility};
use crate::type_system::types::CoreType;
#[path = "standard_symbols_numeric.rs"]
#[doc = "Checked numeric conversion symbol declarations."]
mod standard_symbols_numeric;
#[path = "testing_workspace.rs"]
mod testing_workspace;
use alloc::collections::{BTreeMap, BTreeSet};
use alloc::{string::String, vec::Vec};

/// Only compiler-embedded sources enter this snapshot. Each resolver gets
/// independent import bindings and detaches a module before any mutation.
pub(super) fn builtins() -> &'static ModuleResolver {
    static STANDARD: std::sync::OnceLock<ModuleResolver> = std::sync::OnceLock::new();
    STANDARD.get_or_init(|| {
        let mut resolver = ModuleResolver {
            modules: BTreeMap::new(),
            builtins: BTreeSet::new(),
            dependency_graph: BTreeMap::new(),
            import_name_bindings: BTreeMap::new(),
        };
        register_standard_modules(&mut resolver);
        resolver.builtins.extend(resolver.modules.keys().cloned());
        resolver
    })
}

/// Register built-in module interfaces used by imports.
fn register_standard_modules(resolver: &mut ModuleResolver) {
    register_math_module(resolver);
    register_numeric_module(resolver);
    register_async_module(resolver);
    register_http_module(resolver);
    register_debug_module(resolver);
    register_tcp_module(resolver);
    register_process_module(resolver);
    register_core_prerequisite_module(resolver);
    register_terminal_proposal_modules(resolver);
    register_standard_errors_module(resolver);
    register_standard_module(resolver);
    testing_workspace::register(resolver);
}

/// Local scheduler operations construct work, just like user async functions.
fn register_async_module(resolver: &mut ModuleResolver) {
    use crate::type_system::async_types::{MANUAL_CLOSES, SCHEDULER_FUNCTIONS};
    let mut interface = ModuleInterface::new(String::from("standard.async"));
    for factory in ["channel", "reply_channel"] {
        interface.function_return_labels.insert(
            factory.to_owned(),
            vec!["sender".to_owned(), "receiver".to_owned()],
        );
    }
    for &name in SCHEDULER_FUNCTIONS.iter().chain(MANUAL_CLOSES) {
        let symbol = ModuleResolver::module_symbol(
            name.to_owned(),
            SymbolType::Function,
            crate::type_system::async_types::scheduler_signature(name),
            Visibility::Public,
        );
        if interface.register_symbol(symbol).is_err() {
            return;
        }
    }
    resolver.register_module_interface(interface);
}

/// Register the listener factory and its complete acquisition/cleanup contract.
fn register_tcp_module(resolver: &mut ModuleResolver) {
    use crate::type_system::async_types::{
        TCP_ACCEPT_ERRORS, TCP_BIND_ERRORS, TCP_CONNECT_ERRORS, TCP_IO_ERRORS, TCP_READ_ERRORS,
        TCP_WRITE_ERRORS, scheduler_signature,
    };
    let mut interface = ModuleInterface::new(String::from("standard.async.tcp"));
    for name in ["listen_tcp", "connect_tcp"] {
        let factory = ModuleResolver::module_symbol(
            name.to_owned(),
            SymbolType::Function,
            scheduler_signature(name),
            Visibility::Public,
        );
        if interface.register_symbol(factory).is_err() {
            return;
        }
    }
    let peer = ModuleResolver::module_symbol(
        "TcpConnection".to_owned(),
        SymbolType::Type,
        CoreType::Generic {
            name: crate::type_system::async_types::TCP_CONNECTION.to_owned(),
            type_args: Vec::new(),
        },
        Visibility::Public,
    );
    if interface.register_symbol(peer).is_err() {
        return;
    }
    for (family, common, extra) in [
        ("TcpServerErrors", TCP_BIND_ERRORS, TCP_ACCEPT_ERRORS),
        ("TcpClientErrors", TCP_CONNECT_ERRORS, &["TcpCloseError"]),
        (
            "TcpFrameErrors",
            TCP_IO_ERRORS,
            crate::type_system::async_types::TCP_FRAME_ERRORS,
        ),
        ("TcpReadErrors", TCP_IO_ERRORS, TCP_READ_ERRORS),
        ("TcpWriteErrors", TCP_IO_ERRORS, TCP_WRITE_ERRORS),
    ] {
        let symbol = ModuleResolver::module_symbol(
            family.to_owned(),
            SymbolType::Type,
            CoreType::Generic {
                name: family.to_owned(),
                type_args: Vec::new(),
            },
            Visibility::Public,
        );
        if interface.register_symbol(symbol).is_err() {
            return;
        }
        let members: Vec<_> = common
            .iter()
            .chain(extra)
            .copied()
            .chain((family == "TcpServerErrors").then_some("TcpCloseError"))
            .map(str::to_owned)
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        interface.register_error_set_declaration(ModuleErrorSetDeclaration {
            name: family.to_owned(),
            source_path: "__stdlib__/standard.async.tcp".to_owned(),
            expanded_members: members.clone(),
            members,
            visibility: AstVisibility::Public,
            span: Span::single(Position::start()),
        });
    }
    resolver.register_module_interface(interface);
}

/// Inspection returns a detached nominal value, not an editable task handle.
fn register_debug_module(resolver: &mut ModuleResolver) {
    use crate::type_system::async_types::{ASYNC_SNAPSHOT, DEBUG_FUNCTIONS, scheduler_signature};
    let mut interface = ModuleInterface::new(String::from("standard.async.debug"));
    for &name in DEBUG_FUNCTIONS {
        let symbol = ModuleResolver::module_symbol(
            name.to_owned(),
            SymbolType::Function,
            scheduler_signature(name),
            Visibility::Public,
        );
        if interface.register_symbol(symbol).is_err() {
            return;
        }
    }
    let snapshot = CoreType::Generic {
        name: ASYNC_SNAPSHOT.to_owned(),
        type_args: Vec::new(),
    };
    let symbol = ModuleResolver::module_symbol(
        String::from("AsyncSnapshot"),
        SymbolType::Type,
        snapshot,
        Visibility::Public,
    );
    if interface.register_symbol(symbol).is_ok() {
        resolver.register_module_interface(interface);
    }
}

/// Keep public spellings separate from the runtime's private nominal keys.
fn register_http_module(resolver: &mut ModuleResolver) {
    use crate::type_system::async_types::{
        HTTP_BODY, HTTP_CONSTRUCTORS, HTTP_ERRORS, HTTP_HEADERS, HTTP_RESPONSE, TCP_ACCEPT_ERRORS,
        TCP_BIND_ERRORS, scheduler_signature,
    };
    let mut interface = ModuleInterface::new(String::from("standard.async.http"));
    for name in HTTP_CONSTRUCTORS.iter().copied().chain(["listen_http"]) {
        let symbol = ModuleResolver::module_symbol(
            name.to_owned(),
            SymbolType::Function,
            scheduler_signature(name),
            Visibility::Public,
        );
        if interface.register_symbol(symbol).is_err() {
            return;
        }
    }
    for (public, identity) in [
        ("HttpResponse", HTTP_RESPONSE),
        ("HttpHeaders", HTTP_HEADERS),
        ("HttpBody", HTTP_BODY),
        (
            "HttpBodyRequest",
            crate::type_system::async_types::HTTP_REQUEST,
        ),
        ("HttpServer", crate::type_system::async_types::HTTP_SERVER),
        (
            "HttpExchange",
            crate::type_system::async_types::HTTP_EXCHANGE,
        ),
        ("HttpServerErrors", "HttpServerErrors"),
        ("HttpBodyReadErrors", "HttpBodyReadErrors"),
        ("HttpRequestErrors", "HttpRequestErrors"),
    ] {
        let ty = CoreType::Generic {
            name: identity.to_owned(),
            type_args: Vec::new(),
        };
        let symbol = ModuleResolver::module_symbol(
            public.to_owned(),
            SymbolType::Type,
            ty,
            Visibility::Public,
        );
        if interface.register_symbol(symbol).is_err() {
            return;
        }
    }
    let server: Vec<_> = TCP_BIND_ERRORS
        .iter()
        .chain(TCP_ACCEPT_ERRORS)
        .chain(crate::type_system::async_types::HTTP_SESSION_ERRORS)
        .copied()
        .chain(["TcpCloseError"])
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let reads: Vec<_> = crate::type_system::async_types::body_read_errors().collect();
    for (family, errors) in [
        ("HttpBodyReadErrors", reads.as_slice()),
        ("HttpRequestErrors", HTTP_ERRORS),
        ("HttpServerErrors", server.as_slice()),
    ] {
        let members: Vec<_> = errors.iter().map(|&name| name.to_owned()).collect();
        interface.register_error_set_declaration(ModuleErrorSetDeclaration {
            name: family.to_owned(),
            source_path: "__stdlib__/standard.async.http".to_owned(),
            expanded_members: members.clone(),
            members,
            visibility: AstVisibility::Public,
            span: Span::single(Position::start()),
        });
    }
    resolver.register_module_interface(interface);
}

/// Register `standard` built-in module symbols.
fn register_standard_module(resolver: &mut ModuleResolver) {
    let mut interface = ModuleInterface::new(String::from("standard"));
    let mut standard_symbols = standard_symbols_core_io_and_bytes();
    standard_symbols.extend(standard_symbols_numeric_conversions());
    standard_symbols.extend(standard_symbols_filesystem_operations());
    standard_symbols.extend(standard_symbols_filesystem_types_and_errors());

    for (name, core_type, symbol_type) in standard_symbols {
        let mut symbol =
            ModuleResolver::module_symbol(name, symbol_type, core_type, Visibility::Public);
        symbol.is_pure = crate::standard_helpers::lookup(&symbol.name)
            .is_some_and(|helper| helper.name != "file_size_sync");
        let register_result = interface.register_symbol(symbol);
        if register_result.is_err() {
            return;
        }
    }
    register_standard_terminal_reexports(resolver, &mut interface);
    resolver.register_module_interface(interface);

    let mut fs_path_fields = BTreeMap::new();
    fs_path_fields.insert(String::from("raw"), CoreType::String);
    resolver.register_adt_fields_for_module(
        "standard",
        String::from("FilesystemPath"),
        fs_path_fields,
    );

    let mut fs_meta_fields = BTreeMap::new();
    fs_meta_fields.insert(String::from("size_bytes"), CoreType::Int64);
    fs_meta_fields.insert(String::from("is_directory"), CoreType::Boolean);
    fs_meta_fields.insert(String::from("is_symlink"), CoreType::Boolean);
    fs_meta_fields.insert(String::from("modified_unix_seconds"), CoreType::Int64);
    resolver.register_adt_fields_for_module(
        "standard",
        String::from("FileMetadata"),
        fs_meta_fields,
    );

    let mut fs_perms_fields = BTreeMap::new();
    fs_perms_fields.insert(String::from("readable"), CoreType::Boolean);
    fs_perms_fields.insert(String::from("writable"), CoreType::Boolean);
    fs_perms_fields.insert(String::from("executable"), CoreType::Boolean);
    resolver.register_adt_fields_for_module(
        "standard",
        String::from("FilePermissions"),
        fs_perms_fields,
    );
}

/// Register `standard.errors` named error-set symbols.
fn register_standard_errors_module(resolver: &mut ModuleResolver) {
    let mut interface = ModuleInterface::new(String::from("standard.errors"));
    let span = Span::single(Position::start());

    for family in stdlib_error_families() {
        let core_type = CoreType::Generic {
            name: family.name.to_owned(),
            type_args: Vec::new(),
        };
        if interface
            .register_symbol(ModuleResolver::module_symbol(
                family.name.to_owned(),
                SymbolType::Type,
                core_type,
                Visibility::Public,
            ))
            .is_err()
        {
            return;
        }
        interface.register_error_set_declaration(ModuleErrorSetDeclaration {
            name: family.name.to_owned(),
            source_path: String::from("__stdlib__/standard.errors"),
            members: family
                .members
                .iter()
                .map(|member| (*member).to_owned())
                .collect(),
            expanded_members: family
                .members
                .iter()
                .map(|member| (*member).to_owned())
                .collect(),
            visibility: AstVisibility::Public,
            span,
        });
    }

    resolver.register_module_interface(interface);
}

/// Register `standard.numeric` built-in module symbols.
fn register_numeric_module(resolver: &mut ModuleResolver) {
    let mut interface = ModuleInterface::new(String::from("standard.numeric"));
    for (name, core_type, symbol_type) in standard_symbols_numeric_conversions() {
        let register_result = interface.register_symbol(ModuleResolver::module_symbol(
            name,
            symbol_type,
            core_type,
            Visibility::Public,
        ));
        if register_result.is_err() {
            return;
        }
    }
    resolver.register_module_interface(interface);
}

/// Register `process` built-in module symbols.
fn register_process_module(resolver: &mut ModuleResolver) {
    let mut interface = ModuleInterface::new(String::from("process"));
    let process_symbols = standard_symbols_process();

    for (name, core_type, symbol_type) in process_symbols {
        let register_result = interface.register_symbol(ModuleResolver::module_symbol(
            name,
            symbol_type,
            core_type,
            Visibility::Public,
        ));
        if register_result.is_err() {
            return;
        }
    }
    resolver.register_module_interface(interface);
}

/// Register future-gated core/system prerequisite symbols.
fn register_core_prerequisite_module(resolver: &mut ModuleResolver) {
    let mut interface = ModuleInterface::with_availability(
        String::from("standard.system"),
        super::ModuleAvailability::FuturePublicApi,
    );
    register_terminal_proposal_symbols(&mut interface);
    register_nominal_type_symbols_for_interface_function_surfaces(&mut interface);
    resolver.register_module_interface(interface);
}

/// Re-export selected terminal proposal symbols/types through the root `standard` namespace.
fn register_standard_terminal_reexports(
    resolver: &ModuleResolver,
    interface: &mut ModuleInterface,
) {
    for module_path in [
        "standard.system",
        "standard.terminal",
        "standard.terminal.chords",
    ] {
        let Some(source_interface) = resolver.module_interface(module_path) else {
            continue;
        };

        for symbol in source_interface.exports.values() {
            if interface.exports.contains_key(symbol.name.as_str()) {
                continue;
            }
            let _registered = interface.register_symbol(symbol.clone());
        }
        for (owner, fields) in source_interface.adt_fields {
            interface.adt_fields.entry(owner).or_insert(fields);
        }
        for (symbol_name, labels) in source_interface.function_return_labels {
            interface
                .function_return_labels
                .entry(symbol_name)
                .or_insert(labels);
        }
        for (symbol_name, borrow_kinds) in source_interface.function_borrow_kinds {
            interface
                .function_borrow_kinds
                .entry(symbol_name)
                .or_insert(borrow_kinds);
        }
        for declaration in source_interface.type_declarations.into_values() {
            interface
                .type_declarations
                .entry(declaration.name.clone())
                .or_insert(declaration);
        }
        for declaration in source_interface.error_set_declarations.into_values() {
            interface
                .error_set_declarations
                .entry(declaration.name.clone())
                .or_insert(declaration);
        }
    }

    register_nominal_type_symbols_for_interface_function_surfaces(interface);
}

/// Add public type symbols for nominal types that appear in function surfaces only.
fn register_nominal_type_symbols_for_interface_function_surfaces(interface: &mut ModuleInterface) {
    let mut names = BTreeSet::new();
    for symbol in interface.exports.values() {
        collect_nominal_type_names(&symbol.core_type, &mut names);
    }

    for name in names {
        if interface.exports.contains_key(name.as_str()) {
            continue;
        }
        let result = interface.register_symbol(SymbolInfo {
            name: name.clone(),
            symbol_type: SymbolType::Type,
            core_type: CoreType::Generic {
                name,
                type_args: Vec::new(),
            },
            visibility: Visibility::Public,
            source_location: Span::single(Position::start()),
            is_let_binding: false,
            is_mutable: false,
            read_count: 0,
            is_pure: true,
        });
        if result.is_err() {
            return;
        }
    }
}

/// Collect nominal type names referenced by a core type tree.
fn collect_nominal_type_names(core_type: &CoreType, names: &mut BTreeSet<String>) {
    match core_type {
        &CoreType::Generic {
            ref name,
            ref type_args,
        } => {
            names.insert(name.clone());
            for type_arg in type_args {
                collect_nominal_type_names(type_arg, names);
            }
        }
        &CoreType::Array(ref element) => collect_nominal_type_names(element.as_ref(), names),
        &CoreType::Function {
            ref generic_params,
            ref parameters,
            ref return_types,
            ref error_types,
        } => {
            for generic_param in generic_params {
                for constraint in &generic_param.constraints {
                    collect_nominal_type_names(constraint, names);
                }
            }
            for parameter in parameters {
                collect_nominal_type_names(parameter, names);
            }
            for return_type in return_types {
                collect_nominal_type_names(return_type, names);
            }
            for error_type in error_types {
                collect_nominal_type_names(error_type, names);
            }
        }
        &CoreType::Variable(_)
        | &CoreType::Int8
        | &CoreType::Int16
        | &CoreType::Int32
        | &CoreType::Int64
        | &CoreType::UInt8
        | &CoreType::UInt16
        | &CoreType::UInt32
        | &CoreType::UInt64
        | &CoreType::Float32
        | &CoreType::Float64
        | &CoreType::Boolean
        | &CoreType::String
        | &CoreType::Unit => {}
    }
}

/// Register `math` built-in module symbols.
fn register_math_module(resolver: &mut ModuleResolver) {
    let mut interface = ModuleInterface::new(String::from("math"));
    let math_symbols = [
        (
            String::from("random_int32"),
            CoreType::Function {
                generic_params: Vec::new(),
                parameters: vec![CoreType::Int64, CoreType::Int64],
                return_types: vec![CoreType::Int64],
                error_types: Vec::new(),
            },
        ),
        (
            String::from("random_int64"),
            CoreType::Function {
                generic_params: Vec::new(),
                parameters: vec![CoreType::Int64, CoreType::Int64],
                return_types: vec![CoreType::Int64],
                error_types: Vec::new(),
            },
        ),
        (
            String::from("sqrt"),
            CoreType::Function {
                generic_params: Vec::new(),
                parameters: vec![CoreType::Float64],
                return_types: vec![CoreType::Float64],
                error_types: Vec::new(),
            },
        ),
        (
            String::from("abs"),
            CoreType::Function {
                generic_params: Vec::new(),
                parameters: vec![CoreType::Int32],
                return_types: vec![CoreType::Int32],
                error_types: Vec::new(),
            },
        ),
        (
            String::from("sin"),
            CoreType::Function {
                generic_params: Vec::new(),
                parameters: vec![CoreType::Float64],
                return_types: vec![CoreType::Float64],
                error_types: Vec::new(),
            },
        ),
        (
            String::from("cos"),
            CoreType::Function {
                generic_params: Vec::new(),
                parameters: vec![CoreType::Float64],
                return_types: vec![CoreType::Float64],
                error_types: Vec::new(),
            },
        ),
    ];

    for (name, core_type) in math_symbols {
        let register_result = interface.register_symbol(ModuleResolver::module_symbol(
            name,
            SymbolType::Function,
            core_type,
            Visibility::Public,
        ));
        if register_result.is_err() {
            return;
        }
    }
    resolver.register_module_interface(interface);
}
