//! Channel factory types share call-site substitution and checked labels
//! with ordinary synchronous functions. The private binder marks the extra
//! obligation on the element type independently of local import spelling.
use super::{CoreType, nominal};
use crate::type_system::types::{GenericTypeParameter, TypeVar};

/// Only compiler-owned declarations may bind this type parameter.
pub const PAYLOAD: &str = "$channel_payload";

/// Two separately owned capabilities, not a copyable pair value.
pub(super) fn factory(reply: bool) -> CoreType {
    let variable = TypeVar::new(0, PAYLOAD.to_owned());
    let endpoint = |name: &str| CoreType::Generic {
        name: name.to_owned(),
        type_args: vec![CoreType::Variable(variable.clone())],
    };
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
        return_types: if reply {
            vec![endpoint("ReplySender"), endpoint("ReplyReceiver")]
        } else {
            vec![endpoint("Sender"), endpoint("Receiver")]
        },
        error_types: errors,
    }
}
