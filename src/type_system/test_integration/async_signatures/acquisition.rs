//! A registered resource needs a lexical close owner, not a transferable job.
use super::{accepted, check};

fn channel_payloads_require_safe_disposal() {
    check_generic_send();
    check_channel_callback();
    check_reply();
    check_send_receiver_lifetime();
    check_endpoint_moves();
    check_send();
    check_receive();
    let source = include_str!("../../../../test-projects/async-channel-unsafe/src/main.op");
    check_payloads(source);
}

fn check_send_receiver_lifetime() {
    let source = "import channel from standard.async\nlet consume = f(input: Sender<string>): string =>\n    return 'message'\nentry main = async f(): void errors ChannelErrors, SendErrors, SenderClosedError =>\n    let sender, receiver = propagate channel<string>(1)\n    propagate await sender.send(consume(sender))\n    return void\n";
    super::accepted(&source.replace(
        "consume(sender)",
        "consume(propagate sender.clone_sender())",
    ));
    let error = check(source).expect_err("a send must not move its receiver into its own argument");
    assert!(error.contains("already consumed"), "{error}");
}

mod dispatch;

fn check_scoped_connections() {
    dispatch::connections();
    let echo = include_str!("../../../../test-projects/async-tcp-echo/src/main.op");
    accepted(echo);
    let call = "propagate await timeout(acknowledge(peer), 5000)";
    for replacement in [
        "let work = acknowledge(peer)\n        propagate await timeout(work, 5000)",
        "let work = start propagate acknowledge(peer)\n        await work",
    ] {
        let error = check(&echo.replace(call, replacement)).expect_err("a peer loan must join");
        assert!(error.contains("directly awaited async helper"), "{error}");
    }
    let duplicate = echo
        .replace(
            "f(peer: TcpConnection)",
            "f(peer: TcpConnection, other: TcpConnection)",
        )
        .replace("acknowledge(peer)", "acknowledge(peer, peer)");
    let duplicate_error = check(&duplicate).expect_err("no duplicate peer authority");
    assert!(
        duplicate_error.contains("directly awaited async helper"),
        "{duplicate_error}"
    );
    accepted(&echo.replace("peer.read_bytes(maximum)", "peer.read_bytes(1)"));
    for invalid in [
        echo.replace("peer.read_bytes(maximum)", "peer.read_bytes('two')"),
        echo.replace("peer.write_all(part)", "peer.write_all('ack')"),
        echo.replace("let part = propagate await timeout(peer.read_bytes(maximum), 5000)",
            "let saved = peer.read_bytes(maximum)\n            let part = propagate await timeout(saved, 5000)"),
        echo.replace("propagate await peer.write_all(part)",
            "let pending = start propagate peer.write_all(part)\n            await pending"),
        echo.replace("let maximum:", "let copied = peer\n        let maximum:"),
    ] {
        check(&invalid).expect_err("an exclusive peer is borrowed only by an immediately awaited operation");
    }
    let source = include_str!("../../../../test-projects/async-tcp-accept/src/main.op");
    accepted(source);
    let copy = source.replace("count = count + 1", "let duplicate = _peer");
    let error = check(&copy).expect_err("only the iteration owns this connection");
    assert!(error.contains("scoped TCP peer"), "{error}");
    for invalid in [
        source.replace("in propagate listener", "in listener"),
        source.replace("using listener", "let listener"),
        source.replace("    let mutable count", "    let saved = listener.connections\n    let mutable count"),
        source.replace("TcpServerErrors, StdoutWriteErrors", "TcpBindError, TcpUnavailableError, InvalidTcpAddressError, AllocationFailureError, TcpCloseError, StdoutWriteErrors"),
    ] {
        check(&invalid).expect_err("checked pulls require a scoped owner and propagation");
    }
}

fn check_each() {
    check_scoped_connections();
    let source = include_str!("../../../../test-projects/async-each/src/main.op");
    super::accepted(source);
    let gated = source
        .replace("import channel,", "import timeout, channel,")
        .replace(
            "SendErrors, StdoutWriteErrors =>",
            "SendErrors, StdoutWriteErrors, TimeoutError, InvalidDurationError =>",
        )
        .replace(
            "await for_each_concurrent(receiver, 1, display)",
            "await timeout(for_each_concurrent(receiver, 1, display), 5)",
        );
    super::accepted(&gated.replace("propagate await print_async(text)", "await yield_now()"));
    let error = check(&gated).expect_err("a deadline must check the invoked stream handler");
    assert!(error.contains("uninterruptible"), "{error}");
    let dynamic = source
        .replace(
            "    sender.close()",
            "    sender.close()\n    let limit = 2 as int32",
        )
        .replace("receiver, 1,", "receiver, limit,");
    super::accepted(&dynamic.replace(
        "SendErrors, StdoutWriteErrors",
        "SendErrors, StdoutWriteErrors, InvalidConcurrencyLimitError",
    ));
    let stream = "import for_each_concurrent from standard.async\nlet parse = async f(text: string): void errors ParseError =>\n    return void\nlet serve = async f(input: AsyncStream<string errors ChannelErrors>): void errors ParseError, ChannelErrors =>\n    propagate await for_each_concurrent(input, 2, parse)\n    return void\nentry main = f(): void =>\n    return void\n";
    super::accepted(stream);
    for invalid in [
        dynamic,
        stream.replace("ParseError, ChannelErrors", "ParseError"),
        stream.replace("ParseError, ChannelErrors", "ChannelErrors"),
        stream.replace("input, 2,", "input, 0,"),
        stream.replace("text: string", "text: int32"),
        stream.replace("parse = async", "parse ="),
        stream.replace(
            "string): void errors ParseError =>\n    return void",
            "string): string errors ParseError =>\n    return text",
        ),
        stream.replace(
            "input, 2, parse)",
            "input, 2, parse)\n    let _moved = input",
        ),
    ] {
        check(&invalid).expect_err("a stream handler consumes one input and must declare all pull, callback, and limit errors");
    }
}

fn check_submissions() {
    let jobs = include_str!("../../../../test-projects/async-task-group/src/jobs.op");
    let source = format!("{jobs}\nentry main = f(): void =>\n    return void\n");
    super::accepted(&source);
    let bounded = source
        .replace(
            "import task_group,",
            "import timeout, print_async, task_group,",
        )
        .replace(
            "ParseError, TaskGroupClosedError",
            "ParseError, TaskGroupClosedError, TimeoutError, StdoutWriteErrors",
        )
        .replace(
            "await group.submit(sleep_ms(1))",
            "await timeout(group.submit(sleep_ms(1)), 20)",
        );
    super::accepted(&bounded);
    let output = bounded.replace(
        "group.submit(sleep_ms(1))",
        "group.submit(print_async(text))",
    );
    // A submission deadline covers the queue wait, not work after transfer.
    super::accepted(&output);
    let owner = output.replace("entry main = f(): void =>", "entry main = async f(): void errors TaskGroupClosedError, TaskGroupReentryError, ParseError, InvalidDurationError, TimeoutError, StdoutWriteErrors =>\n    propagate await timeout(submit_jobs('42'), 50)");
    let direct = check(&owner).expect_err("an owner deadline includes admitted jobs");
    assert!(direct.contains("uninterruptible"), "{direct}");
    let discarded = owner
        .replace("import timeout,", "import discard_promise, timeout,")
        .replace(
            "propagate await timeout(group.submit(print_async(text)), 20)",
            "discard_promise(group.submit(print_async(text)))",
        );
    super::accepted(&discarded);
    let forward = |program: &str| {
        program.replace("let parse =", "let admit = async f(request: Promise<void errors InvalidDurationError, ParseError, StdoutWriteErrors, TaskGroupClosedError, TaskGroupReentryError>): void errors InvalidDurationError, ParseError, StdoutWriteErrors, TaskGroupClosedError, TaskGroupReentryError =>\n    propagate await request\n    return void\nlet parse =").replace("timeout(group.submit(print_async(text)), 20)", "timeout(admit(group.submit(print_async(text))), 20)")
    };
    let forwarded = output.replace(
        "group.submit(parse(text))",
        "group.submit(parse(text))\n    propagate await group.submit(sleep_ms(1))",
    );
    super::accepted(&forward(&forwarded));
    let deadline = forward(&owner.replace(
        "group.submit(parse(text))",
        "group.submit(parse(text))\n    propagate await group.submit(sleep_ms(1))",
    ));
    let error =
        check(&deadline).expect_err("forwarding the request must retain its manager's deadline");
    assert!(error.contains("uninterruptible"), "{error}");
    for invalid in [
        source.replace(
            "InvalidDurationError, ParseError, TaskGroupClosedError",
            "InvalidDurationError, TaskGroupClosedError",
        ),
        source.replace("group.submit(sleep_ms(1))", "group.submit(42)"),
        source
            .replace("group.submit(parse(text))", "group.submit(answer())")
            .replace(
                "let parse =",
                "let answer = async f(): int64 =>\n    return 42\nlet parse =",
            ),
        source.replace(
            "group.submit(parse(text))",
            "group.submit(start independent parse(text))",
        ),
        source.replace(
            "propagate await group.submit(sleep_ms(1))",
            "await group.submit(sleep_ms(1))",
        ),
    ] {
        check(&invalid).expect_err("group inputs must be cold void operations with covered errors");
    }
}

fn check_forward_group_errors() {
    let source = "import task_group from standard.async
import string_to_int64 from standard
let reject = async f(): void errors ParseError =>
    let _value = propagate string_to_int64('bad')
    return void
let run = async f(choose: boolean): void errors ParseError, TaskGroupClosedError, TaskGroupReentryError =>
    using group = propagate await task_group(2)
    let pending = if choose:
        group.finish()
    else:
        group.submit(reject())
    propagate await pending
    return void
entry main = f(): void =>
    return void
";
    super::accepted(source);
    let annotated = source.replace("    let pending = if choose:", "    let end: Promise<void errors ParseError, TaskGroupClosedError, TaskGroupReentryError> = group.finish()\n    propagate await end\n    let pending = if choose:");
    super::accepted(&annotated);
    check(&annotated.replace("Promise<void errors ParseError, ", "Promise<void errors "))
        .expect_err("final checking must reject a narrowed early annotation");
}

fn check_request_retention() {
    let source =
        include_str!("../../../../test-projects/small-database-mutations/tests/lifetime.test.op");
    let (helpers, _) = source
        .split_once("scenario session lifetime:")
        .expect("session fixture");
    let valid = format!("{helpers}\nentry main = f(): void =>\n    return void\n");
    super::accepted(&valid);
    let escaped = valid.replace(
        "keep_first(outer, inner.finish())",
        "keep_first(inner.finish(), outer)",
    );
    let error =
        check(&escaped).expect_err("the first parameter reaches the result through an alias");
    assert!(error.contains("group request cannot escape"), "{error}");
    let grouped = escaped.replace("inner.finish()", "(inner.finish)()");
    let grouped_error = check(&grouped).expect_err("parentheses cannot hide a manager lease");
    assert!(
        grouped_error.contains("group request cannot escape"),
        "{grouped_error}"
    );
    let captured = valid.replace("let replace_finish = f(", "let replace_finish = async f(")
        .replace("ReentryError>): Promise<void> =>\n    discard_promise(request)\n    return yield_now()", "ReentryError>): void =>\n    discard_promise(request)\n    return void");
    let capture_error = check(&captured)
        .expect_err("a cold async constructor retains even an eventually discarded argument");
    assert!(
        capture_error.contains("group request cannot escape"),
        "{capture_error}"
    );
}

fn check_recursive_admission() {
    let source =
        include_str!("../../../../test-projects/small-database-mutations/tests/admission.test.op");
    let (helpers, _) = source
        .split_once("scenario acknowledgement ownership:")
        .expect("recursive admission fixture");
    let valid = format!("{helpers}\nentry main = async f(): void errors TaskGroupClosedError, TaskGroupReentryError, StdoutWriteErrors, TimeoutError, InvalidDurationError =>
    using initial = propagate await task_group(1)
    let first = initial.submit(no_reply())
    propagate await relay(first, print_async('OK INSERT'), true)
    return void\n");
    super::accepted(&valid);
    for invalid in [
        valid.replace("pending, no_reply()", "pending, print_async('inside')"),
        valid.replace(
            "relay(first, print_async('OK INSERT'), true)",
            "timeout(relay(first, print_async('OK INSERT'), true), 100)",
        ),
    ] {
        let error = check(&invalid).expect_err("the timed manager owns uninterruptible output");
        assert!(error.contains("uninterruptible native work"), "{error}");
    }
}

fn check_group() {
    check_recursive_admission();
    check_request_retention();
    check_submissions();
    check_forward_group_errors();
    let leak = "import task_group from standard.async\nlet leak = async f(): Promise<void> =>\n    using group = propagate await task_group(1)\n    return group.finish()\nentry main = f(): void =>\n    return void\n";
    check(leak).expect_err("a delayed finish must account for loss of its manager");
    let checked = leak.replace(
        "Promise<void>",
        "Promise<void errors TaskGroupClosedError, TaskGroupReentryError>",
    );
    for escaped in [
        checked.clone(),
        checked.replace("return group.finish()", "let pending = group.finish()\n    return pending"),
        checked.replace("return group.finish()", "let pending = if true:\n        group.finish()\n    else:\n        group.finish()\n    return pending"),
        checked.replace("let leak =", "let pass = f(job: Promise<void errors TaskGroupClosedError, TaskGroupReentryError>): Promise<void errors TaskGroupClosedError, TaskGroupReentryError> =>\n    return job\nlet leak =").replace("return group.finish()", "return pass(group.finish())"),
    ] {
        let error = check(&escaped).expect_err(&escaped);
        assert!(error.contains("group request cannot escape"), "{error}");
    }
    let nested = "import task_group from standard.async\nentry main = async f(): void errors TaskGroupClosedError, TaskGroupReentryError =>\n    using outer = propagate await task_group(2)\n    using inner = propagate await task_group(1)\n    let job = inner.finish()\n    propagate await outer.submit(job)\n    return void\n";
    let error = check(nested).expect_err("outer group outlives inner manager");
    assert!(error.contains("group request cannot escape"), "{error}");
    super::accepted(
        &nested
            .replace("inner.finish()", "outer.finish()")
            .replace("outer.submit(job)", "inner.submit(job)"),
    );
    check(&checked.replace(", TaskGroupReentryError", ""))
        .expect_err("a descendant cannot join its own manager");
    let source = include_str!("../../../../test-projects/async-task-group/src/main.op");
    super::accepted(source);
    super::accepted(
        &source
            .replace(
                "import task_group from",
                "import task_group as open_group from",
            )
            .replace("await task_group", "await open_group"),
    );
    super::accepted(
        &source
            .replace("task_group(limit)", "task_group(2)")
            .replace(" errors InvalidConcurrencyLimitError", "")
            .replace("propagate await empty()", "await empty()"),
    );
    for invalid in [
        source.replace(
            "    let limit:",
            "    let _factory = task_group\n    let limit:",
        ),
        source.replace(
            "await task_group(limit)",
            "await task_group(limit)\n    let _copy = _group",
        ),
        source.replace("using _group", "let _group"),
        source.replace(" errors InvalidConcurrencyLimitError", ""),
        source.replace("task_group(limit)", "task_group('two')"),
        source.replace("task_group(limit)", "task_group(0)"),
        source.replace("propagate await task_group(limit)", "task_group(limit)"),
    ] {
        check(&invalid)
            .expect_err("groups require checked, scoped acquisition with a positive limit");
    }
}

fn check_stream() {
    check_group();
    check_each();
    for annotation in [
        "AsyncStream<string errors ChannelErrors>",
        "Sender<string>",
        "Receiver<string>",
        "ReplySender<string>",
        "ReplyReceiver<string>",
        "Pair<string, ReplySender<string>>",
        "Promise<void>",
    ] {
        let source =
            format!("entry main = f(): void =>\n    let _stream: {annotation}\n    return void\n");
        let error = check(&source).expect_err("cleanup must never read an uninitialized owner");
        assert!(error.contains("initializer"), "{error}");
    }
    let moved = "let relay = async f(messages: AsyncStream<string errors ChannelErrors>): void errors ChannelErrors =>\n    let moved: AsyncStream<string errors ChannelErrors> = messages\n    for await _message in propagate moved:\n        break\n    return void\nentry main = f(): void =>\n    return void\n";
    super::accepted(moved);
    let expanded = moved.replace("moved: AsyncStream<string errors ChannelErrors>", "moved: AsyncStream<string errors InvalidChannelCapacityError, AllocationFailureError, InvalidChannelCapacityError>");
    super::accepted(&expanded);
    check(&expanded.replace(
        "InvalidChannelCapacityError, AllocationFailureError, InvalidChannelCapacityError",
        "AllocationFailureError",
    ))
    .expect_err("a move cannot narrow the set of pull failures");
    let source = include_str!("../../../../test-projects/async-stream/src/main.op");
    super::accepted(source);
    let plain = source.replace("string errors ParseError", "string");
    super::accepted(&plain.replace("in propagate messages", "in messages"));
    for invalid in [
        plain,
        source.replace("in propagate", "in"),
        source.replace(
            "errors ParseError, StdoutWriteErrors",
            "errors StdoutWriteErrors",
        ),
        source.replace(
            "print_async(message)",
            "print_async(message)\n    let _again = messages",
        ),
    ] {
        check(&invalid).expect_err("pull effects and ownership are checked at the loop");
    }
}

mod messages;

fn check_named_request() {
    messages::boundaries();
    let source = "import send_reply from standard.async\ntype Message:\n    query: string\n    answer: ReplySender<string>\nlet envelope = f(query: string, answer: ReplySender<string>): Message =>\n    return new Message:\n        query: query\n        answer: answer\nlet respond = f(item: Message): void errors AllocationFailureError, ReceiverClosedError =>\n    let text = item.query\n    propagate send_reply(item.answer, text)\n    return void\nentry main = f(): void =>\n    return void\n";
    accepted(source);
    for suffix in [
        "let again = item",
        "let copied = item.query",
        "let second = item.answer",
    ] {
        let duplicate = source.replace(
            "item.answer, text)",
            &format!("item.answer, text)\n    {suffix}"),
        );
        let error = check(&duplicate).expect_err("reply projection consumes the enclosing record");
        assert!(error.contains("already consumed"), "{error}");
    }
}

fn check_paired_request() {
    check_named_request();
    check_stream();
    let source = format!(
        "{}\nentry main = f(): void =>\n    return void\n",
        include_str!("../../../../test-projects/async-channel/src/request.op")
    );
    super::accepted(&source);
    let answer = "propagate send_reply(item.second, 'Hello {text}')";
    for suffix in [answer, "let _copy = item", "let _moved = item.second"] {
        let duplicate = source.replace(answer, &format!("{answer}\n        {suffix}"));
        let error = check(&duplicate).expect_err("moving a reply field consumes the request");
        assert!(error.contains("already consumed"), "{error}");
    }
}

fn check_request_move() {
    check_paired_request();
    let source = "import channel, reply_channel, send_reply from standard.async\nentry main = async f(): void errors ChannelErrors, SendErrors =>\n    let sender, receiver = propagate channel<ReplySender<string>>(1)\n    let sender: answer, receiver: _pending = propagate reply_channel<string>()\n    propagate await sender.send(answer)\n    sender.close()\n    for await item in receiver:\n        propagate send_reply(item, 'ok')\n    return void\n";
    super::accepted(source);
    for statement in [
        "propagate await sender.send(answer)",
        "propagate send_reply(item, 'ok')",
    ] {
        let indent = if statement.contains("await") {
            "    "
        } else {
            "        "
        };
        let duplicate = source.replace(statement, &format!("{statement}\n{indent}{statement}"));
        let error = check(&duplicate).expect_err("a request has one reply authority");
        assert!(error.contains("already consumed"), "{error}");
    }
}

fn check_reply() {
    check_request_move();
    let program = include_str!("../../../../test-projects/async-reply/src/main.op");
    super::accepted(program);
    let grouped = program
        .replace(
            "send_reply, receive_reply,",
            "send_reply as answer, receive_reply as take,",
        )
        .replace("send_reply(", "(answer)(")
        .replace("receive_reply(", "(take)(");
    super::accepted(&grouped);
    for intrinsic in ["send_reply", "receive_reply", "reply_channel"] {
        let alias = program.replace(
            "    await child",
            &format!("    let _alias = {intrinsic}\n    await child"),
        );
        let diagnostic =
            check(&alias).expect_err("compiler-owned channel intrinsics have no first-class ABI");
        assert!(
            diagnostic.contains("must be called directly"),
            "{diagnostic}"
        );
    }
    let generic = "import send_reply from standard.async\nlet answer = f<T>(sender: ReplySender<T>, value: T): void errors AllocationFailureError, ReceiverClosedError =>\n    propagate send_reply(sender, value)\n    return void\nentry main = f(): void =>\n    return void\n";
    super::accepted(generic);
    check(&generic.replace("sender, value)", "sender, 42)"))
        .expect_err("an enclosing generic is not a new inference variable");
    let float = program
        .replace("<string>", "<float32>")
        .replace("'ready {42}'", "1.25");
    super::accepted(&float);
    check(&float.replace("1.25", "1.25 as float64"))
        .expect_err("a typed wider float is not a contextual literal");
    let numeric = program
        .replace("<string>", "<int32>")
        .replace("'ready {42}'", "42 as int32");
    super::accepted(&numeric);
    super::accepted(&numeric.replace("42 as int32", "42"));
    check(&numeric.replace("42 as int32", "4294967297 as int64"))
        .expect_err("the reply width is fixed by its endpoint");
    for bad in [
        program.replace("'ready {42}'", "42"),
        program.replace(
            "    await child",
            "    let _again = propagate await receive_reply(receiver)\n    await child",
        ),
        program.replace(
            "    await child",
            "    propagate send_reply(sender, 'again')\n    await child",
        ),
        program.replace("propagate send_reply", "send_reply"),
        program.replace("propagate await receive_reply", "await receive_reply"),
    ] {
        check(&bad).expect_err("a reply is typed, checked, and consumed once");
    }
}

fn check_channel_callback() {
    let program = "import channel from standard.async\nlet duplicate = f<T>(value: T): void =>\n    let _first = value\n    let _second = value\n    return void\nlet apply = f(action: f(Sender<string>): void, sender: Sender<string>): void =>\n    action(sender)\n    return void\nentry main = f(): void errors ChannelErrors =>\n    let sender, receiver = propagate channel<string>(1)\n    apply(duplicate, sender)\n    return void\n";
    super::accepted(
        &program
            .replace("f<T>(value: T)", "f(value: Sender<string>)")
            .replace("let _second = value", "_first.close()"),
    );
    let err = check(program).expect_err("a callback cannot duplicate the caller's sender");
    assert!(err.contains("channel endpoint"), "{err}");
}

fn check_generic_send() {
    let source = "import channel from standard.async\nlet forward = async f<T>(sender: Sender<T>, value: T): void errors SendErrors =>\n    propagate await sender.send(value)\n    return void\nentry main = async f(): void errors ChannelErrors, SendErrors =>\n    let sender, receiver = propagate channel<string>(1)\n    propagate await forward(sender, 'Ada')\n    return void\n";
    super::accepted(source);
    let cloned = source
        .replace(
            "ChannelErrors, SendErrors",
            "ChannelErrors, SendErrors, SenderClosedError",
        )
        .replace(
            "errors SendErrors =>",
            "errors SendErrors, SenderClosedError =>",
        )
        .replace(
            "propagate await sender.send(value)",
            "let copy = propagate sender.clone_sender()\n    propagate await copy.send(value)",
        );
    super::accepted(&cloned);
    let incompatible = check(&cloned.replace("copy.send(value)", "copy.send(42)"))
        .expect_err("the clone keeps the same payload binder");
    assert!(incompatible.contains("channel message"), "{incompatible}");
    let wrong = check(&source.replace("sender.send(value)", "sender.send(42)"))
        .expect_err("a generic sender's payload is fixed by its enclosing function");
    assert!(wrong.contains("channel message"), "{wrong}");
}

fn check_receive() {
    let program = include_str!("../../../../test-projects/async-channel/src/main.op");
    super::accepted(program);
    for bad in [
        program.replace("for await", "for"),
        program.replace("in receiver:", "in propagate receiver:"),
        program.replace("in receiver:", "in sender:"),
        program.replace("await producer", "await producer\n    receiver.close()"),
        program.replace("print_async(name)", "print_async(name + 42)"),
    ] {
        check(&bad).expect_err("receiver iteration is typed, infallible and consuming");
    }
    let sync = "import channel from standard.async\nentry main = f(): void errors ChannelErrors =>\n    let sender, receiver = propagate channel<string>(1)\n    sender.close()\n    for await name in receiver:\n        print(name)\n    return void\n";
    let err = check(sync).expect_err("synchronous pulls must fail");
    assert!(err.contains("async function"), "{err}");
}

fn check_send() {
    let source = include_str!("../../../../test-projects/async-channel-send/src/main.op");
    let numeric = source
        .replace("<string>", "<int32>")
        .replace("'name {42}'", "4294967297 as int64");
    super::accepted(&numeric.replace("4294967297 as int64", "42 as int32"));
    check(&numeric).expect_err("a message must fit its declared slot");
    let direct = "import channel from standard.async\nentry main = async f(): void errors ChannelErrors, SendErrors =>\n    let sender, receiver = propagate channel<int32>(1)\n    propagate await sender.send(42 as int32)\n    return void\n";
    super::accepted(direct);
    check(&direct.replace("42 as int32", "4294967297 as int64"))
        .expect_err("destructured send must use the declared payload width");
    super::accepted(source);
    super::accepted(&source.replace(
        "propagate await send",
        "propagate await send\n    propagate await sender.send('Grace')",
    ));
    for rejected in [
        source.replace("sender.send(value)", "sender.send(42)"),
        source.replace("sender.send(value)", "sender.send()"),
        source.replace("propagate await send", "await send"),
        source.replace("receiver.close()", "sender.close()"),
        source.replace("let send = sender.send(value)", "let send = sender.send"),
    ] {
        check(&rejected).expect_err("send is a typed, checked method on a live sender");
    }
}

fn check_endpoint_moves() {
    let moves = include_str!("../../../../test-projects/async-channel-duplicate/src/main.op");
    for factory in [
        moves.to_owned(),
        moves
            .replace("channel", "reply_channel")
            .replace("(1)", "()"),
    ] {
        for name in ["sender", "receiver"] {
            let bindings = if name == "sender" {
                "sender, receiver: _rx"
            } else {
                "sender: _tx, receiver"
            };
            let program = factory
                .replace("sender, receiver: _rx", bindings)
                .replace("= sender", &format!("= {name}"));
            super::accepted(
                &program.replace(&format!("let _second = {name}"), "let _second = _first"),
            );
            let copy = format!(
                "import array_filled from standard\n{}",
                program.replace(
                    &format!("let _first = {name}\n    let _second = {name}"),
                    &format!("let _copies = array_filled(2, {name})")
                )
            );
            let generic = check(&copy).expect_err("a generic cannot duplicate endpoints");
            assert!(generic.contains("channel endpoint"), "{generic}");
            let err = check(&program).expect_err("second transfer must fail");
            assert!(err.contains("already consumed at line 6"), "{err}");
        }
    }
}

fn check_payloads(source: &str) {
    let wide = source
        .replace("Promise<void>", "int32")
        .replace("(1)", "(4294967297 as int64)");
    super::accepted(&wide.replace("4294967297 as int64", "-1"));
    let rejected = check(&wide).expect_err("capacity must not wrap to one");
    assert!(rejected.contains("int32"), "{rejected}");
    for factory in [
        source.to_owned(),
        source
            .replace("channel", "reply_channel")
            .replace("(1)", "()"),
    ] {
        for payload in [
            "Promise<void>",
            "StartedPromise<void>",
            "CancellationSource[]",
        ] {
            let program = factory.replace("Promise<void>", payload);
            let error = check(&program).expect_err("unsafe nested channel payload");
            assert!(error.contains("safe to drop"), "{error}");
        }
        accepted(&factory.replace("Promise<void>", "int32"));
        let omitted = factory.replace("<Pair<string, Promise<void>>>", "");
        let error = check(&omitted).expect_err("payload cannot be inferred from capacity");
        assert!(error.contains("payload type"), "{error}");
        let wrong = factory
            .replace("Promise<void>", "int32")
            .replace("sender, receiver", "receiver, sender");
        assert!(
            check(&wrong)
                .expect_err("labels")
                .contains("ReturnLabelMismatch")
        );
    }
}

fn nested_promises_cannot_launder_acquisition_authority() {
    let source = include_str!("../../../../test-projects/async-using-nested/src/main.op");
    for program in [
        source.to_owned(),
        source
            .replace(
                "pending: Promise<Promise<CancellationSource errors AllocationFailureError>>",
                "pending: f(): Promise<Promise<CancellationSource errors AllocationFailureError>>",
            )
            .replace("await pending", "await pending()"),
    ] {
        let error = check(&program).expect_err("nested acquisition escaped its registration site");
        assert!(
            error.contains("resource acquisition") && error.contains("using"),
            "{error}"
        );
    }
    accepted(&source.replace("CancellationSource", "int64"));
}

#[test]
fn manual_close_requires_an_immediate_exact_registration() {
    let source = include_str!("../../../../test-projects/async-manual-close/src/main.op");
    accepted(source);
    accepted(&source.replace(
        "defer release(source)",
        "# already available\n    defer release(source)",
    ));
    for replacement in [
        "await yield_now()\n    defer release(source)",
        "propagate check_timer()\n    defer release(source)",
        "defer monotonic_timer_drop(source)",
        "defer release(cancellation_source_new())",
        "defer release(source)\n    defer release(source)",
        "defer release(source)\n    release(source)",
        "defer release(source)\n    let other = propagate cancellation_source_new()\n    defer release(source)",
    ] {
        let error =
            check(&source.replace("defer release(source)", replacement)).expect_err(replacement);
        assert!(
            error.contains("scoped close")
                || error.contains("immediate")
                || error.contains("registered close"),
            "{replacement}: {error}"
        );
    }
    let shadow = source.replace(
        "    let source =",
        "    let release = f(n: int64): int64 => n\n    let source =",
    );
    assert!(check(&shadow).unwrap_err().contains("scoped close"));
}

#[test]
fn protected_handles_cannot_move_to_duplicate_cleanup_slots() {
    let source = include_str!("../../../../test-projects/async-manual-close/src/main.op")
        .replace("let check_timer =", "let identity = f<T>(value: T): T => value\nlet check_timer =")
        .replace("    propagate terminal_session_close_sync(mutable ref source)", "    propagate terminal_session_close_sync(mutable ref source)\n    let other = identity(source)\n    defer release(other)");
    for program in [
        source.clone(),
        source.replace(
            "let source = propagate cancellation_source_new()\n    defer release(source)",
            "using source = propagate cancellation_source_new()",
        ),
    ] {
        let error = check(&program).expect_err("two slots own the same source");
        assert!(error.contains("scoped close"), "{error}");
    }
}

#[test]
fn guard_prelude_alias_cannot_duplicate_close_authority() {
    let source = include_str!("../../../../test-projects/async-manual-close/src/main.op")
        .replace("let check_timer =", "let identity = f<T>(value: T): T => value\nlet check_timer =")
        .replace("        propagate err", "        let copy = identity\n        let backup = copy(source)\n        defer release(backup)\n        propagate err");
    for program in [
        source.clone(),
        source.replace(
            "let source = propagate cancellation_source_new()\n    defer release(source)",
            "using source = propagate cancellation_source_new()",
        ),
    ] {
        let error = check(&program).expect_err("alias moved a protected owner");
        assert!(error.contains("scoped close"), "{error}");
    }
}

#[test]
fn generic_borrow_cannot_recreate_an_owned_cleanup_slot() {
    let source = include_str!("../../../../test-projects/async-manual-close/src/main.op")
        .replace("let check_timer =", "let identity = f<T>(value: T): T => value\nlet relay = f<T>(ref value: T): T =>\n    let copy = identity\n    return copy(value)\nlet check_timer =")
        .replace("        propagate err", "        let backup = relay(ref source)\n        defer release(backup)\n        propagate err");
    for program in [
        source.clone(),
        source.replace(
            "let source = propagate cancellation_source_new()\n    defer release(source)",
            "using source = propagate cancellation_source_new()",
        ),
    ] {
        for call in ["relay(ref source)", "relay<CancellationSource>(ref source)"] {
            let error = check(&program.replace("relay(ref source)", call))
                .expect_err("borrow created a second close");
            assert!(error.contains("affine resource"), "{error}");
        }
    }
}

#[test]
fn declared_expression_cannot_return_borrowed_close_authority() {
    let source = include_str!("../../../../test-projects/async-manual-close/src/main.op")
        .replace("let check_timer =", "##\n  Description: Forward a borrowed source.\n##\npublic relay = f(ref value: CancellationSource): CancellationSource => value\nlet check_timer =")
        .replace("        propagate err", "        let backup = relay(ref source)\n        defer release(backup)\n        propagate err");
    for program in [
        source.clone(),
        source.replace(
            "let source = propagate cancellation_source_new()\n    defer release(source)",
            "using source = propagate cancellation_source_new()",
        ),
    ] {
        for body in ["value", "(value) # trailing comment"] {
            let error = check(&program.replace("=> value\n", &format!("=> {body}\n")))
                .expect_err("returned borrow");
            assert!(error.contains("escape through return"), "{error}");
        }
    }
}

#[test]
fn manual_close_resolves_after_initializer_bindings() {
    let source = include_str!("../../../../test-projects/async-using-registration/src/main.op")
        .replace("import yield_now", "import system_owned_wait_registration_drop as release, yield_now")
        .replace("using registration =", "let readiness_sources = [readiness]\n    let registration =")
        .replace("system_wait_set_register_owned(mutable ref wait_set, readiness)", "system_wait_set_register_owned(mutable ref wait_set, guard readiness_sources.at(0) into selected else readiness)\n    defer release(registration)");
    accepted(&source);
    let error =
        check(&source.replace("into selected", "into release")).expect_err("shadowed close");
    assert!(error.contains("registered close"), "{error}");
}

#[test]
fn manual_close_in_guard_prelude() {
    let source = include_str!("../../../../test-projects/async-manual-close/src/main.op");
    accepted(&source.replace("        propagate err", "        let backup = propagate cancellation_source_new()\n        defer release(backup)\n        propagate err"));
}

#[test]
fn synchronous_system_resources_cannot_cross_a_stop_unprotected() {
    let source = include_str!("../../../../test-projects/async-using-unprotected/src/main.op");
    let error = check(source).expect_err("unprotected source");
    assert!(error.contains("using source = propagate"), "{error}");
    accepted(&source.replace("let source", "using source"));
}

#[test]
fn generic_callback_acquisitions_require_a_scheduled_close() {
    let source = "import cancellation_source_new from standard.system
let acquire = f<T>(open: f(): T errors AllocationFailureError): void errors AllocationFailureError =>
    propagate open()
    return void
entry main = async f(): void errors AllocationFailureError =>
    let factory = cancellation_source_new
    propagate acquire(factory)
    return void
";
    for actual in ["factory", "cancellation_source_new"] {
        let scheduled = source.replace("acquire(factory)", &format!("acquire({actual})"));
        let error = check(&scheduled).expect_err("generic helper discards a resource");
        assert!(error.contains("using source = propagate"), "{error}");
        accepted(&scheduled.replace("async f()", "f()"));
        accepted(&scheduled.replace("propagate open()", ""));
        accepted(
            &scheduled
                .replace("f<T>(open: f(): T", "f(open: f(): CancellationSource")
                .replace("propagate open()", "using source = propagate open()"),
        );
    }
}

#[test]
fn submodule_resource_callbacks_cannot_be_erased() {
    let source = "import terminal_chord_router_new as create from standard.terminal.chords
let acquire = f<T>(open: f(TerminalCapabilities, TerminalChordRouterPolicy): T errors AllocationFailureError, TerminalChordValidationError, caps: TerminalCapabilities, policy: TerminalChordRouterPolicy): void errors TerminalChordValidationError, AllocationFailureError =>
    propagate open(caps, policy)
    return void
let run = async f(caps: TerminalCapabilities, policy: TerminalChordRouterPolicy): void errors TerminalChordValidationError, AllocationFailureError =>
    propagate acquire(create, caps, policy)
    return void
entry main = f(): void =>
    return void
";
    accepted(&source.replace("async f(", "f("));
    let error = check(source).expect_err("submodule resource callback");
    assert!(error.contains("using source = propagate"), "{error}");
}

#[test]
fn explicit_dependent_bounds_are_local_to_each_call() {
    let source = "let empty = async f<T, U: T>(): void =>
    return void
entry main = async f(): void =>
    let call = empty
    await call<int64, int64>()
    await call<string, string>()
    return void
";
    for calls in [
        source.to_owned(),
        source.replace("await call", "await empty"),
    ] {
        let error =
            check(&calls.replace("int64, int64", "int64, string")).expect_err("bound mismatch");
        assert!(
            error.contains("int64") && error.contains("string"),
            "{error}"
        );
        accepted(&calls);
    }
}

#[test]
fn helper_acquisition_is_checked_only_when_scheduled() {
    let source = include_str!("../../../../test-projects/async-using-helper/src/main.op");
    for call in [
        "propagate acquire()",
        "let run = acquire\n    propagate run()",
    ] {
        let scheduled = source.replace("propagate acquire()", call);
        let error = check(&scheduled).expect_err("scheduler-reachable resource without close");
        assert!(
            error.contains("main -> acquire") && error.contains("using source = propagate"),
            "{error}"
        );
        accepted(&scheduled.replace("let source", "using source"));
        accepted(&scheduled.replace("async f()", "f()"));
    }
}

#[test]
fn resource_acquisitions_cannot_arrive_as_operation_parameters() {
    let generic = include_str!("../../../../test-projects/async-using-generic/src/main.op");
    let higher = generic.replace("let run =", "let relay = async f(consume: async f(f(): Promise<CancellationSource errors AllocationFailureError>): void errors AllocationFailureError, open: f(): Promise<CancellationSource errors AllocationFailureError>): void errors AllocationFailureError =>\n    propagate await consume(open)\n    return void\n\nlet run =").replace("await take(open)", "await relay(take, open)");
    accepted(&higher.replace("CancellationSource", "int64"));
    let hidden = check(&higher).expect_err("concrete signature cannot erase a generic acquisition");
    assert!(hidden.contains("resource acquisition"), "{hidden}");
    for program in [
        generic.to_owned(),
        generic.replace("take(open)", "take<CancellationSource>(open)"),
        generic
            .replace("take(open)", "take_callback(open)")
            .replace(
                "    propagate await take_callback",
                "    let take_callback = take\n    propagate await take_callback",
            ),
    ] {
        accepted(&program.replace("CancellationSource", "int64"));
        let error = check(&program).expect_err("generic acquisition reached an unchecked start");
        assert!(
            error.contains("resource acquisition") && error.contains("using"),
            "{error}"
        );
    }
    nested_promises_cannot_launder_acquisition_authority();
    channel_payloads_require_safe_disposal();
    for body in [
        "discard_promise(pending)",
        "propagate await pending",
        "using value = propagate await pending",
        "let value = propagate await pending",
        "let running = start independent pending\n    let value = propagate await running",
    ] {
        let source = format!("import discard_promise from standard.async
import cancellation_request from standard.system
let consume = async f(pending: Promise<CancellationSource errors AllocationFailureError>): void errors AllocationFailureError =>
    {body}
    return void
entry main = f(): void =>
    return void
");
        let error = check(&source).expect_err("acquisition moved through a parameter");
        assert!(
            error.contains("using source = propagate await"),
            "{body}: {error}"
        );
    }
}

#[test]
fn resource_producing_operations_belong_only_to_direct_using() {
    for expression in [
        "discard_promise(open())",
        "let source = propagate await open()",
        "let pending = open()\n    using source = propagate await pending",
        "using source = propagate await timeout(open(), 1)",
        "let running = start independent open()\n    using source = propagate await running",
        "let running = start propagate open()\n    using source = await running",
        "using source = propagate await open()",
    ] {
        let source = format!("import discard_promise, timeout from standard.async
import cancellation_source_new from standard.system

let run = async f(open: f(): Promise<CancellationSource errors AllocationFailureError>): void errors AllocationFailureError, TimeoutError, InvalidDurationError =>
    {expression}
    return void

entry main = f(): void =>
    return void
");
        if expression == "using source = propagate await open()" {
            accepted(&source);
            let bare = source.replace("propagate await open()", "await open()");
            let guaranteed = source.replace(
                "CancellationSource errors AllocationFailureError",
                "CancellationSource",
            );
            accepted(&guaranteed);
            let cause = source.replace("await open()", "await open() cause missing");
            assert!(check(&cause).unwrap_err().contains("missing"));
            for invalid in [
                bare,
                guaranteed.replace("propagate await", "await"),
                guaranteed.replace("using source", "let source"),
            ] {
                let error = check(&invalid)
                    .expect_err("only direct using propagate await registers a cold acquisition");
                assert!(error.contains("using source = propagate await"), "{error}");
            }
            let ordinary = guaranteed
                .replace("CancellationSource", "int64")
                .replace("using source", "let _value");
            assert!(
                check(&ordinary)
                    .unwrap_err()
                    .contains("PropagateOnNonErrorExpression")
            );
        } else {
            let error = check(&source).expect_err("must not detach close authority");
            assert!(
                error.contains("using source = propagate await"),
                "{expression}: {error}"
            );
        }
    }
}
