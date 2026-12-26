//! Scoped dispatch cannot be saved or acquire a second concurrent reader.
use super::{accepted, check};

pub(super) fn connections() {
    let each = include_str!("../../../../../test-projects/async-tcp-each/src/main.op");
    accepted(each);
    let dispatch = "for_each_concurrent(listener.connections, 2, echo)";
    let direct = format!("propagate await {dispatch}");
    accepted(&each.replace(
        &direct,
        &format!("let clients = start propagate {dispatch}\n    await clients"),
    ));
    for invalid in [
        format!("let pending = {dispatch}\n    propagate await pending"),
        format!("let clients = start propagate {dispatch}\n    {direct}\n    await clients"),
        format!("let clients = start propagate {dispatch}\n    for await other in propagate listener.connections:\n        break\n    await clients"),
    ] {
        check(&each.replace(&direct, &invalid)).expect_err("exclusive dispatch must stay scoped");
    }
}
