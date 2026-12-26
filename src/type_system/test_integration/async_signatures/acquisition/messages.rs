//! A concrete channel transports ownership; ordinary type variables do not.
use super::{accepted, check};

pub(super) fn boundaries() {
    let source = include_str!("../../../../../test-projects/async-message-generic/src/main.op")
        .replace(
            "import type Message from ./message.types",
            "type Message:\n    answer: ReplySender<string>",
        );
    for program in [
        source.clone(),
        source.replace("apply(duplicate, message)", "duplicate(message)"),
    ] {
        accepted(&program.replace("ReplySender<string>", "string"));
        let error = check(&program).expect_err("unrestricted T must not duplicate a request");
        assert!(error.contains("channel endpoint"), "{error}");
    }
    let callback = "import channel from standard.async\ntype Request:\n    callback: f(string): string\nentry main = f(): void errors ChannelErrors =>\n    let sender, receiver = propagate channel<Request>(1)\n    return void\n";
    accepted(&callback.replace("f(string): string", "string"));
    let error = check(callback).expect_err("a channel cannot retain an unpinned callback");
    assert!(error.contains("synchronous callback provider"), "{error}");
}
