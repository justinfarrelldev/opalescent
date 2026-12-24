//! Channel factory types share call-site substitution and checked labels
//! with ordinary synchronous functions. The private binder marks the extra
//! obligation on the element type independently of local import spelling.
use super::{CoreType, nominal};
use crate::type_system::types::{GenericTypeParameter, TypeVar};

/// Only compiler-owned declarations may bind this type parameter.
pub const PAYLOAD: &str = "$channel_payload";

/// These names denote compiler-owned nominal types, never record layouts.
pub const ENDPOINTS: [&str; 4] = ["Sender", "Receiver", "ReplySender", "ReplyReceiver"];

/// Lexical endpoint owners cannot implicitly create more capabilities.
pub fn is_endpoint(ty: &CoreType) -> bool {
    matches!(*ty, CoreType::Generic {ref name, ref type_args} if type_args.len() == 1 && ENDPOINTS.contains(&name.as_str()))
}

/// The unique ordinary receiver is also a consuming infallible stream.
pub fn received(ty: &CoreType) -> Option<&CoreType> {
    match *ty {
        CoreType::Generic {
            ref name,
            ref type_args,
        } if name == "Receiver" => type_args.first(),
        _ => None,
    }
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

/// An unrestricted generic may duplicate any of its stored fields. Function
/// values are reusable; their argument and result types are checked at calls.
pub fn contains_endpoint(ty: &CoreType) -> bool {
    match *ty {
        CoreType::Array(ref item) => contains_endpoint(item),
        CoreType::Generic { ref type_args, .. } => {
            is_endpoint(ty) || type_args.iter().any(contains_endpoint)
        }
        _ => false,
    }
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
