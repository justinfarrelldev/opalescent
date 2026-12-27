//! Channel factory types share call-site substitution and checked labels
//! with ordinary synchronous functions. The private binder marks the extra
//! obligation on the element type independently of local import spelling.
use super::{CoreType, nominal};
use crate::type_system::types::{GenericTypeParameter, TypeVar};

/// Only compiler-owned declarations may bind this type parameter.
pub const PAYLOAD: &str = "$channel_payload";

/// The response type is inferred from the one-shot capability.
pub const RESPONSE: &str = "$reply_response";

/// Only the compiler can introduce the private packet-layout binders.
pub fn intrinsic(ty: &CoreType) -> bool {
    matches!(ty, CoreType::Function { generic_params, .. } if generic_params.first().is_some_and(|param| matches!(param.name.as_str(), PAYLOAD | RESPONSE)))
}

/// Sending commits synchronously; receiving transfers the unique receiver
/// into a cold, fallible pull. Neither operation can be invoked twice.
pub(super) fn reply(send: bool) -> CoreType {
    let variable = TypeVar::new(0, RESPONSE.to_owned());
    let value = CoreType::Variable(variable.clone());
    let endpoint = CoreType::Generic {
        name: if send { "ReplySender" } else { "ReplyReceiver" }.to_owned(),
        type_args: vec![value.clone()],
    };
    let mut parameters = vec![endpoint];
    let (result, error_types) = if send {
        parameters.push(value);
        (
            CoreType::Unit,
            vec![
                nominal("ReceiverClosedError"),
                nominal("AllocationFailureError"),
            ],
        )
    } else {
        (receive_result(value), Vec::new())
    };
    CoreType::Function {
        generic_params: vec![GenericTypeParameter {
            name: RESPONSE.to_owned(),
            type_var: variable,
            constraints: Vec::new(),
        }],
        parameters,
        return_types: vec![result],
        error_types,
    }
}

/// A dropped sender is a checked missing response, never ordinary EOF.
pub fn receive_result(value: CoreType) -> CoreType {
    super::promise(value, vec![nominal("ReplyMissingError")], false)
}

/// These names denote compiler-owned nominal types, never record layouts.
pub const ENDPOINTS: [&str; 5] = [
    "Sender",
    "Receiver",
    "ReplySender",
    "ReplyReceiver",
    "AsyncStream",
];

/// Lexical endpoint owners cannot implicitly create more capabilities.
pub fn is_endpoint(ty: &CoreType) -> bool {
    matches!(*ty, CoreType::Generic {ref name, ref type_args} if ENDPOINTS.contains(&name.as_str()) && (type_args.len() == 1 || name == "AsyncStream" && !type_args.is_empty()))
}

/// A private projection, not a first-class endpoint. Each pull has the same
/// checked transport failures as a buffered request-body read.
pub fn request_body() -> CoreType {
    let errors = super::canonical_errors(super::body_read_errors().map(nominal).collect());
    CoreType::Generic {
        name: "$RequestBodyStream".to_owned(),
        type_args: core::iter::once(nominal("Bytes")).chain(errors).collect(),
    }
}

/// After the final headers, only body delivery and lease errors remain.
pub fn download_body() -> CoreType {
    let errors = [
        "HttpBodyConsumedError",
        "HttpProtocolError",
        "HttpConnectionError",
        "HttpDeadlineError",
        "HttpResponseSizeError",
        "HttpTlsError",
        "AllocationFailureError",
    ];
    CoreType::Generic {
        name: "$DownloadStream".to_owned(),
        type_args: core::iter::once(nominal("Bytes"))
            .chain(super::canonical_errors(
                errors.into_iter().map(nominal).collect(),
            ))
            .collect(),
    }
}

/// Only a sequential loop owns a download iterator cleanup lease.
pub fn is_download(ty: &CoreType) -> bool {
    matches!(*ty, CoreType::Generic { ref name, .. } if name == "$DownloadStream")
}

/// Only the checker can introduce a borrowed request-body source.
pub fn is_request_body(ty: &CoreType) -> bool {
    matches!(*ty, CoreType::Generic { ref name, .. } if name == "$RequestBodyStream")
}

/// The unique ordinary receiver is also a consuming infallible stream.
pub fn received(ty: &CoreType) -> Option<&CoreType> {
    pull(ty).map(|(item, _)| item)
}

/// The first argument describes one delivered item; all remaining leaves
/// are effects of requesting it, not effects of creating the stream.
pub fn pull(ty: &CoreType) -> Option<(&CoreType, &[CoreType])> {
    let CoreType::Generic {
        ref name,
        ref type_args,
    } = *ty
    else {
        return None;
    };
    match name.as_str() {
        "Receiver" if type_args.len() == 1 => type_args.split_first(),
        "AsyncStream" | "$RequestBodyStream" | "$DownloadStream" => type_args.split_first(),
        _ => None,
    }
}

/// An unbounded input cannot retain a result per callback. Publish one
/// checked void operation with the union of pull, handler and limit errors.
pub fn each(source: &CoreType, callback: &CoreType, limit: &crate::ast::Expr) -> Option<CoreType> {
    let (_, errors) = pull(source)?;
    let CoreType::Function {
        ref return_types, ..
    } = *callback
    else {
        return None;
    };
    if !super::is_async_callable(callback) {
        return None;
    }
    let mut jobs = return_types.clone();
    super::construct(&mut jobs);
    let (success, handler_errors) = super::outcome(jobs.first()?)?;
    if success != [CoreType::Unit] {
        return None;
    }
    let mut leaves = errors.to_vec();
    leaves.extend_from_slice(handler_errors);
    if super::limits::constant_limit(limit).is_none() {
        leaves.push(nominal("InvalidConcurrencyLimitError"));
    }
    Some(super::promise(CoreType::Unit, leaves, false))
}

/// Cloning is an explicit, fallible creation of a new producer, not a
/// language-level copy. A closed sender can never reopen a stream.
pub fn clone_sender(ty: &CoreType, member: &str) -> Option<CoreType> {
    if member != "clone_sender" || message(ty, "send").is_none() {
        return None;
    }
    Some(CoreType::Function {
        generic_params: Vec::new(),
        parameters: Vec::new(),
        return_types: vec![ty.clone()],
        error_types: vec![
            nominal("SenderClosedError"),
            nominal("AllocationFailureError"),
        ],
    })
}

/// Message type borrowed from the checked sender specialization.
pub fn message<'sender>(ty: &'sender CoreType, member: &str) -> Option<&'sender CoreType> {
    match *ty {
        CoreType::Generic {
            ref name,
            ref type_args,
        } if name == "Sender" && member == "send" => type_args.first(),
        _ => None,
    }
}

/// Packet allocation, queue pressure and receiver closure are observed at await.
pub fn send_result() -> CoreType {
    super::promise(
        CoreType::Unit,
        vec![
            nominal("ReceiverClosedError"),
            nominal("ChannelMessageTooLargeError"),
            nominal("AllocationFailureError"),
        ],
        false,
    )
}

/// Local close is synchronous and idempotent, never a producer clone.
pub fn close(ty: &CoreType, member: &str) -> bool {
    member == "close"
        && is_endpoint(ty)
        && matches!(*ty, CoreType::Generic { ref name, .. } if matches!(name.as_str(), "Sender" | "Receiver"))
}

/// Admission is a channel-wide operation on ordinary producers only.
pub fn seal(ty: &CoreType, member: &str) -> bool {
    member == "seal_admission" && message(ty, "send").is_some()
}

/// Inline products inherit the single-use status of their stored endpoints.
/// An operation carrying such a result still follows the operation rules.
pub fn affine_value(ty: &CoreType) -> bool {
    is_endpoint(ty)
        || matches!(*ty, CoreType::Generic { ref name, ref type_args } if name == "Pair" && type_args.iter().any(affine_value))
}

/// Share one storage walk between checking and lowering. A callback or a
/// promise that produces an endpoint does not store that endpoint directly.
pub fn owns_endpoint<'ty, Fields: Iterator<Item = &'ty CoreType>>(
    ty: &'ty CoreType,
    fields: impl Fn(&str) -> Option<Fields>,
) -> bool {
    extern crate alloc;
    use alloc::collections::BTreeSet;
    let mut pending = vec![ty];
    let mut visited = BTreeSet::new();
    while let Some(item) = pending.pop() {
        if is_endpoint(item) {
            return true;
        }
        if let CoreType::Generic {
            ref name,
            ref type_args,
        } = *item
        {
            if name == "Pair" {
                pending.extend(type_args);
            } else if type_args.is_empty() && visited.insert(name) {
                if let Some(children) = fields(name) {
                    pending.extend(children);
                }
            }
        }
    }
    false
}

/// Two separately owned capabilities, not a copyable pair value.
pub(super) fn factory(reply: bool) -> CoreType {
    let variable = TypeVar::new(0, PAYLOAD.to_owned());
    let mut errors = vec![nominal("AllocationFailureError")];
    if !reply {
        errors.push(nominal("InvalidChannelCapacityError"));
    }
    CoreType::Function {
        generic_params: vec![GenericTypeParameter {
            name: PAYLOAD.to_owned(),
            type_var: variable.clone(),
            constraints: Vec::new(),
        }],
        parameters: if reply {
            Vec::new()
        } else {
            vec![CoreType::Int32]
        },
        return_types: endpoints(&CoreType::Variable(variable), reply),
        error_types: errors,
    }
}

/// Shared labeled field order for checking and application/native storage.
pub fn endpoints(payload: &CoreType, reply: bool) -> Vec<CoreType> {
    let names = if reply {
        ["ReplySender", "ReplyReceiver"]
    } else {
        ["Sender", "Receiver"]
    };
    names
        .into_iter()
        .map(|name| CoreType::Generic {
            name: name.to_owned(),
            type_args: vec![payload.clone()],
        })
        .collect()
}
