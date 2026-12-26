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
    let send = "type Request:\n    callback: f(string): string\nlet push = async f(sender: Sender<Request>, message: Request): void errors SendErrors =>\n    propagate await sender.send(message)\n    return void\nentry main = f(): void =>\n    return void\n";
    accepted(&send.replace("f(string): string", "string"));
    let send_error = check(send).expect_err("parameter send must also validate its payload");
    assert!(
        send_error.contains("synchronous callback provider"),
        "{send_error}"
    );
    let clone = "import channel from standard.async\nlet consume = f(sender: Sender<string>): void =>\n    sender.close()\n    return void\nentry main = async f(): void errors ChannelErrors =>\n    let sender, receiver = propagate channel<string>(1)\n    let callback = async f(): void errors SenderClosedError, AllocationFailureError =>\n        let copy = propagate sender.clone_sender()\n        copy.close()\n        return void\n    return void\n";
    accepted(clone);
    let bare = clone.replace(
        "let copy = propagate sender.clone_sender()\n        copy.close()",
        "let _clone = sender.clone_sender",
    );
    check(&bare).expect_err("a bare clone projection is not an invocation");
    let deferred =
        include_str!("../../../../../test-projects/async-channel-deferred-seal/src/main.op");
    accepted(&deferred.replace("defer ", ""));
    for bad in [
        deferred.to_owned(),
        deferred
            .replace(
                "defer sender.seal_admission()",
                "let producer = sender\n    defer producer.seal_admission()",
            )
            .replace("hold(sender)", "hold(producer)"),
    ] {
        let reason = check(&bad).expect_err("do not delay the last producer's retirement");
        assert!(reason.contains("call seal_admission directly"), "{reason}");
    }
    for body in [
        "sender.close()",
        "consume(sender)",
        "sender.seal_admission()",
    ] {
        let misuse =
            check(&clone.replace("copy.close()", body)).expect_err("capture must only clone");
        assert!(misuse.contains("captured"), "{misuse}");
    }
    let moved = clone.replace("    let callback", "    consume(sender)\n    let callback");
    let stale = check(&moved).expect_err("a moved sender cannot be captured");
    assert!(stale.contains("already consumed"), "{stale}");
}
