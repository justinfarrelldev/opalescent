//! An exported type is not proof that its executable body was checked.
use super::{TypeChecker, parse_pipeline};
use crate::type_system::ModuleInterface;
use crate::type_system::errors::{TypeError, capability::CapabilityError};

pub(super) fn random_sources() {
    // The signed 64-bit spelling is exported only by math, below.
    for width in [
        "int8", "int16", "int32", "uint8", "uint16", "uint32", "uint64",
    ] {
        let name = format!("random_{width}");
        let program = format!(
            "entry main = async f(): void =>\n    let _value = {name}(1 as {width}, 5 as {width})\n    return void\n"
        );
        super::accepted(&program.replace("async f", "f"));
        let error = super::check(&program).expect_err(&name);
        assert!(error.contains(&format!("`{name}` can block")), "{error}");
    }
    for export in ["random_int32", "random_int64"] {
        let program = format!(
            "import {export} as choose from math\nentry main = async f(): void =>\n    let _value = choose(1, 5)\n    return void\n"
        );
        super::accepted(&program.replace("async f", "f"));
        let error = super::check(&program).expect_err("aliased math RNG must not block");
        assert!(error.contains(&format!("`{export}` can block")), "{error}");
    }
}

fn root_callback_admission() {
    let original = include_str!("../../../../test-projects/async-sync-callback/src/main.op");
    let subject = "let answer = await invoke(render, 'value {42}')";
    for observation in ["await pending", "await started"] {
        let admission = if observation == "await started" {
            "let started = start pending\n    "
        } else {
            ""
        };
        let code = original.replace(subject, &format!("let selected = render\n    let pending = invoke(selected, 'value {{42}}')\n    {admission}let answer = {observation}"));
        let mut checker = TypeChecker::new();
        checker
            .type_check_program(&parse_pipeline(&code))
            .expect("pure activation");
        assert!(checker.scheduler_helpers()["__main__"].contains("render"));
        let blocked = code.replace("return 'kept", "print(text)\n    return 'kept");
        let updated = blocked.replace("let selected = render", "let mutable pair = new Pair:\n        first: 'name'\n        second: f(value: string): string => value\n    pair.second = render\n    let selected = pair.second");
        let changed = super::check(&updated).expect_err("scheduled replacement blocks");
        assert!(
            changed.contains("main -> invoke -> render -> print"),
            "{changed}"
        );
        let error = super::check(&blocked).expect_err("scheduled callback blocks");
        assert!(
            error.contains("main -> invoke -> render -> print"),
            "{error}"
        );
    }
    let inactive = original
        .replace("import yield_now", "import discard_promise, yield_now")
        .replace(
            subject,
            "discard_promise(invoke(render, 'not called'))\n    let answer = 'kept value 42'",
        )
        .replace("return 'kept", "print(text)\n    return 'kept");
    super::accepted(&inactive);
}

pub(super) fn scheduler_tracks_zipped_callbacks() {
    root_callback_admission();
    let source = include_str!("../../../../test-projects/async-blocking-zip/src/main.op");
    let helper = source.replace("##\n  Description:", "let invoke = f(item: Pair<string, f(string): void>): void =>\n    let render = item.second\n    render('blocked')\n    return void\n\n##\n  Description:")
        .replace("let both = choices.zip(safe)", "let tags = ['tag']\n    let both = tags.zip(choices)")
        .replace("let render = pair.first\n        render('blocked')", "invoke(pair)");
    super::accepted(&helper.replace("tags.zip(choices)", "tags.zip(safe)"));
    let blocked = super::check(&helper).expect_err("Pair parameter invokes the blocking field");
    assert!(blocked.contains("invoke -> display -> print"), "{blocked}");
    let forwarded = helper.replace("##\n  Description:", "let forward = f(cb: f(string): void): void =>\n    let tags = ['tag']\n    let choices = [cb]\n    let both = tags.zip(choices)\n    for pair in both:\n        invoke(pair)\n    return void\n\n##\n  Description:")
        .replace("    let choices = [display]\n    let safe = [ignore]\n    let tags = ['tag']\n    let both = tags.zip(choices)\n    for pair in both:\n        invoke(pair)", "    forward(display)");
    super::accepted(&forwarded.replace("forward(display)", "forward(ignore)"));
    let via_formal = super::check(&forwarded).expect_err("selected field reads a captured formal");
    assert!(
        via_formal.contains("forward -> invoke -> display -> print"),
        "{via_formal}"
    );
    for program in [
        source.to_owned(),
        source
            .replace(
                "let both = choices.zip(safe)",
                "let nested = choices.zip(safe)\n    let both = nested.zip(safe)",
            )
            .replace(
                "let render = pair.first",
                "let inner = pair.first\n        let render = inner.first",
            ),
        source
            .replace("pair.first", "pair.second")
            .replace("choices.zip(safe)", "safe.zip(choices)"),
    ] {
        let errors = super::check(&program).expect_err("zipped blocking callback");
        assert!(errors.contains("display -> print"), "{errors}");
        let swapped = if program.contains("pair.second") {
            program.replace("safe.zip(choices)", "choices.zip(safe)")
        } else {
            program.replace("choices.zip(safe)", "safe.zip(choices)")
        };
        super::accepted(&swapped);
    }
    let async_pair = "import print_text_async from standard.async\nimport timeout from standard.async\nimport type StdoutWriteErrors from standard.errors\n\nlet deliver = async f(text: string): void errors StdoutWriteErrors =>\n    propagate await print_text_async(text)\n    return void\n\nlet skip = async f(_text: string): void errors StdoutWriteErrors =>\n    return void\n\nentry main = async f(): void =>\n    let left = [deliver]\n    let right = [skip]\n    let choices = left.zip(right)\n    for pair in choices:\n        let send = pair.first\n        guard await timeout(send('late'), 5) else err =>\n            return void\n    return void\n";
    let errors = super::check(async_pair).expect_err("deadline on zipped writer");
    assert!(errors.contains("deliver -> print_text_async"), "{errors}");
    super::accepted(&async_pair.replace("pair.first", "pair.second"));
    let weak_sync = include_str!("../../../../test-projects/async-blocking-weak/src/main.op");
    super::accepted(&weak_sync.replace("pair.second", "pair.first"));
    let blocking = super::check(weak_sync).expect_err("upgraded alias reaches blocking callback");
    assert!(blocking.contains("display -> print"), "{blocking}");
    let shadowed = weak_sync.replace("##\n  Description:", "let choose_second = f(_left: f(string): void, right: f(string): void): f(string): void =>\n    return right\n\n##\n  Description:")
        .replace("let render = pair.second", "let observe = choose_second\n        let render = observe(pair.first, pair.second)");
    super::accepted(&shadowed.replace("safe.zip(unsafe)", "unsafe.zip(safe)"));
    let shadow = super::check(&shadowed).expect_err("local factory replaces the observer import");
    assert!(shadow.contains("display -> print"), "{shadow}");
    let weak = format!("import weak_ref from standard\n{async_pair}")
        .replace("for pair in choices:", "let observer = weak_ref(choices)\n    guard observer into live else _expired =>\n        return void\n    for pair in live:")
        .replace("            return void\n    return void", "            return void\n    let _keep_alive = choices.length\n    return void");
    super::accepted(&weak.replace("pair.first", "pair.second"));
    let deadline = super::check(&weak).expect_err("upgraded writer cannot run under timeout");
    assert!(
        deadline.contains("deliver -> print_text_async"),
        "{deadline}"
    );
}

fn provider(body: &str, valid: bool) -> ModuleInterface {
    let source = format!(
        "public work = f(): int64 =>\n    {body}\n\nentry main = f(): void =>\n    return void\n"
    );
    let mut checker = TypeChecker::new();
    checker.set_current_module_path("./work".to_owned());
    let result = checker.type_check_program(&parse_pipeline(&source));
    assert_eq!(result.is_ok(), valid, "{result:?}");
    checker
        .module_interface("./work")
        .expect("public signature")
}

fn admission(view: ModuleInterface) -> Result<(), String> {
    let mut checker = TypeChecker::new();
    checker.register_module_interface(view);
    let caller = "import work as run from ./work
import timeout from standard.async
let invoke = f(callback: f(): int64): int64 => callback()
let compute = async f(): int64 => invoke(run)
let prepare = f(): Promise<int64> => compute()
entry main = async f(): void =>
    let pending = prepare()
    guard await timeout(pending, 5) into _result else err =>
        return void
    return void
";
    checker
        .type_check_program(&parse_pipeline(caller))
        .map_err(|errors| format!("{errors:?}"))
}

fn composite_admission(body: &str) -> Result<(), String> {
    let source = format!("import all, race, first_success, all_settled, map_concurrent, discard_promise, print_text_async, timeout from standard.async
import type StdoutWriteErrors from standard.errors
let deliver = async f(text: string): void errors StdoutWriteErrors =>
    propagate await print_text_async(text)
    return void
let quiet = async f(_text: string): void errors StdoutWriteErrors =>
    return void
let prepare = async f(): Promise<void errors StdoutWriteErrors> =>
    return deliver('one')
let work = async f(): void errors StdoutWriteErrors =>
    {body}
    return void
entry main = async f(): void =>
    guard await timeout(work(), 5) else _err =>
        return void
    return void
");
    TypeChecker::new()
        .type_check_program(&parse_pipeline(&source))
        .map_err(|errors| format!("{errors:?}"))
}

#[test]
fn deadline_tracks_the_operation_returned_by_an_await() {
    for prepare in [
        "let pending = await prepare()",
        "let started = start prepare()\n    let pending = await started",
    ] {
        let prefix = format!("{prepare}\n    ");
        composite_admission(&format!("{prefix}discard_promise(pending)"))
            .expect("a returned operation is still cold");
        for activation in [
            "propagate await pending",
            "let reports = await all_settled([pending])\n    for item in reports:\n        guard item else _err =>\n            continue",
        ] {
            let errors = composite_admission(&format!("{prefix}{activation}"))
                .expect_err("await activates the returned operation");
            assert!(
                errors.contains("work -> prepare -> deliver -> print_text_async"),
                "{errors}"
            );
        }
    }
}

fn check_constructed_callbacks() {
    let updated = "let mutable pair = new Pair:\n        first: quiet\n        second: quiet\n    pair.second = deliver\n    let chosen = pair.second\n    propagate await chosen('selected')";
    let replaced = composite_admission(updated).expect_err("field write updates callback");
    assert!(
        replaced.contains("deliver -> print_text_async"),
        "{replaced}"
    );
    for safe in [
        updated.replace("chosen = pair.second", "chosen = pair.first"),
        updated.replace("let chosen", "pair.second = quiet\n    let chosen"),
    ] {
        assert_eq!(composite_admission(&safe), Ok(()), "{safe}");
    }
    let sibling = updated
        .replace("first: quiet", "first: deliver")
        .replace("pair.second = deliver", "pair.second = quiet")
        .replace("chosen = pair.second", "chosen = pair.first");
    assert!(
        composite_admission(&sibling)
            .expect_err("sibling unchanged")
            .contains("deliver -> print_text_async")
    );
    let constructed = "let pair = new Pair:\n        second: deliver\n        first: quiet\n    let chosen = pair.second\n    propagate await chosen('selected')";
    let shadowed = "let chosen = deliver\n    let choices = [quiet]\n    let pair = new Pair:\n        second: chosen\n        first: (guard choices.at(0) into chosen else quiet)\n    let call = pair.second\n    propagate await call('selected')";
    let captured = composite_admission(shadowed).expect_err("field read before later shadow");
    assert!(
        captured.contains("deliver -> print_text_async"),
        "{captured}"
    );
    let errors = composite_admission(constructed).expect_err("constructor callback activated");
    assert!(errors.contains("deliver -> print_text_async"), "{errors}");
    assert_eq!(
        composite_admission(&constructed.replace("pair.second", "pair.first")),
        Ok(())
    );
}

#[test]
fn deadlines_follow_activated_composite_operations() {
    check_bound_guard_fallback();
    check_constructed_callbacks();
    for body in [
        "let _reports = await all_settled([print_text_async('one')])",
        "let output = deliver\n    let choices = [quiet]\n    let _reports = await all_settled(if false:\n        [(guard choices.at(0) into output else quiet)('fallback')]\n    else:\n        [output('unsafe')]\n    )",
        "let _reports = await map_concurrent(['one'], 1, print_text_async)",
        "let _reports = await all_settled([deliver('one')])",
        "let _reports = await all_settled(if true:\n        [deliver('one')]\n        # Keep the provider visible\n    else:\n        []\n    )",
        "let _reports = await map_concurrent(['one'], 1, deliver)",
        "defer propagate await deliver('one')",
        "defer propagate await print_text_async('one')",
        "let _running = start propagate deliver('one')\n    await _running",
    ] {
        let errors = composite_admission(body).expect_err(body);
        assert!(
            errors.contains("deadline reaches uninterruptible native work")
                && errors.contains("print_text_async"),
            "{body}: {errors}"
        );
    }
}

fn check_bound_guard_fallback() {
    for call in [
        "propagate await all([chosen('one')])",
        "propagate await race([chosen('one')])",
        "propagate await first_success([chosen('one')])",
        "let results = await all_settled([chosen('one')])\n    for result in results:\n        guard result else _err =>\n            continue",
        "let results = await map_concurrent(['one'], 1, chosen)\n    for result in results:\n        guard result else _err =>\n            continue",
    ] {
        let check = |fallback: &str| {
            composite_admission(&format!(
                "let choices = [quiet]\n    let _selected = guard choices.at(9) into chosen else {fallback}\n    {call}"
            ))
        };
        assert_eq!(check("quiet"), Ok(()), "{call}");
        let errors = check("deliver").expect_err(call);
        assert!(
            errors.contains("deliver -> print_text_async"),
            "{call}: {errors}"
        );
    }
}

#[test]
fn deadlines_do_not_run_discarded_composite_operations() {
    for body in [
        "discard_promise(deliver('one'))",
        "discard_promise(all_settled([deliver('one')]))",
        "discard_promise(map_concurrent(['one'], 1, deliver))",
    ] {
        assert_eq!(composite_admission(body), Ok(()), "{body}");
    }
}

/// A source function named `run_blocking` is not a blocking-pool boundary.
fn deadline_remedy_uses_resolved_native_boundary() {
    let output = include_str!("../../../../test-projects/async-deadline-output/negative/remedy.op");
    let legacy = include_str!("../../../../test-projects/async-run-blocking/negative/deadline.op");
    for (source, sink, remedy) in [
        (
            output,
            "run_blocking -> print_text_async",
            "move output outside the deadline",
        ),
        (
            legacy,
            "run_blocking -> legacy -> sleep_ms_sync",
            "no trusted cancellation adapter is registered",
        ),
    ] {
        let errors = TypeChecker::new()
            .type_check_program(&parse_pipeline(source))
            .expect_err("active native work has no deadline contract");
        assert!(
            errors.iter().any(|error| {
                matches!(*error, TypeError::Capability(CapabilityError::UnsupportedDeadline {
                    ref path, ref help, ..
                }) if path.contains(sink) && help.contains(remedy))
            }),
            "expected {remedy} for {sink}: {errors:?}"
        );
    }
}

#[test]
fn output_service_is_scheduler_safe_but_not_deadline_safe() {
    deadline_remedy_uses_resolved_native_boundary();
    for (expression, boundary) in [
        ("print_text_async('test')", "print_text_async"),
        ("terminal_draw_grid_async('grid')", "terminal_draw_grid_async"),
        (
            "flush_standard_output_async()",
            "flush_standard_output_async",
        ),
        ("println_async('test')", "println_async"),
        ("print_async(3)", "print_async"),
    ] {
        for constrained in [false, true] {
            let operation = if constrained {
                "timeout(pending, 5)"
            } else {
                "pending"
            };
            let source = format!(
                "import {boundary}, timeout from standard.async
entry main = async f(): void =>
    let pending = {expression}
    guard await {operation} else err =>
        return void
    return void
"
            );
            let result = TypeChecker::new().type_check_program(&parse_pipeline(&source));
            if constrained {
                let errors = result.expect_err("an active write may never finish");
                let message = format!("{errors:?}");
                assert!(
                    message.contains("deadline reaches uninterruptible native work")
                        && message.contains(boundary),
                    "{message}"
                );
            } else {
                result.expect("ordinary output joins in-flight work");
            }
        }
    }
}

#[test]
fn deadline_proof_follows_named_cold_factory_and_called_formals() {
    let safe = provider("return 42", true);
    admission(safe.clone()).expect("all code is checked");
    let mut unknown = safe;
    unknown.effects = None;
    let missing = admission(unknown).expect_err("missing proof at deadline");
    assert!(
        missing.contains("deadline cannot verify cancellation")
            && missing.contains("prepare -> compute -> invoke -> ./work::work"),
        "{missing}"
    );
    let blocked = admission(provider("print('blocking')\n    return 42", true))
        .expect_err("uninterruptible native output");
    assert!(
        blocked.contains("deadline reaches uninterruptible native work")
            && blocked.contains("prepare -> compute -> invoke -> work -> print")
            && blocked.contains("print_async"),
        "{blocked}"
    );
}

#[test]
fn imported_deadline_uses_local_span_and_only_follows_executed_work() {
    let helper = "import timeout from standard.async
public bound = async f(input: Promise<int64>): int64 =>
    let moved = input
    guard await timeout(moved, 4) into value else err =>
        return 0
    return value

entry main = f(): void => return void
";
    let mut dependency = TypeChecker::new();
    dependency.set_current_module_path("./helper".to_owned());
    dependency
        .type_check_program(&parse_pipeline(helper))
        .expect("helper");
    let interface = dependency.module_interface("./helper").expect("interface");
    for (body, constrained) in [("callback()", true), ("42", false)] {
        let mut checker = TypeChecker::new();
        checker.register_module_interface(interface.clone());
        let source = format!(
            "import bound from ./helper
let work = f(): int64 =>
    print('blocking')
    return 4
let compute = async f(callback: f(): int64): int64 => {body}
entry main = async f(): void =>
    let task = compute(work)
    let _result = await bound(task)
    return void
"
        );
        let result = checker.type_check_program(&parse_pipeline(&source));
        if constrained {
            let errors = result.expect_err("deadline through imported promise parameter");
            let site = source.find("bound(task)").expect("caller");
            let at_call = errors.iter().any(|error| {
                let TypeError::Capability(CapabilityError::UnsupportedDeadline {
                    reason,
                    ref path,
                    span,
                    ..
                }) = *error
                else {
                    return false;
                };
                reason.contains("deadline reaches uninterruptible native work")
                    && path.contains("compute -> work -> print")
                    && span.offset() == site
            });
            assert!(at_call, "{errors:?}");
        } else {
            result.expect("passive callback");
        }
    }
}

fn with_work(view: ModuleInterface, body: &str) -> Result<(), String> {
    let mut checker = TypeChecker::new();
    checker.register_module_interface(view);
    let source = format!("import work from ./work\nimport timeout from standard.async\n{body}\n");
    checker
        .type_check_program(&parse_pipeline(&source))
        .map_err(|errors| format!("{errors:?}"))
}

#[test]
fn async_return_of_a_passive_callback_never_demands_its_effects() {
    let mut view = provider("return 42", true);
    view.effects = None;
    with_work(
        view,
        "let echo = async f(cb: f(): int64): f(): int64 => cb
entry main = async f(): void =>
    guard await timeout(echo(work), 4) into _callback else err =>
        return void
    return void",
    )
    .expect("the returned callback is never invoked");
}

#[test]
fn deadline_follows_activation_of_a_promise_parameter() {
    for observation in [
        "return await input",
        "let task = start input\n    return await task",
    ] {
        let caller = format!(
            "let compute = async f(cb: f(): int64): int64 => cb()
let relay = async f(input: Promise<int64>): int64 =>
    {observation}
entry main = async f(): void =>
    let pending = compute(work)
    guard await timeout(relay(pending), 5) into _value else err =>
        return void
    return void"
        );
        let failure = with_work(provider("print('wait')\n    return 42", true), &caller)
            .expect_err("blocking");
        assert!(
            failure.contains("UnsupportedDeadline")
                && failure.contains("relay -> compute -> work -> print"),
            "{failure}"
        );
    }
}

#[test]
fn recursive_factory_freezes_the_callee_of_a_nullary_projection() {
    let caller = "let safe = f(): int64 => 42
let good = f(): f(): int64 => safe
let bad = f(): f(): int64 => work
let compute = async f(cb: f(): int64): int64 => cb()
let prepare = f(x: f(): f(): int64, y: f(): int64, again: boolean): Promise<int64> =>
    if again:
        return prepare(good, x(), false)
    return compute(y)
entry main = async f(): void =>
    guard await timeout(prepare(bad, safe, true), 5) into _value else err =>
        return void
    return void";
    let blocked = provider("print('wait')\n    return 42", true);
    let failure = with_work(blocked, caller).expect_err("the original factory supplies work");
    assert!(
        failure.contains("UnsupportedDeadline") && failure.contains("work -> print"),
        "{failure}"
    );
}

#[test]
fn recursive_factory_resolves_forwarded_actuals_before_rebinding() {
    let caller = "let safe = f(): int64 => 42
let passthrough = f(cb: f(): int64): f(): int64 => cb
let compute = async f(cb: f(): int64): int64 => cb()
let prepare = f(x: f(): int64, y: f(): int64, again: boolean): Promise<int64> =>
    if again:
        return prepare(safe, passthrough(x), false)
    return compute(y)
entry main = async f(): void =>
    guard await timeout(prepare(work, safe, true), 5) into _value else err =>
        return void
    return void";
    let blocked = provider("print('wait')\n    return 42", true);
    with_work(
        blocked.clone(),
        &caller.replace("passthrough(x)", "passthrough(y)"),
    )
    .expect("uninvoked x");
    let closure = caller
        .replace(
            "    if again:",
            "    let project = f(): f(): int64 => x\n    if again:",
        )
        .replace("passthrough(x)", "project()");
    let captured =
        with_work(blocked.clone(), &closure).expect_err("captured original x is invoked");
    assert!(
        captured.contains("UnsupportedDeadline") && captured.contains("work -> print"),
        "{captured}"
    );
    let failure = with_work(blocked, caller).expect_err("original x is invoked");
    assert!(
        failure.contains("UnsupportedDeadline") && failure.contains("work -> print"),
        "{failure}"
    );
}

#[test]
fn independent_applications_of_one_projection_do_not_share_arguments() {
    let caller = "let safe = f(): int64 => 42
let identity = f<T>(cb: T): T => cb
let first = f(x: f(): int64, y: f(): int64): f(): int64 => x
let second = f(x: f(): int64, y: f(): int64): f(): int64 => y
let compute = async f(cb: f(): int64): int64 => cb()
let stage = f<T>(x: T, y: T, choose: f(T, T): T): T => choose(identity(x), y)
entry main = async f(): void =>
    guard await timeout(compute(stage(work, stage(safe, safe, first), second)), 5) into _value else err =>
        return void
    return void";
    let blocked = provider("print('wait')\n    return 42", true);
    with_work(blocked.clone(), caller).expect("only safe executes");
    let redirect = caller.replace("entry main", "let redirect = f(x: f(): int64, y: f(): int64): f(): int64 => stage(y, y, first)\nentry main").replace("stage(work, stage(safe, safe, first), second)", "stage(work, safe, redirect)");
    with_work(blocked.clone(), &redirect).expect("unused redirect parameter is not an ancestor");
    with_work(
        blocked.clone(),
        &redirect.replace("stage(y, y, first)", "stage(y, x, first)"),
    )
    .expect("unselected sibling parameter is not an ancestor");
    let closure = redirect.replace(
        "=> stage(y, y, first)",
        "=>\n    let nested = f(): f(): int64 => stage(y, y, first)\n    return nested()",
    );
    with_work(blocked.clone(), &closure).expect("nested closure uses only y");
    let failure = with_work(blocked, &caller.replace("first), second", "first), first"))
        .expect_err("select outer x");
    assert!(failure.contains("UnsupportedDeadline"), "{failure}");
}

#[test]
fn only_reads_reach_a_lazy_initializers_blocking_helper() {
    let source = "let load = f(): int64 =>\n    print('blocking')\n    return 3\nlet cached: int64 = load()\nentry main = async f(): void =>\n    let _use = cached\n    return void\n";
    let error = super::check(source).expect_err("first read invokes the initializer");
    assert!(error.contains("cached -> load -> print"), "{error}");
    super::accepted(&source.replace("let _use = cached", "let _use = 1"));
    super::accepted(&source.replace("let _use = cached", "let cached = 1\n    let _use = cached"));
}

#[test]
fn contextual_packet_literals_respect_sign_and_range() {
    let program = |ty: &str, expr: &str| {
        format!(
            "let small = async f(): {ty} =>\n    return {expr}\n\nentry main = async f(): void =>\n    let _n = await small()\n    return void\n"
        )
    };
    for expr in ["(42)", "+42", "+(127)", "-(128)", "-(-127)"] {
        super::accepted(&program("int8", expr));
    }
    super::accepted(&program("uint8", "+(255)"));
    for expr in ["+(128)", "-(129)", "-(-128)", "+(42 as int32)"] {
        super::check(&program("int8", expr)).expect_err(expr);
    }
    super::check(&program("uint8", "-(1)")).expect_err("negative unsigned result");
}

#[test]
fn wrappers_cannot_erase_concrete_integer_packet_widths() {
    let source = include_str!("../../../../test-projects/async-return-width/src/main.op")
        .replace("+(await narrow())", "await narrow()");
    for expr in [
        "await narrow()",
        "+(await narrow())",
        "-(await narrow())",
        "bnot (await narrow())",
        "(await narrow()) + (1 as int32)",
        "\n    let n = await narrow()\n    return n",
    ] {
        let program = source.replace("=> await narrow()", &format!("=> {expr}"));
        let diagnostic = super::check(&program).expect_err("concrete packet must not change width");
        assert!(diagnostic.contains("int64"), "{expr}: {diagnostic}");
    }
    super::accepted(&source.replace("=> await narrow()", "=> (await narrow()) as int64"));
}

#[test]
fn expression_body_must_prove_its_declared_result() {
    let invalid = provider("'not an integer'", false);
    admission(invalid).expect_err("mismatched return cannot publish a scheduler proof");
}

#[test]
fn failed_provider_check_cannot_publish_scheduler_capability() {
    admission(provider("return 42", true)).expect("checked provider");
    let failed = provider("return missing()", false);
    let error = admission(failed).expect_err("incomplete body cannot establish scheduler effects");
    assert!(error.contains("invoke -> ./work::work"), "{error}");
}

fn retry_with_builtin_print(failed: &str) {
    let mut checker = TypeChecker::new();
    checker.set_current_module_path("./work".to_owned());
    checker
        .type_check_program(&parse_pipeline(failed))
        .expect_err("unresolved call");
    let retry = "public work = f(): int64 =>\n    print('wait')\n    return 42\n\nentry main = f(): void =>\n    return void\n";
    checker
        .type_check_program(&parse_pipeline(retry))
        .expect("builtin print is in scope");
    let view = checker.module_interface("./work").expect("replacement");
    let diagnostic = admission(view).expect_err("builtin print must block scheduler admission");
    assert!(diagnostic.contains("print_async"), "{diagnostic}");
}

#[test]
fn retry_restores_the_builtin_beneath_a_failed_import_alias() {
    retry_with_builtin_print(
        "import string_length as print from standard\npublic work = f(): int64 => missing()\n",
    );
}

#[test]
fn retry_restores_the_builtin_beneath_a_failed_local_shadow() {
    retry_with_builtin_print("let print = f(s: string): void => missing()\n");
}

#[test]
fn retry_cannot_resolve_a_failed_function_inside_a_fresh_export() {
    let mut checker = TypeChecker::new();
    checker.set_current_module_path("./work".to_owned());
    let failed = "let stale = f(): int64 => missing()\n";
    checker
        .type_check_program(&parse_pipeline(failed))
        .expect_err("unresolved call");
    let retry =
        "public work = f(): int64 => stale()\n\nentry main = f(): void =>\n    return void\n";
    let errors = checker
        .type_check_program(&parse_pipeline(retry))
        .expect_err("stale is not declared in this revision");
    let diagnostic = format!("{errors:?}");
    assert!(diagnostic.contains("stale"), "{diagnostic}");
}

#[test]
fn retry_at_same_offset_cannot_certify_an_earlier_failed_export() {
    let mut checker = TypeChecker::new();
    checker.set_current_module_path("./work".to_owned());
    let failed = "public work = f(): int64 => missing()\n";
    checker
        .type_check_program(&parse_pipeline(failed))
        .expect_err("unresolved call");
    let retry = "public safe = f(): int64 => 42\n\nentry main = f(): void =>\n    return void\n";
    checker
        .type_check_program(&parse_pipeline(retry))
        .expect("valid retry");
    checker.set_current_module_path("./other".to_owned());
    let view = checker
        .module_interface("./work")
        .expect("retained dependency");
    assert!(view.exports.contains_key("safe"));
    assert!(!view.exports.contains_key("work"));
    admission(view).expect_err("failed work must not inherit safe's proof");
}

#[test]
fn reading_an_interface_cannot_recertify_replaced_exports() {
    let source = "public work = f(): int64 =>\n    print('wait')\n    return 42\n\npublic pure_work = f(): int64 => 42\n\nentry main = f(): void =>\n    return void\n";
    let mut checker = TypeChecker::new();
    checker.set_current_module_path("./work".to_owned());
    checker
        .type_check_program(&parse_pipeline(source))
        .expect("checked");
    let mut replaced = checker.module_interface("./work").expect("provider");
    let slot = replaced.exports["pure_work"].source_location;
    replaced
        .exports
        .get_mut("work")
        .expect("work")
        .source_location = slot;
    checker.register_module_interface(replaced);
    let view = checker
        .module_interface("./work")
        .expect("updated signatures");
    let error = admission(view).expect_err("getter must not bind old equations to a replacement");
    assert!(error.contains("invoke -> ./work::work"), "{error}");
}

#[test]
fn changing_only_the_export_slot_cannot_redirect_an_effect_summary() {
    let mut view = provider(
        "print('wait')\n    return 42\n\npublic pure_work = f(): int64 =>\n    return 42",
        true,
    );
    let slot = view.exports["pure_work"].source_location;
    view.exports.get_mut("work").expect("work").source_location = slot;
    let error = admission(view).expect_err("signature no longer describes the checked slot");
    assert!(error.contains("invoke -> ./work::work"), "{error}");
}

#[test]
fn a_previous_body_cannot_certify_a_replacement_with_the_same_signature() {
    let old = provider("return 42", true);
    let mut replacement = provider("print('wait')\n    return 42", true);
    let blocking = admission(replacement.clone()).expect_err("fresh blocking body");
    assert!(blocking.contains("print_async"), "{blocking}");
    replacement.effects = old.effects;
    let error =
        admission(replacement).expect_err("mismatched summary must not hide a changed body");
    assert!(error.contains("invoke -> ./work::work"), "{error}");
}
