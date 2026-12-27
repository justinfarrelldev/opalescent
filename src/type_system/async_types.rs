//! Compiler-owned nominal types for cold work. The payload is the signature of
//! the parameterless continuation, not an executable callback available to user
//! code. Reusing the function shape preserves ordered results and exact errors
//! under substitution, module export and generic instantiation. The internal
//! names contain a character that cannot appear in a source type identifier.
#![expect(
    clippy::pattern_type_mismatch,
    reason = "inspect nested borrowed callable and result types without cloning type trees"
)]
extern crate alloc;
use super::types::CoreType;
use alloc::vec::Vec;

/// The result marker distinguishes async functions from synchronous factories
/// with an otherwise identical public result. Resolve it once, at the call.
const ASYNC_RESULT: &str = "$async_result";

pub mod channels;
pub mod files;
/// Owned handle produced by an async call.
const COLD: &str = "$promise";
/// A single-use observation right owned by the admitting scope.
const STARTED: &str = "$started";

/// Checked outcomes are neither copyable collections nor awaitable operations.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Settlement {
    /// A single pass in input order.
    Collection,
    /// The current iteration's synchronous guard obligation.
    Item,
}

/// Distinguish checked values from executable handles, including in aliases.
pub fn settlement(ty: &CoreType) -> Option<Settlement> {
    let CoreType::Generic { name, .. } = ty else {
        return None;
    };
    match name.as_str() {
        "$settled_collection" => Some(Settlement::Collection),
        "$settled_item" => Some(Settlement::Item),
        _ => None,
    }
}

/// A linear slot moves without an RC retain and must be cleared on transfer.
pub fn linear(ty: &CoreType) -> bool {
    settlement(ty).is_some() || outcome(ty).is_some()
}

/// A normal read clears the source slot. Unlike linear task handles,
/// endpoints still use ordinary Perceus retirement for their owner object.
pub fn moves_on_read(ty: &CoreType) -> bool {
    linear(ty) || channels::affine_value(ty)
}

/// Iteration projects the result signature without exposing a reusable callback.
pub fn settled_item(ty: &CoreType) -> Option<CoreType> {
    let CoreType::Generic { name, type_args } = ty else {
        return None;
    };
    (name == "$settled_collection").then(|| CoreType::Generic {
        name: "$settled_item".to_owned(),
        type_args: type_args.clone(),
    })
}

/// The same ordered fields and error union are used for checking and lowering.
pub fn settled_fields(ty: &CoreType) -> Option<(&[CoreType], &[CoreType])> {
    let CoreType::Generic { name, type_args } = ty else {
        return None;
    };
    let [
        CoreType::Function {
            return_types,
            error_types,
            ..
        },
    ] = type_args.as_slice()
    else {
        return None;
    };
    (name == "$settled_item").then_some((return_types, error_types))
}

/// Explicit cancellation drains successful checked collections recursively.
/// Their error leaves affect the observer, not the physical child packet.
pub fn cancellation_errors(success: &[CoreType], errors: &[CoreType]) -> Vec<CoreType> {
    let mut leaves = errors.to_vec();
    let mut pending = success.to_vec();
    while let Some(field) = pending.pop() {
        if let Some(item) = settled_item(&field) {
            if let Some((values, failures)) = settled_fields(&item) {
                leaves.extend_from_slice(failures);
                pending.extend_from_slice(values);
            }
        }
    }
    canonical_errors(leaves)
}

/// Compiler-only system closes, usable only for immediate defer pairing.
pub const MANUAL_CLOSES: &[&str] = &[
    "cancellation_source_drop",
    "monotonic_timer_drop",
    "system_wait_set_drop",
    "system_owned_wait_registration_drop",
    "process_control_source_drop",
];

/// Builtins shared by type resolution and standalone code generation.
pub const SCHEDULER_FUNCTIONS: &[&str] = &[
    "yield_now",
    "channel",
    "reply_channel",
    "send_reply",
    "receive_reply",
    "discard_promise",
    "all",
    "all_settled",
    "race",
    "first_success",
    "map_concurrent",
    "for_each_concurrent",
    "task_group",
    "cancel_operation",
    "timeout",
    "sleep_ms",
    "wait_for_shutdown",
    "read_text",
    "take_input_async",
    "read_contents",
    "open_reader",
    "open_writer",
    "write_text_atomic",
    "write_contents_atomic",
    "path_exists",
    "request_locality",
    "get",
    "get_stream",
    "head",
    "options",
    "delete",
    "post",
    "put",
    "patch",
    "print_async",
    "diagnostic",
    "println_async",
    "print_text_async",
    "terminal_draw_grid_async",
    "flush_standard_output_async",
    "writer_write_async",
    "writer_flush_async",
];

/// Existing nominal handle and error names retain the synchronous ABI.
fn nominal(name: &str) -> CoreType {
    CoreType::Generic {
        name: name.to_owned(),
        type_args: Vec::new(),
    }
}

/// Private identity of the overloaded printer, including aliases. No user
/// type variable can have this name.
const PRINT_PARAMETER: &str = "$builtin.print_async";

/// The synchronous diagnostic sink is also specialized at the use site.
pub fn generic_diagnostic(signature: &CoreType) -> bool {
    matches!(signature, CoreType::Function { parameters, .. }
        if matches!(parameters.first(), Some(CoreType::Variable(var)) if var.name == "$builtin.diagnostic"))
}

/// Does an unconstrained generic substitution introduce an affine value?
/// A callable is itself reusable; only an invocation produces the handle.
pub fn contains_operation(ty: &CoreType) -> bool {
    match ty {
        CoreType::Array(item) => contains_operation(item),
        CoreType::Generic { name, type_args } => {
            settlement(ty).is_some()
                || matches!(name.as_str(), COLD | STARTED | ASYNC_RESULT)
                || type_args.iter().any(contains_operation)
        }
        _ => false,
    }
}

/// Test whether a function value needs per-call specialization.
pub fn generic_print(signature: &CoreType) -> bool {
    matches!(signature, CoreType::Function { parameters, .. }
        if matches!(parameters.first(), Some(CoreType::Variable(var)) if var.name == PRINT_PARAMETER))
}

/// A typed printer alias fixes the argument ABI without changing the
/// eventual result or weakening the checked output error set.
pub fn specialize_print(actual: &CoreType, expected: &CoreType) -> bool {
    if !generic_print(actual) && !generic_diagnostic(actual) {
        return false;
    }
    let CoreType::Function { parameters, .. } = expected else {
        return false;
    };
    if !matches!(
        parameters.as_slice(),
        [CoreType::String
            | CoreType::Boolean
            | CoreType::Int8
            | CoreType::Int16
            | CoreType::Int32
            | CoreType::Int64
            | CoreType::UInt8
            | CoreType::UInt16
            | CoreType::UInt32
            | CoreType::UInt64
            | CoreType::Float32
            | CoreType::Float64]
    ) {
        return false;
    }
    let mut specialized = actual.clone();
    if let CoreType::Function {
        parameters: ref mut inputs,
        ..
    } = specialized
    {
        inputs.clone_from(parameters);
    }
    specialized == *expected
}

/// Owner decision rules for a homogeneous batch.
#[derive(Clone, Copy, Eq, PartialEq)]
pub enum BatchMode {
    /// Collect ordered successes or fail on the first observed error.
    All,
    /// Keep every packet for checked iteration.
    Settle,
    /// First completion, even failure.
    Race,
    /// Ignore failures unless every member fails.
    FirstSuccess,
}

/// Context-sensitive consumers cannot be passed as reusable functions.
#[derive(Clone, Copy, Eq, PartialEq)]
pub enum Consumer {
    /// Immediate registration of an infallible lexical close, never a first-class call.
    Close(&'static str),
    /// A bounded cold mapper with an optional admission error.
    Map,
    /// Bounded stream handler admission without a settlement collection.
    Each,
    /// A lexical task manager, acquired only at a scoped registration.
    Group,
    /// Transfer the members of a consuming batch literal.
    Batch(BatchMode),
    /// Release an unstarted frame synchronously.
    Discard,
    /// Request stop and join at the enclosing await.
    Cancel,
    /// Wrap cold work while preserving its eventual result shape.
    Timeout,
}

impl Consumer {
    /// Checking and lowering must resolve the same lexical key before
    /// testing a private marker. A computed callback is not a consumer.
    pub fn lexical_key(callee: &crate::ast::Expr) -> Option<String> {
        use crate::ast::Expr;
        match *callee.direct_callee() {
            Expr::Identifier { ref name, .. } => Some(name.clone()),
            Expr::Member {
                ref object,
                ref member,
                ..
            } => {
                let Expr::Identifier { ref name, .. } = **object else {
                    return None;
                };
                Some(format!("{name}.{member}"))
            }
            _ => None,
        }
    }

    /// Private nominal names cannot be forged by a source declaration.
    pub fn from_type(ty: &CoreType) -> Option<Self> {
        let CoreType::Generic { name, .. } = ty else {
            return None;
        };
        match name.as_str() {
            "$discard_promise" => Some(Self::Discard),
            "$cancel_operation" => Some(Self::Cancel),
            "$timeout" => Some(Self::Timeout),
            "$all" => Some(Self::Batch(BatchMode::All)),
            "$all_settled" => Some(Self::Batch(BatchMode::Settle)),
            "$race" => Some(Self::Batch(BatchMode::Race)),
            "$first_success" => Some(Self::Batch(BatchMode::FirstSuccess)),
            "$map_concurrent" => Some(Self::Map),
            "$for_each_concurrent" => Some(Self::Each),
            "$task_group" => Some(Self::Group),
            _ => {
                let operation = name.strip_prefix('$')?;
                MANUAL_CLOSES
                    .iter()
                    .find(|&&close| close == operation)
                    .copied()
                    .map(Self::Close)
            }
        }
    }
}

/// Runtime identities cannot be spelled by a user-defined product declaration.
pub const HTTP_RESPONSE: &str = "$HttpResponse";
/// A lexical owner, distinct from the managed buffered response.
pub const DOWNLOAD: &str = "$HttpDownload";
/// Owned text or binary payload, with no public constructor fields.
pub const HTTP_BODY: &str = "$HttpBody";
/// Only this nominal record is accepted by body-bearing request methods.
pub const HTTP_REQUEST: &str = "$HttpBodyRequest";

/// Single field layout shared by constructor checking and payload lowering.
pub fn request_fields() -> Vec<(String, CoreType)> {
    vec![("body".to_owned(), nominal(HTTP_BODY))]
}

/// A read-only copy, never a capability for scheduler internals.
pub const ASYNC_SNAPSHOT: &str = "$AsyncSnapshot";
/// Synchronous observers exported by `standard.async.debug`.
pub const DEBUG_FUNCTIONS: &[&str] = &["async_snapshot", "format_async_snapshot"];

/// Synchronous payload constructors exported only by `standard.async.http`.
pub const HTTP_CONSTRUCTORS: &[&str] = &["text_body", "bytes_body"];

/// Receiver-bound operations have no independent function address. The
/// response checks are local; they cannot activate a second request.
pub fn receiver_method(receiver: &CoreType, member: &str) -> Option<CoreType> {
    let (parameters, result, errors): (_, _, &[&str]) =
        if let Some(payload) = channels::message(receiver, member) {
            (vec![payload.clone()], channels::send_result(), &[])
        } else if channels::close(receiver, member) {
            (Vec::new(), CoreType::Unit, &[])
        } else if matches!(*receiver, CoreType::Generic {ref name, ..} if name == HTTP_RESPONSE) {
            match member {
                "ensure_success" => (Vec::new(), CoreType::Unit, &["HttpStatusError"]),
                "text" => (
                    Vec::new(),
                    CoreType::String,
                    &[
                        "InvalidUtf8Error",
                        "EmbeddedNulError",
                        "AllocationFailureError",
                    ],
                ),
                _ => return None,
            }
        } else {
            return None;
        };
    Some(CoreType::Function {
        generic_params: Vec::new(),
        parameters,
        return_types: vec![result],
        error_types: errors.iter().map(|error| nominal(error)).collect(),
    })
}
/// Opaque response headers use a separate managed allocation.
pub const HTTP_HEADERS: &str = "$HttpHeaders";

/// Identify an imported runtime product by its private key, never its alias.
pub fn transport_identity(ty: &CoreType) -> Option<&str> {
    if let CoreType::Generic { name, .. } = ty {
        if matches!(
            name.as_str(),
            ASYNC_SNAPSHOT
                | HTTP_RESPONSE
                | HTTP_HEADERS
                | HTTP_BODY
                | HTTP_REQUEST
                | TCP_CONNECTION
                | HTTP_SERVER
                | HTTP_EXCHANGE
                | HTTP_WRITER
        ) {
            return Some(name);
        }
    }
    None
}

/// Ordered runtime response layout, shared by checking and both lowering paths.
pub fn response_fields() -> Vec<(String, CoreType)> {
    vec![
        ("status".to_owned(), CoreType::Int32),
        ("headers".to_owned(), nominal(HTTP_HEADERS)),
        ("body".to_owned(), nominal("Bytes")),
    ]
}

/// Recoverable transport outcomes; HTTP status codes remain successes.
pub const HTTP_ERRORS: &[&str] = &[
    "InvalidUriError",
    "HttpResolutionError",
    "HttpConnectionError",
    "HttpTlsError",
    "HttpDeadlineError",
    "HttpProtocolError",
    "HttpRedirectError",
    "HttpResponseSizeError",
    "HttpRequestSizeError",
    "HttpPoolFullError",
    "AllocationFailureError",
];

/// Private identity for the sole lexical owner of a listening socket.
pub const TCP_LISTENER: &str = "$TcpListener";
/// Like a listener, but exposes HTTP exchanges rather than raw sockets.
pub const HTTP_SERVER: &str = "$HttpServer";
/// A callback borrows the current request, never the underlying connection.
pub const HTTP_EXCHANGE: &str = "$HttpExchange";
/// Lexical authority over a committed response, never a standalone socket.
pub const HTTP_WRITER: &str = "$HttpResponseWriter";

/// Only these arguments may borrow a dispatcher-owned item.
pub fn scoped_peer(ty: &CoreType) -> bool {
    matches!(transport_identity(ty), Some(TCP_CONNECTION | HTTP_EXCHANGE))
}

/// The session manager reads heads and may write a protocol rejection.
pub const HTTP_SESSION_ERRORS: &[&str] = &[
    "TcpReadError",
    "TcpWriteError",
    "HttpResponseSizeError",
    "InvalidHttpResponseError",
    "HttpResponseCommittedError",
];

/// Both buffered and streaming reads may write an informational 100 Continue.
pub fn body_read_errors() -> impl Iterator<Item = &'static str> {
    TCP_IO_ERRORS.iter().copied().chain([
        "TcpReadError",
        "TcpWriteError",
        "HttpBodyConsumedError",
        "HttpIncompleteBodyError",
        "HttpRequestSizeError",
    ])
}

/// Direct body reads and buffered responses are checked independently.
pub fn exchange_operation(read: bool) -> CoreType {
    if read {
        let errors = body_read_errors().map(nominal).collect();
        return promise(nominal("Bytes"), canonical_errors(errors), false);
    }
    response_operation(CoreType::Unit)
}

/// The first accepted header byte commits both response forms.
pub fn response_operation(success: CoreType) -> CoreType {
    let extra = &[
        "TcpWriteError",
        "HttpResponseSizeError",
        "InvalidHttpResponseError",
        "HttpResponseCommittedError",
    ];
    let errors = TCP_IO_ERRORS
        .iter()
        .chain(extra)
        .map(|name| nominal(name))
        .collect();
    promise(success, canonical_errors(errors), false)
}

/// Checked stream of dispatcher-owned HTTP exchanges.
pub fn requests() -> CoreType {
    CoreType::Generic {
        name: "AsyncStream".to_owned(),
        type_args: core::iter::once(nominal(HTTP_EXCHANGE))
            .chain(
                TCP_ACCEPT_ERRORS
                    .iter()
                    .chain(HTTP_SESSION_ERRORS)
                    .map(|error| nominal(error)),
            )
            .chain(core::iter::once(nominal("TcpCloseError")))
            .collect(),
    }
}
/// Non-owning lexical handle. It can signal but never read or close a peer.
pub const TCP_CONTROL: &str = "$TcpShutdownControl";

/// Checked synchronous seal. The operation is idempotent, but the first
/// close may fail and callers must account for that failure.
pub fn stop_accepting() -> CoreType {
    CoreType::Function {
        generic_params: Vec::new(),
        parameters: Vec::new(),
        return_types: vec![CoreType::Unit],
        error_types: vec![nominal("TcpCloseError")],
    }
}
/// The iteration scope, not an application variable, owns the accepted peer.
pub const TCP_CONNECTION: &str = "$TcpConnection";
/// Checked failures while waiting for the next connection.
pub const TCP_ACCEPT_ERRORS: &[&str] = &[
    "TcpAcceptError",
    "TcpCapacityError",
    "TcpBusyError",
    "TcpUnavailableError",
    "AllocationFailureError",
];

/// Checked transport failures common to the two exclusive peer operations.
pub const TCP_IO_ERRORS: &[&str] = &[
    "TcpCapacityError",
    "TcpBusyError",
    "TcpUnavailableError",
    "AllocationFailureError",
];
/// Extra errors for a bounded read.
pub const TCP_READ_ERRORS: &[&str] = &["TcpReadError", "InvalidTcpReadSizeError"];
/// Extra errors for an all-or-retire write.
pub const TCP_WRITE_ERRORS: &[&str] = &["TcpWriteError"];

/// Extra checked failures for a prefixed message, before and after admission.
pub const TCP_FRAME_ERRORS: &[&str] = &[
    "TcpReadError",
    "TcpWriteError",
    "TcpTruncatedFrameError",
    "InvalidTcpFrameSizeError",
];

/// Exact result ABI of each borrowed operation.
pub fn tcp_operation(read: bool, framed: bool) -> CoreType {
    let (value, extra) = if framed && read {
        (
            nominal("Bytes"),
            &[
                "TcpReadError",
                "TcpTruncatedFrameError",
                "InvalidTcpFrameSizeError",
            ][..],
        )
    } else if framed {
        (
            CoreType::Unit,
            &["TcpWriteError", "InvalidTcpFrameSizeError"][..],
        )
    } else if read {
        (nominal("Bytes"), TCP_READ_ERRORS)
    } else {
        (CoreType::Unit, TCP_WRITE_ERRORS)
    };
    let errors = TCP_IO_ERRORS
        .iter()
        .chain(extra)
        .map(|name| nominal(name))
        .collect();
    promise(value, canonical_errors(errors), false)
}

/// Only a direct listener projection may create this scoped iterator layout.
pub fn connections() -> CoreType {
    CoreType::Generic {
        name: "AsyncStream".to_owned(),
        type_args: core::iter::once(nominal(TCP_CONNECTION))
            .chain(TCP_ACCEPT_ERRORS.iter().map(|error| nominal(error)))
            .chain(core::iter::once(nominal("TcpCloseError")))
            .collect(),
    }
}

/// Checked failures before a listener enters the using scope.
pub const TCP_BIND_ERRORS: &[&str] = &[
    "InvalidTcpAddressError",
    "TcpUnavailableError",
    "TcpBindError",
    "AllocationFailureError",
];

/// Failure modes before a connected peer enters lexical ownership.
pub const TCP_CONNECT_ERRORS: &[&str] = &[
    "InvalidTcpAddressError",
    "TcpUnavailableError",
    "TcpConnectError",
    "TcpCapacityError",
    "AllocationFailureError",
];

/// Reuse the checked synchronous error families, deferring them until await.
fn input_output_signature(name: &str) -> Option<CoreType> {
    if DEBUG_FUNCTIONS.contains(&name) {
        let snapshot = nominal(ASYNC_SNAPSHOT);
        let (parameters, result) = if name == "async_snapshot" {
            (Vec::new(), snapshot)
        } else {
            (vec![snapshot], CoreType::String)
        };
        return Some(CoreType::Function {
            generic_params: Vec::new(),
            parameters,
            return_types: vec![result],
            error_types: Vec::new(),
        });
    }
    if HTTP_CONSTRUCTORS.contains(&name) {
        return Some(CoreType::Function {
            generic_params: Vec::new(),
            parameters: vec![if name == "text_body" {
                CoreType::String
            } else {
                nominal("Bytes")
            }],
            return_types: vec![nominal(HTTP_BODY)],
            error_types: Vec::new(),
        });
    }
    let mut parameters = vec![nominal("FilesystemPath")];
    let (result, family) = match name {
        "take_input_async" => {
            parameters.clear();
            (CoreType::String, "StandardInputErrors")
        }
        "path_exists" => (CoreType::Boolean, "FilesystemPathErrors"),
        "read_text" => (CoreType::String, "FilesystemTextReadErrors"),
        "read_contents" => (nominal("Bytes"), "FilesystemRawReadErrors"),
        "open_reader" => (nominal(files::READER), "FilesystemRawReadErrors"),
        "open_writer" => (nominal(files::WRITER), "FilesystemOverwriteErrors"),
        "write_text_atomic" | "write_contents_atomic" => {
            parameters.push(if name == "write_text_atomic" {
                CoreType::String
            } else {
                nominal("Bytes")
            });
            (CoreType::Unit, "FilesystemOverwriteErrors")
        }
        _ => return None,
    };
    let errors =
        super::error_families::stdlib_error_family(family).expect("registered input/output family");
    let mut error_types: Vec<_> = errors.members.iter().map(|error| nominal(error)).collect();
    if matches!(name, "open_reader" | "open_writer") {
        error_types.push(nominal("FileScopeLimitError"));
    } else if name == "take_input_async" {
        error_types.push(nominal("InvalidInputLineError"));
    } else if name == "path_exists" {
        // Exhaustion or an I/O error must never look like a missing snapshot.
        error_types.push(nominal("ReadFailureError"));
    }
    Some(io_callable(parameters, result, error_types))
}

/// IO factories share the cold, single-result operation ABI.
fn io_callable(args: Vec<CoreType>, result: CoreType, errors: Vec<CoreType>) -> CoreType {
    callable(
        CoreType::Function {
            generic_params: Vec::new(),
            parameters: args,
            return_types: vec![result],
            error_types: errors,
        },
        true,
    )
}

/// Buffered uploads take a nominal request, never a structural substitute.
fn transport_signature(name: &str) -> Option<CoreType> {
    let mut parameters = vec![CoreType::String];
    let (result, errors) = match name {
        "listen_tcp" => (TCP_LISTENER, TCP_BIND_ERRORS),
        "listen_http" => (HTTP_SERVER, TCP_BIND_ERRORS),
        "connect_tcp" => (TCP_CONNECTION, TCP_CONNECT_ERRORS),
        "get_stream" => (DOWNLOAD, HTTP_ERRORS),
        "get" | "head" | "options" | "delete" => (HTTP_RESPONSE, HTTP_ERRORS),
        "post" | "put" | "patch" => {
            parameters.push(nominal(HTTP_REQUEST));
            (HTTP_RESPONSE, HTTP_ERRORS)
        }
        _ => return None,
    };
    let failures = errors.iter().map(|error| nominal(error)).collect();
    Some(io_callable(parameters, nominal(result), failures))
}

/// Scheduler factories take ordinary arguments and defer their error effects.
pub fn scheduler_signature(name: &str) -> CoreType {
    if let Some(signature) = input_output_signature(name).or_else(|| transport_signature(name)) {
        return signature;
    }
    if name == "request_locality" {
        let errors = [
            "LocalityDeniedError",
            "LocalityUnavailableError",
            "LocalityUnsupportedError",
            "AllocationFailureError",
        ]
        .into_iter()
        .map(nominal)
        .collect();
        return io_callable(vec![CoreType::String], CoreType::String, errors);
    }
    if matches!(name, "send_reply" | "receive_reply") {
        return channels::reply(name == "send_reply");
    }
    if matches!(name, "channel" | "reply_channel") {
        return channels::factory(name == "reply_channel");
    }
    if MANUAL_CLOSES.contains(&name)
        || matches!(
            name,
            "discard_promise"
                | "cancel_operation"
                | "timeout"
                | "all"
                | "all_settled"
                | "race"
                | "first_success"
                | "map_concurrent"
                | "for_each_concurrent"
                | "task_group"
        )
    {
        return nominal(&format!("${name}"));
    }
    let write = || vec![nominal("WriteFailureError"), nominal("SinkClosedError")];
    let flush = || vec![nominal("FlushFailureError"), nominal("SinkClosedError")];
    let (parameters, error_types) = match name {
        "sleep_ms" => (vec![CoreType::Int32], vec![nominal("InvalidDurationError")]),
        "print_async" | "diagnostic" => (
            vec![CoreType::Variable(super::types::TypeVar::new(
                0,
                if name == "print_async" {
                    PRINT_PARAMETER
                } else {
                    "$builtin.diagnostic"
                }
                .to_owned(),
            ))],
            write(),
        ),
        "println_async" | "print_text_async" | "terminal_draw_grid_async" => {
            (vec![CoreType::String], write())
        }
        "flush_standard_output_async" => (Vec::new(), flush()),
        "writer_write_async" => (vec![nominal("StdoutWriter"), CoreType::String], write()),
        "writer_flush_async" => (vec![nominal("StdoutWriter")], flush()),
        _ => (Vec::new(), Vec::new()),
    };
    callable(
        CoreType::Function {
            generic_params: Vec::new(),
            parameters,
            return_types: vec![CoreType::Unit],
            error_types: if name == "diagnostic" {
                Vec::new()
            } else {
                error_types
            },
        },
        name != "diagnostic",
    )
}

pub mod batches;
pub mod limits;

/// A positive literal proves admission cannot fail validation.
pub fn group(limit: &crate::ast::Expr) -> CoreType {
    let errors = limits::constant_limit(limit)
        .is_none()
        .then(|| nominal("InvalidConcurrencyLimitError"));
    promise(nominal("TaskGroup"), errors.into_iter().collect(), false)
}

/// Project a unary async callback into the cold group signature. The
/// mapper itself can only fail at admission; member failures stay inside.
pub fn mapped(callback: &CoreType, limit: &crate::ast::Expr) -> Option<CoreType> {
    let CoreType::Function { return_types, .. } = callback else {
        return None;
    };
    if !is_async_callable(callback) {
        return None;
    }
    let mut jobs = return_types.clone();
    construct(&mut jobs);
    let group = batch(&jobs, BatchMode::Settle)?;
    if limits::constant_limit(limit).is_some() {
        return Some(group);
    }
    let (fields, _) = outcome(&group)?;
    Some(promise(
        fields.first()?.clone(),
        vec![nominal("InvalidConcurrencyLimitError")],
        false,
    ))
}

/// A homogeneous batch has one ordered success shape, but each member may
/// carry a different error set. Settlement defers the union to element guards;
/// deciding combinators expose it directly on the resulting operation.
pub fn batch(members: &[CoreType], mode: BatchMode) -> Option<CoreType> {
    let mut success = None;
    let mut errors = Vec::new();
    for member in members {
        let (fields, leaves) = outcome(member)?;
        if is_started(member) || fields.len() != 1 || *success.get_or_insert(fields) != fields {
            return None;
        }
        errors.extend_from_slice(leaves);
    }
    if mode == BatchMode::All {
        let value = match success.and_then(<[CoreType]>::first) {
            None | Some(CoreType::Unit) => CoreType::Unit,
            Some(field) if contains_operation(field) => return None,
            Some(field) => CoreType::Array(Box::new(field.clone())),
        };
        return Some(promise(value, errors, false));
    }
    if mode != BatchMode::Settle {
        let value = success?.first()?.clone();
        return Some(promise(value, errors, false));
    }
    let collection = CoreType::Generic {
        name: "$settled_collection".to_owned(),
        type_args: vec![CoreType::Function {
            generic_params: Vec::new(),
            parameters: Vec::new(),
            return_types: success.unwrap_or(&[CoreType::Unit]).to_vec(),
            error_types: canonical_errors(errors),
        }],
    };
    Some(promise(collection, Vec::new(), false))
}

/// The source annotation describes an already constructed handle.
pub fn promise(success: CoreType, errors: Vec<CoreType>, started: bool) -> CoreType {
    CoreType::Generic {
        name: if started { STARTED } else { COLD }.to_owned(),
        type_args: vec![CoreType::Function {
            generic_params: Vec::new(),
            parameters: Vec::new(),
            return_types: vec![success],
            error_types: canonical_errors(errors),
        }],
    }
}

/// Error effects are sets. All entry points (factories, explicit annotations
/// and standard APIs) must agree even if the source lists leaves differently.
pub fn canonical_errors(mut errors: Vec<CoreType>) -> Vec<CoreType> {
    if errors.len() > 1 {
        errors.sort_by_cached_key(CoreType::to_string);
        errors.dedup();
    }
    errors
}

/// Convert the eventual signature into the immediate, infallible call ABI.
pub fn callable(signature: CoreType, is_async: bool) -> CoreType {
    if !is_async {
        return signature;
    }
    let CoreType::Function {
        generic_params,
        parameters,
        return_types,
        error_types,
    } = signature
    else {
        return signature;
    };
    let continuation = CoreType::Function {
        generic_params: Vec::new(),
        parameters: Vec::new(),
        return_types,
        error_types: canonical_errors(error_types),
    };
    CoreType::Function {
        generic_params,
        parameters,
        return_types: vec![CoreType::Generic {
            name: ASYNC_RESULT.to_owned(),
            type_args: vec![continuation],
        }],
        error_types: Vec::new(),
    }
}

/// True only for an async declaration, not a synchronous promise factory.
pub fn is_async_callable(signature: &CoreType) -> bool {
    matches!(signature, CoreType::Function { return_types, .. }
        if matches!(return_types.as_slice(), [CoreType::Generic { name, .. }] if name == ASYNC_RESULT))
}

/// The native harness drives a case as a root. Its external ABI describes the
/// completed success/error packet, never an unobserved promise. Keep the
/// execution effect in the AST for suspension lowering.
pub fn root_signature(mut signature: CoreType) -> CoreType {
    if let CoreType::Function {
        return_types,
        error_types,
        ..
    } = &mut signature
    {
        if let [CoreType::Generic { name, type_args }] = return_types.as_slice() {
            if name == ASYNC_RESULT {
                if let [
                    CoreType::Function {
                        return_types: results,
                        error_types: errors,
                        ..
                    },
                    ..,
                ] = type_args.as_slice()
                {
                    error_types.clone_from(errors);
                    *return_types = results.clone();
                }
            }
        }
    }
    signature
}

/// Erase the declaration effect only after resolving the call's arguments.
pub fn construct(results: &mut [CoreType]) {
    if let [CoreType::Generic { name, .. }] = results {
        if name == ASYNC_RESULT {
            COLD.clone_into(name);
        }
    }
}

/// A deadline adds exactly two leaves. Do not reconstruct the success
/// shape from a scalar annotation: it can contain several ordered fields.
pub fn deadline(mut ty: CoreType) -> Option<CoreType> {
    let CoreType::Generic { name, type_args } = &mut ty else {
        return None;
    };
    if name != COLD {
        return None;
    }
    let [CoreType::Function { error_types, .. }] = type_args.as_mut_slice() else {
        return None;
    };
    error_types.extend([nominal("InvalidDurationError"), nominal("TimeoutError")]);
    *error_types = canonical_errors(core::mem::take(error_types));
    Some(ty)
}

/// Only cold operations may cross a function boundary.
pub fn is_started(ty: &CoreType) -> bool {
    matches!(ty, CoreType::Generic { name, .. } if name == STARTED)
}

/// Consume a cold handle. The owner's supervision removes errors only from
/// the observation effect, not the original child's physical packet.
pub fn started(mut ty: CoreType, policy: crate::ast::StartPolicy) -> Option<CoreType> {
    let CoreType::Generic { name, type_args } = &mut ty else {
        return None;
    };
    if name != COLD {
        return None;
    }
    let [CoreType::Function { error_types, .. }] = type_args.as_mut_slice() else {
        return None;
    };
    if policy == crate::ast::StartPolicy::Propagate {
        error_types.clear();
    }
    STARTED.clone_into(name);
    Some(ty)
}

/// Only a constructed handle can be observed, not an async function itself.
pub fn outcome(ty: &CoreType) -> Option<(&[CoreType], &[CoreType])> {
    let CoreType::Generic { name, type_args } = ty else {
        return None;
    };
    let [
        CoreType::Function {
            return_types,
            error_types,
            ..
        },
        ..,
    ] = type_args.as_slice()
    else {
        return None;
    };
    matches!(name.as_str(), COLD | STARTED)
        .then_some((return_types.as_slice(), error_types.as_slice()))
}
