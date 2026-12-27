//! Scoped dispatch cannot be saved or acquire a second concurrent reader.
use super::{accepted, check};

fn service_budgets() {
    let source = include_str!("../../../../../test-projects/async-service-cast/src/main.op");
    let valid = source.replace("10 as float64", "10");
    accepted(&valid);
    for cast in ["10 as float64", "10 as float32", "2147483648 as int64"] {
        for invalid in [
            valid.replace("10, 20", &format!("{cast}, 20")),
            valid.replace("10, 20", &format!("10, {cast}")),
            valid.replace("yield_now(), 1", &format!("yield_now(), {cast}")),
        ] {
            let error = check(&invalid).expect_err("not a representable millisecond duration");
            assert!(error.contains("int32 milliseconds"), "{error}");
        }
    }
}

fn controls() {
    service_budgets();
    let service = include_str!("../../../../../test-projects/async-tcp-each/src/stop.op")
        .replace("public let stop", "entry main");
    accepted(&service);
    let bind = "let control = listener.shutdown_control()";
    let stop = "propagate control.stop_accepting()";
    let listener = service.replace(bind, "propagate listener.stop_accepting()")
        .replace(stop, "propagate listener.stop_accepting()")
        .replace("    let clients = start propagate for_each_concurrent(listener.connections, 2, until_eof)", "")
        .replace("    await clients", "");
    accepted(&listener);
    let deferred = include_str!("../../../../../test-projects/async-tcp-deferred-stop/src/main.op");
    for receiver in ["control", "listener", "(control)"] {
        let invalid = deferred.replace(
            "control.stop_accepting",
            &format!("{receiver}.stop_accepting"),
        );
        let diagnostic = check(&invalid).expect_err("cannot defer borrowed shutdown");
        assert!(
            diagnostic.contains("call stop_accepting directly"),
            "{diagnostic}"
        );
    }
    for invalid in [
        service.replace(stop, "control.stop_accepting()"),
        service.replace(stop, "let copied = control"),
        service.replace(stop, "propagate listener.stop_accepting()"),
        service.replace(bind, "let mutable control = listener.shutdown_control()"),
        service.replace(bind, "").replace("await wait_for_shutdown()", bind),
        service.replace(stop, "let later = async f(): void errors TcpCloseError =>\n        propagate control.stop_accepting()\n        return void"),
    ] {
        check(&invalid).expect_err("shutdown must stay scoped, separate and checked");
    }
}

fn uninitialized_variant() {
    let envelope =
        include_str!("../../../../../test-projects/async-http-uninitialized/src/envelope.types.op");
    let source = format!(
        "{envelope}\ntype Batch:\n    messages: Envelope[]\nentry main = f(): void =>\n    let missing: Envelope\n    return void\n"
    );
    let recursive = source.replace("    Empty", "    Nested:\n        children: Envelope[]");
    accepted(&recursive.replace("request: HttpBodyRequest", "request: string"));
    let cyclic = check(&recursive).expect_err("a recursive branch must not hide a request");
    assert!(cyclic.contains("requires an initializer"), "{cyclic}");
    for ty in ["Envelope", "Batch", "Pair<Batch, string>"] {
        let program = source.replace("missing: Envelope", &format!("missing: {ty}"));
        let error = check(&program).expect_err("a sum variant may own a request");
        assert!(error.contains("requires an initializer"), "{error}");
    }
}

fn initialized_uploads() {
    uninitialized_variant();
    let uninitialized =
        include_str!("../../../../../test-projects/async-http-uninitialized/src/main.op");
    let rejected =
        check(uninitialized).expect_err("a cold upload immediately snapshots the request");
    assert!(rejected.contains("requires an initializer"), "{rejected}");
    let type_argument = uninitialized
        .replace("    let request: Upload\n", "")
        .replace("'bad', request", "'bad', Upload");
    check(&type_argument).expect_err("a type name does not hold a request");
    let request = "import text_body from standard.async.http\nimport type HttpBodyRequest as Upload, HttpBody from standard.async.http\nentry main = f(): void =>\n    let request = new Upload:\n        body: text_body('ok')\n    let requests: Upload[] = [request]\n    return void\n";
    accepted(request);
    check(&request.replace("text_body('ok')", "HttpBody")).expect_err("a type is not a payload");
    for ty in [
        "HttpBody",
        "HttpBodyRequest",
        "HttpHeaders",
        "HttpResponse",
        "HttpBodyRequest[]",
        "Pair<HttpBody, string>",
    ] {
        let bad = format!(
            "import type HttpBody, HttpBodyRequest, HttpResponse, HttpHeaders from standard.async.http\nentry main = f(): void =>\n    let missing: {ty}\n    return void\n"
        );
        let error = check(&bad).expect_err("no implicit HTTP defaults");
        assert!(error.contains("requires an initializer"), "{ty}: {error}");
    }
}

fn typed_uploads() {
    initialized_uploads();
    let probe = "import post, discard_promise from standard.async\nimport text_body from standard.async.http\nimport type HttpBodyRequest, HttpBody from standard.async.http\ntype Other:\n    body: HttpBody\nentry main = f(): void =>\n    let request = new HttpBodyRequest:\n        body: text_body('data')\n    discard_promise(post('bad', request))\n    return void\n";
    for method in ["post", "put", "patch"] {
        let source = probe.replace("post", method);
        accepted(&source);
        for invalid in [
            source.replace("new HttpBodyRequest", "new Other"),
            source.replace("text_body('data')", "'raw'"),
            source.replace("'bad', request", "'bad'"),
            source.replace("'bad', request", "'bad', 'raw'"),
        ] {
            check(&invalid).expect_err("upload requires the declared nominal request and body");
        }
    }
}

fn streaming_response() {
    let invalid =
        include_str!("../../../../../test-projects/async-download/negative/comparison.op");
    for (operation, errors, argument) in [
        (
            "open_reader",
            "FilesystemRawReadErrors",
            "path_from('input')",
        ),
        (
            "open_writer",
            "FilesystemOverwriteErrors",
            "path_from('output')",
        ),
    ] {
        let source = invalid
            .replace("get_stream", operation)
            .replace("'invalid'", argument)
            .replace(
                "import type HttpRequestErrors from standard.async.http",
                &format!(
                    "import path_from from standard\nimport type {errors} from standard.errors"
                ),
            )
            .replace(
                "errors HttpRequestErrors",
                &format!("errors {errors}, FileScopeLimitError"),
            );
        accepted(&source.replace("let _bad = response is n", "let _ok = n is 0"));
        let diagnostic = check(&source).expect_err(operation);
        assert!(diagnostic.contains("scoped file"), "{diagnostic}");
    }
    let error = check(invalid).expect_err("a scoped response has no value identity");
    assert!(error.contains("scoped HTTP response"), "{error}");
    let source = include_str!("../../../../../test-projects/async-http/tests/download.test.op");
    let (helper, _) = source
        .split_once("scenario streaming")
        .expect("stream scenario");
    let probe = format!("{helper}entry main = f(): void =>\n    return void\n");
    accepted(&probe);
    for (from, to) in [
        ("using response", "let response"),
        (", HttpStatusError", ""),
        ("propagate response", "defer propagate response"),
        (
            "propagate response.ensure_success()",
            "let _saved = response.ensure_success",
        ),
        ("await yield_now()", "let _copy = response"),
        ("await yield_now()", "let _body = response.body"),
        ("await yield_now()", "let _text = propagate response.text()"),
    ] {
        check(&probe.replace(from, to)).expect_err(to);
    }
}

fn buffered_response() {
    streaming_response();
    let probe = "import type HttpRequestErrors from standard.async.http\nimport get from standard.async\nentry main = async f(): void errors HttpRequestErrors, HttpStatusError, InvalidUtf8Error, EmbeddedNulError =>\n    let reply = propagate await get('bad')\n    propagate reply.ensure_success()\n    let _text = propagate reply.text()\n    return void\n";
    accepted(probe);
    for invalid in [
        probe.replace(", HttpStatusError", ""),
        probe.replace(", InvalidUtf8Error", ""),
        probe.replace(", EmbeddedNulError", ""),
        probe.replace("propagate reply.ensure_success()", "reply.ensure_success()"),
        probe.replace("propagate reply.text()", "reply.text"),
        probe.replace("reply.text()", "reply.text(1)"),
        probe.replace(
            "propagate reply.ensure_success()",
            "defer propagate reply.ensure_success()",
        ),
    ] {
        check(&invalid).expect_err("checked HTTP methods must be invoked directly and handled");
    }
}

fn writers() {
    let source =
        include_str!("../../../../../test-projects/async-http-server/tests/writer.test.op");
    let (functions, _) = source
        .split_once("scenario scoped")
        .expect("writer scenario");
    let (_, helpers) = functions
        .split_once('\n')
        .expect("strip native test import");
    let server = format!("{helpers}entry main = f(): void =>\n    return void\n");
    accepted(&server);
    for (from, to) in [
        ("using writer =", "let writer ="),
        (
            "using writer = propagate await",
            "using writer = start propagate",
        ),
        (
            "begin_response(200, 'text/plain')",
            "begin_response(200, 7)",
        ),
        ("begin_response(200,", "begin_response(2147483648,"),
        ("await yield_now()", "let _copy = writer"),
        ("await yield_now()", "let _saved = writer.finish()"),
        (
            "await yield_now()",
            "let n: int32 = 0\n    let _bad = writer is n",
        ),
        (
            "using server = propagate await listen_http(address)",
            "using server = propagate await listen_http(address)\n    let n: int32 = 0\n    let _bad = server is n",
        ),
        (
            "await yield_now()",
            "let _job = start propagate writer.finish()",
        ),
        ("await yield_now()", "defer propagate await writer.finish()"),
        (
            "await yield_now()",
            "propagate await writer.write_bytes('bad')",
        ),
        ("await yield_now()", "propagate await writer.finish(1)"),
    ] {
        let invalid = server.replace(from, to);
        assert_ne!(invalid, server, "replacement {from}");
        assert!(check(&invalid).is_err(), "unexpectedly accepted {to}");
    }
}

fn file_deadlines() {
    let source = include_str!("../../../../../test-projects/async-file-copy/negative/deadline.op");
    let immediate = source.replace("defer propagate", "propagate");
    accepted(&immediate);
    for delayed in [
        source.to_owned(),
        source.replace(
            "bounded((writer.write_text)('late'), 1000)",
            "bounded(bounded(writer.write_text('late'), 1000), 2000)",
        ),
    ] {
        let error = check(&delayed).expect_err("a deferred timeout still holds the file loan");
        assert!(error.contains("defer cannot own"), "{error}");
    }
    let eager = "import open_reader from standard.async
import path_from from standard
import type FilesystemTextReadErrors from standard.errors
let consume = async f(_text: string): void =>
    return void
entry main = async f(): void errors FilesystemTextReadErrors, FileScopeLimitError =>
    using reader = propagate await open_reader(path_from('input'))
    defer await consume(propagate await reader.read_text())
    return void";
    accepted(eager);
    let echo = include_str!("../../../../../test-projects/async-tcp-echo/src/main.op");
    accepted(echo);
    let comparison = echo.replace(
        "    propagate await flush_standard_output_async()",
        "    let n: int32 = 0\n    let _bad = listener is n",
    );
    let failure = check(&comparison).expect_err("listener is not an ordinary value");
    assert!(failure.contains("scoped listener"), "{failure}");
    let delayed = echo.replace(
        "propagate await timeout(acknowledge",
        "defer propagate await timeout(acknowledge",
    );
    let error = check(&delayed).expect_err("a borrowed helper cannot be delayed by timeout");
    assert!(error.contains("defer cannot own"), "{error}");
}

fn files() {
    file_deadlines();
    let source = include_str!("../../../../../test-projects/async-file-copy/src/main.op");
    accepted(source);
    accepted("import type TerminalDiagnosticDetail from standard.terminal
import type FilesystemOverwriteErrors from standard.errors
import open_writer from standard.async
let save = async f(destination: FilesystemPath, detail: TerminalDiagnosticDetail): void errors FilesystemOverwriteErrors, FileScopeLimitError =>
    using writer = propagate await open_writer(destination)
    propagate await writer.write_text(detail)
    return void
entry main = f(): void =>
    return void");
    for (from, to) in [
        ("using reader =", "let reader ="),
        ("using writer =", "let writer ="),
        (
            "using writer = propagate await",
            "let _work = start propagate",
        ),
        ("await yield_now()", "let _copy = writer"),
        ("await yield_now()", "let _cold = writer.write_text(text)"),
        (
            "await yield_now()",
            "let active = start propagate reader.read_text()\n    let _again = await active",
        ),
        (
            "await yield_now()",
            "defer propagate await writer.write_text(text)",
        ),
        (
            "await yield_now()",
            "propagate await writer.write_bytes(text)",
        ),
        (
            "await yield_now()",
            "propagate await reader.write_text(text)",
        ),
        (
            "await yield_now()",
            "let _read = propagate await writer.read_text()",
        ),
        (
            "await yield_now()",
            "let _read = propagate await reader.read_text(7)",
        ),
        (", FileScopeLimitError =>", " =>"),
    ] {
        let invalid = source.replace(from, to);
        assert_ne!(invalid, source, "replacement {from}");
        assert!(check(&invalid).is_err(), "unexpectedly accepted {to}");
    }
}

fn exchanges() {
    files();
    writers();
    let grouped = include_str!("../../../../../test-projects/async-http-server/src/main.op");
    let direct = grouped
        .replace("(exchange.body.read_all)", "exchange.body.read_all")
        .replace("(exchange.respond)", "exchange.respond");
    accepted(&direct);
    let inspect = "let _headers = exchange.headers";
    let action = "defer propagate await exchange.respond(200, 'text/plain', propagate bytes_encode_utf8('late'))";
    let deferred = direct
        .replace(
            "void errors AllocationFailureError =>",
            "void errors HttpServerErrors =>",
        )
        .replace(inspect, action);
    let failure = check(&deferred).expect_err("defer cannot retain the scoped receiver");
    assert!(failure.contains("defer cannot own"), "{failure}");
    for field in ["uri", "method"] {
        let error = check(&direct.replace(inspect, &format!("exchange.{field} = 'other'")))
            .expect_err("metadata is read-only");
        assert!(error.contains("read-only"), "{error}");
    }
    accepted(grouped);
    for (source, expected) in [
        ("exchange.body", "fallible pulls require"),
        ("propagate exchange.body", "HttpIncompleteBodyError"),
    ] {
        let body = format!("for await _part in {source}:\n        break");
        let error = check(&direct.replace(inspect, &body)).expect_err("unchecked body error");
        assert!(error.contains(expected), "{error}");
    }
    let server = direct.as_str();
    for invalid in [
        "let _alias = exchange",
        "let _body = exchange.body",
        "let _work = for_each_concurrent(exchange.body, 1, serve)",
        "let _pending = exchange.body.read_all(4)",
        "let _job = start exchange.body.read_all(4)",
        "let _capture = async f(): string => exchange.method",
        "let _field = HttpExchange.method",
    ] {
        check(&server.replace(inspect, invalid)).expect_err("a scoped exchange cannot escape");
    }
    for (from, to) in [
        ("server.requests", "server.connections"),
        ("exchange.body.read_all(65536)", "exchange.read_all(65536)"),
        ("read_all(65536)", "read_all('bad')"),
        ("respond(404,", "respond('404',"),
        ("'text/plain', note", "'text/plain', 'bad'"),
    ] {
        check(&server.replace(from, to)).expect_err("invalid HTTP operation");
    }
}

pub(super) fn connections() {
    exchanges();
    typed_uploads();
    buffered_response();
    controls();
    let each = include_str!("../../../../../test-projects/async-tcp-each/src/main.op");
    accepted(each);
    let dispatch = "for_each_concurrent(listener.connections, 2, echo)";
    let direct = format!("propagate await {dispatch}");
    accepted(&each.replace(
        &direct,
        &format!("let clients = start propagate {dispatch}\n    await clients"),
    ));
    let launch = format!("let clients = start propagate {dispatch}\n        await clients");
    let branch = format!("if true:\n        {launch}\n    else:\n        {direct}");
    accepted(&each.replace(&direct, &branch));
    accepted(&each.replace(
        &direct,
        &format!("if true:\n        {launch}\n        return void\n    {direct}"),
    ));
    let repeated =
        format!("let mutable run = true\n    while run:\n        run = false\n        {launch}");
    accepted(&each.replace(&direct, &repeated));
    for edge in ["", "\n        continue", "\n        break"] {
        let source = each.replace(&direct, &format!("{repeated}{edge}\n    {direct}"));
        let failure = check(&source).expect_err("a dispatch claim must survive loop exit");
        assert!(failure.contains("exclusive reader"), "{failure}");
    }
    // A break can occur on a later trip, even if the break arm itself
    // acquired nothing. A return, in contrast, cannot reach another trip.
    let trips = format!(
        "let mutable run = true\n    while true:\n        if not run:\n            break\n        run = false\n        {launch}\n        continue"
    );
    accepted(&each.replace(&direct, &trips));
    let after = each.replace(&direct, &format!("{trips}\n    {direct}"));
    let failure = check(&after).expect_err("continue reaches a later break");
    assert!(failure.contains("exclusive reader"), "{failure}");
    accepted(&each.replace(
        &direct,
        &format!("{repeated}\n        return void\n    {direct}"),
    ));
    for dead in ["continue", "break", "if true:\n            continue"] {
        for exit in [
            "return void",
            "if run:\n            return void\n        else:\n            return void",
        ] {
            let body = format!("{repeated}\n        {exit}\n        {dead}\n    {direct}");
            accepted(&each.replace(&direct, &body));
        }
    }
    let dead_error = each.replace(
        &direct,
        &format!("{repeated}\n        return void\n        let bad = missing_symbol\n    {direct}"),
    );
    let diagnostic = check(&dead_error).expect_err("dead statements still require type checking");
    assert!(diagnostic.contains("missing_symbol"), "{diagnostic}");
    for invalid in [
        format!("{branch}\n    {direct}"),
        format!("if true:\n        {launch}\n    {direct}"),
        format!("let pending = {dispatch}\n    propagate await pending"),
        format!("let clients = start propagate {dispatch}\n    {direct}\n    await clients"),
        format!(
            "let clients = start propagate {dispatch}\n    for await other in propagate listener.connections:\n        break\n    await clients"
        ),
    ] {
        check(&each.replace(&direct, &invalid)).expect_err("exclusive dispatch must stay scoped");
    }
}
