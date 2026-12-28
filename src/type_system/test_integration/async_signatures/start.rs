//! Starting a child and observing it are separate error-checking boundaries.
use super::{accepted, check};

fn worker_accessors() {
    use super::{TypeChecker, parse_pipeline};
    let cached = include_str!("../../../../test-projects/async-threaded/negative/cached.op");
    let caller = include_str!("../../../../test-projects/async-threaded/negative/imported.op");
    let library = cached.replace("await threaded wrapper()", "wrapper()");
    for direct in [false, true] {
        let source = if direct {
            library.replace("cached: f(): int64 = safe", "cached = f(): int64 => safe()")
        } else {
            library.clone()
        };
        let mut provider = TypeChecker::new();
        provider.set_current_module_path("pkg/cached.op".to_owned());
        provider
            .type_check_program(&parse_pipeline(&source))
            .expect("checked provider");
        let mut view = provider
            .module_interface("pkg/cached.op")
            .expect("interface");
        for submission in [
            caller.to_owned(),
            caller.replace("threaded run()", "threaded wrapper()"),
        ] {
            let mut checker = TypeChecker::new();
            view.module_path = "pkg/cached.op".to_owned();
            checker.register_module_interface(view.clone());
            view.module_path = "./cached".to_owned();
            checker.register_module_interface(view.clone());
            let result = checker.type_check_program(&parse_pipeline(&submission));
            if direct {
                result.expect("renamed direct function");
            } else {
                let errors = result.expect_err("worker must not read imported callable caches");
                assert!(
                    format!("{errors:?}").contains("cannot verify worker isolation"),
                    "{errors:?}"
                );
            }
        }
    }
    let error = check(cached).expect_err("worker must not read local callable caches");
    assert!(error.contains("cannot verify worker isolation"), "{error}");
}

fn imported_blocking_capability() {
    use super::{TypeChecker, parse_pipeline};
    let library = include_str!("../../../../test-projects/async-run-blocking/src/legacy.op");
    let mut provider = TypeChecker::new();
    provider.set_current_module_path("pkg/legacy.op".to_owned());
    provider
        .type_check_program(&parse_pipeline(&format!(
            "{library}\nentry main = f() =>\n    return void\n"
        )))
        .expect("checked provider");
    let mut view = provider
        .module_interface("pkg/legacy.op")
        .expect("interface");
    let mut checker = TypeChecker::new();
    checker.register_module_interface(view.clone());
    view.module_path = "./legacy".to_owned();
    checker.register_module_interface(view);
    let caller = "import legacy from ./legacy\nimport timeout from standard.async\nentry main = async f(): void errors TimeoutError, InvalidDurationError =>\n    propagate await timeout(legacy(1), 10)\n    return void\n";
    let errors = checker
        .type_check_program(&parse_pipeline(caller))
        .expect_err("import lost stop capability");
    assert!(
        format!("{errors:?}").contains("legacy -> run_blocking -> wait_legacy -> sleep_ms_sync"),
        "{errors:?}"
    );
}

fn blocking_capability() {
    imported_blocking_capability();
    let source = include_str!("../../../../test-projects/async-run-blocking/negative/deadline.op");
    for (call, path) in [
        (
            "submit(1)",
            "submit -> run_blocking -> legacy -> sleep_ms_sync",
        ),
        (
            "run_blocking(sleep_ms_sync, 1)",
            "run_blocking -> sleep_ms_sync",
        ),
    ] {
        let operation = source.replace("submit(1)", call);
        let rejection = check(&operation).expect_err("uninterruptible call admitted");
        assert!(rejection.contains(path), "{rejection}");
        accepted(&operation.replace("timeout(request, 10)", "request"));
    }
    let cpu = source.replace("run_blocking(legacy, ms)", "threaded legacy(ms)");
    let rejection = check(&cpu).expect_err("legacy call on the CPU pool");
    assert!(
        rejection.contains("cannot verify worker isolation"),
        "{rejection}"
    );
}

/// Provider-local callbacks and native sites must survive linking with their identities.
fn imported_process_witness(source: &str, path: &str, reason: &str) {
    use super::{TypeChecker, parse_pipeline};
    let (library, entry) = source
        .split_once("## Description:")
        .expect("entry documentation");
    let library = library.replace("let entry_work", "## Description: Isolated candidate checked in its own source module. ##\npublic let entry_work");
    let mut provider = TypeChecker::new();
    provider.set_current_module_path("deps/child.op".to_owned());
    provider
        .type_check_program(&parse_pipeline(&format!(
            "{library}\nentry main = f(): void => return void\n"
        )))
        .expect("ordinary provider is legal");
    let mut interface = provider
        .module_interface("deps/child.op")
        .expect("provider interface");
    let mut checker = TypeChecker::new();
    checker.register_module_interface(interface.clone());
    interface.module_path = "./child".to_owned();
    checker.register_module_interface(interface);
    let errors = checker
        .type_check_program(&parse_pipeline(&format!(
            "import entry_work from ./child\n## Description:{entry}"
        )))
        .expect_err("isolation must not hide provider effects");
    let rejection = format!("{errors:?}");
    assert!(
        rejection.contains(path) && rejection.contains(reason),
        "{rejection}"
    );
}

fn process_boundaries() {
    let source = include_str!("../../../../test-projects/async-isolated/negative/branch.op");
    let error = check(source).expect_err("branch reads a global");
    assert!(
        error.contains("entry_work -> read -> hidden") && error.contains("parent state"),
        "{error}"
    );
    for (fixture, path, reason) in [
        (
            include_str!("../../../../test-projects/async-isolated/negative/nested_callback.op"),
            "entry_work -> invoke -> launch -> isolated leaf",
            "nested isolation is not supported",
        ),
        (
            include_str!("../../../../test-projects/async-isolated/negative/unknown_native.op"),
            "entry_work -> render -> int64_to_string",
            "no verified no-spawn contract",
        ),
        (
            include_str!("../../../../test-projects/async-isolated/negative/native_callback.op"),
            "entry_work -> invoke -> int64_to_string",
            "no verified no-spawn contract",
        ),
        (
            include_str!("../../../../test-projects/async-isolated/negative/sink_callback.op"),
            "entry_work -> invoke -> println",
            "no verified no-spawn contract",
        ),
        (
            include_str!("../../../../test-projects/async-isolated/negative/async_native.op"),
            "entry_work -> wait -> sleep_ms",
            "no verified no-spawn contract",
        ),
    ] {
        let rejection = check(fixture).expect_err("unsafe child entry must not be admitted");
        assert!(
            rejection.contains(path) && rejection.contains(reason),
            "{rejection}"
        );
        imported_process_witness(fixture, path, reason);
    }
    imported_process_witness(source, "entry_work -> read -> hidden", "parent state");
    let local = source.replace("return hidden", "return 'local'");
    accepted(&local);
    let checked = local.replace(
        "guard await isolated entry_work(false) into _text else failure =>\n        return void",
        "let _text = propagate await isolated entry_work(false)",
    );
    let names = [
        "ProcessCommunicationError",
        "ProcessLaunchError",
        "ProcessTransferError",
        "ProcessUnexpectedExitError",
    ];
    let declare = |errors: &[&str]| {
        checked.replace("void =>", &format!("void errors {} =>", errors.join(", ")))
    };
    accepted(&declare(&names));
    for name in names {
        let remaining = names
            .into_iter()
            .filter(|&other| other != name)
            .collect::<Vec<_>>();
        let uncovered = check(&declare(&remaining)).expect_err("unhandled process failure");
        assert!(uncovered.contains(name), "{uncovered}");
    }
}

/// The diagnostic can instantiate both local and imported field schemas.
fn nominal_builder_boundaries() {
    use super::{TypeChecker, parse_pipeline};
    let wrapper =
        include_str!("../../../../test-projects/async-threaded/negative/wrapper.types.op");
    let nominal =
        include_str!("../../../../test-projects/async-threaded/negative/nominal_builder.op");
    let local = nominal.replace("import type Wrapper from ./wrapper.types", wrapper);
    let local_rejection = check(&local).expect_err("a nested nominal does not transfer a builder");

    let mut provider = TypeChecker::new();
    provider
        .type_check_program(&parse_pipeline(&format!(
            "{wrapper}\nentry main = f(): void => return void\n"
        )))
        .expect("check the nominal layout");
    let mut interface = provider
        .module_interface("__main__")
        .expect("type provider interface");
    interface.module_path = "./wrapper.types".to_owned();
    let mut generic = TypeChecker::new();
    generic.register_module_interface(interface.clone());
    let source =
        include_str!("../../../../test-projects/async-threaded/negative/generic_wrapper.op");
    let unsupported = generic
        .type_check_program(&parse_pipeline(source))
        .expect_err("generic wrapper is not a worker packet");
    assert!(
        format!("{unsupported:?}").contains("cannot transfer"),
        "{unsupported:?}"
    );
    let mut consumer = TypeChecker::new();
    consumer.register_module_interface(interface);
    let imported_rejection = consumer
        .type_check_program(&parse_pipeline(nominal))
        .expect_err("a nested imported nominal does not transfer a builder");
    for rejection in [local_rejection, format!("{imported_rejection:?}")] {
        assert!(
            rejection.contains("compute -> argument 1.value.value")
                && rejection.contains("StringBuilder"),
            "{rejection}"
        );
    }
}

fn worker_boundaries() {
    process_boundaries();
    nominal_builder_boundaries();
    worker_accessors();
    blocking_capability();
    let template =
        include_str!("../../../../test-projects/async-run-blocking/negative/template.op");
    let failure = check(template).expect_err("a result bound cannot emit a blocking target");
    assert!(
        failure.contains("run_blocking requires a concrete"),
        "{failure}"
    );
    let cause = include_str!("../../../../test-projects/async-threaded/negative/cause.op").replace(
        "import PriorError from ./prior.types",
        include_str!("../../../../test-projects/async-threaded/negative/prior.types.op"),
    );
    for source in [
        cause.as_str(),
        include_str!("../../../../test-projects/async-threaded/negative/alias.op"),
        include_str!("../../../../test-projects/async-threaded/negative/global.op"),
        include_str!("../../../../test-projects/async-threaded/negative/closure.op"),
        include_str!("../../../../test-projects/async-threaded/negative/native.op"),
    ] {
        let error = check(source).expect_err("worker sharing must be rejected");
        assert!(error.contains("cannot verify worker isolation"), "{error}");
    }
    let policy = include_str!("../../../../test-projects/async-threaded/negative/policy.op");
    for (source, reason) in [
        (
            include_str!("../../../../test-projects/async-threaded/negative/async.op"),
            "synchronous call",
        ),
        (
            include_str!("../../../../test-projects/async-threaded/negative/builder.op"),
            "StringBuilder",
        ),
        (policy, "requires a policy"),
    ] {
        let error = check(source).expect_err("invalid worker boundary");
        assert!(error.contains(reason), "{error}");
    }
    for (source, path, reason) in [
        (
            include_str!("../../../../test-projects/async-threaded/negative/product_builder.op"),
            "compute -> argument 1.second.first",
            "StringBuilder",
        ),
        (
            include_str!("../../../../test-projects/async-threaded/negative/global_builder.op"),
            "compute -> read_builder -> hidden_builder",
            "parent state",
        ),
    ] {
        let rejection = check(source).expect_err("builder cannot enter worker work");
        assert!(
            rejection.contains(path) && rejection.contains(reason),
            "{rejection}"
        );
    }
    accepted(&policy.replace("start threaded", "start independent threaded"));
    accepted(include_str!(
        "../../../../test-projects/async-threaded/src/main.op"
    ));
}

fn branch_writebacks() {
    let branches = include_str!("../../../../test-projects/async-blocking-skipped-write/src/main.op").replace(
        "false and replace(mutable ref render)",
        "if true:\n        render = display\n        1\n    else:\n        render = silent\n        2",
    );
    let error = check(&branches).expect_err("preserve either arm's writeback");
    assert!(error.contains("main -> display -> print"), "{error}");
    accepted(&branches.replace("render = display", "render = silent"));
    let (prefix, _) = branches
        .split_once("    let ignored")
        .expect("branch fixture");
    let exits = format!(
        "{prefix}    loop =>
        let _ignored = if true:
            render = display
            break
        else:
            render = silent
        render('safe')
        break
    return void
"
    );
    accepted(&exits);
}

pub(super) fn nested_discard() {
    branch_writebacks();
    let factory = include_str!("../../../../test-projects/async-discard-nested/src/factory.op");
    let source = |body: &str| {
        format!(
            "import yield_now, timeout, all from standard.async\n{factory}\nentry main = async f(): void =>\n    let work = yield_now()\n    {body}\n    return void\n"
        )
    };
    for body in [
        "discard_promise(consume(work))",
        "let pending = consume(work)\n    let moved = pending\n    discard_promise(moved)",
        "abandon(prepare(work))",
        "let wrap = prepare\n    discard_promise(timeout(wrap(work), 10))",
        "discard_promise(all([prepare(work)]))",
        "let selected = if true:\n        let left = prepare\n        left\n    else:\n        let right = prepare\n        right\n    discard_promise(selected(work))",
    ] {
        let error = check(&source(body)).expect_err("must preserve captured observation");
        assert!(
            error.contains("cannot erase a nested promise"),
            "{body}: {error}"
        );
    }
    let nested_arm = source("let selected = if false:\n        forward\n    else if true:\n        prepare\n    else:\n        forward\n    discard_promise(selected(work))").replace("entry main", "let forward = f(job: Promise<void>): Promise<void> =>\n    return job\n\nentry main");
    let error = check(&nested_arm).expect_err("nested conditional retains every factory");
    assert!(error.contains("cannot erase a nested promise"), "{error}");
    accepted(&source("await prepare(work)\n    abandon(yield_now())"));
    accepted(&source("discard_promise(all([work]))"));
    let initializer = source("discard_promise(work)").replace(
        "entry main",
        "let _ignored = discard_promise(prepare(yield_now()))\n\nentry main",
    );
    assert!(
        check(&initializer)
            .unwrap_err()
            .contains("cannot erase a nested promise")
    );
    let returned = source("let nested = await make()\n    discard_promise(nested)")
        .replace("    let work = yield_now()", "")
        .replace(
            "entry main",
            "let make = async f(): Promise<void> =>\n    return consume(yield_now())\n\nentry main",
        );
    assert!(
        check(&returned)
            .unwrap_err()
            .contains("cannot erase a nested promise")
    );
    accepted(&returned.replace("let nested = await make()", "let nested = make()"));
}

fn check_loop_transfers() {
    let once = include_str!("../../../../test-projects/async-break-once/src/main.op");
    accepted(once);
    let divergent = once.replace("loop =>\n        await running\n        break", "let _result = true or loop =>\n        await yield_now()\n        continue\n        break result: false");
    let live = check(&divergent).expect_err("short circuit can skip a diverging expression");
    assert!(live.contains("running"), "{live}");
    accepted(&once.replace("loop =>", "while true:"));
    accepted(&once.replace("loop =>", "while ((true)):"));
    accepted(
        &once
            .replace("loop =>", "let _result = loop =>")
            .replace("        break", "        break result: 3"),
    );
    accepted(&once.replace(
        "        await running",
        "        loop =>\n            await running\n            break",
    ));
    accepted(&once.replace(
        "        await running",
        "        if true:\n            await running\n            break\n        await running",
    ));
    for invalid in [
        once.replace("break", "continue"),
        once.replace("    return void", "    await running\n    return void"),
        once.replace(
            "        await running",
            "        if true:\n            break\n        await running",
        ),
        once.replace(
            "        await running",
            "        let other = yield_now()\n        await running",
        ),
        once.replace("loop =>", "for _item in [1, 2]:"),
        once.replace("loop =>", "while false:"),
    ] {
        let error = check(&invalid).expect_err("inconsistent loop transfer");
        assert!(
            error.contains("running") || error.contains("other"),
            "{error}"
        );
    }
}

#[test]
fn start_requires_both_fixes_at_admission_for_direct_and_named_work() {
    worker_boundaries();
    check_loop_transfers();
    check_conditional_transfer();
    let named = include_str!("../../../../test-projects/async-start-policy/src/main.op");
    let direct = named
        .replace("    let pending = sleep_ms(1)\n", "")
        .replace("start pending", "start sleep_ms(1)");
    for source in [named, &direct] {
        let error = check(source).expect_err("unqualified fallible start");
        assert!(
            error.contains("start independent") && error.contains("start propagate"),
            "{error}"
        );
        accepted(&source.replace("start ", "start independent "));
        accepted(
            &source
                .replace("start ", "start propagate ")
                .replace("propagate await running", "await running"),
        );
    }
}

fn check_conditional_transfer() {
    let source = include_str!("../../../../test-projects/async-conditional-owner/src/main.op");
    accepted(source);
    let started = source
        .replace("= produce('first", "= start produce('first")
        .replace("        produce('second", "        start produce('second");
    for program in [started.clone(), started.replace("        let local = start produce('first {1}')\n        await yield_now()\n        local", "        start produce('first {1}')")] {
        let error = check(&program).expect_err("branch-local start cannot escape");
        assert!(error.contains("started handle cannot escape"), "{error}");
    }
    let existing = source
        .replace(
            "    let pending = if flag:",
            "    let running = start produce('outer')\n    let pending = if flag:",
        )
        .replace(
            "        let local = produce('first {1}')",
            "        let local = running",
        )
        .replace("        produce('second {2}')", "        running");
    accepted(&existing);
    let unused = check(&source.replace("return await pending", "return 'unused'"))
        .expect_err("conditional origins");
    for site in [
        "created at line 9",
        "first moved at line 11",
        "created at line 13",
    ] {
        assert!(unused.contains(site), "{site}: {unused}");
    }
    for abandoned in [
        source.replace("return await pending", "return 'unused'"),
        source.replace(
            "        local\n",
            "        local\n        produce('other')\n",
        ),
    ] {
        let error = check(&abandoned).expect_err("only the final expression transfers");
        assert!(error.contains("unobserved promise"), "{error}");
    }
}

#[test]
fn missing_supervised_leaf_is_attributed_to_start_not_observation() {
    let source = "import sleep_ms from standard.async
import string_to_int64 from standard
let read = async f(): int64 errors InvalidDurationError, ParseError =>
    propagate await sleep_ms(10)
    return propagate string_to_int64('bad')
##
  Description: The parent handles only timer failures.
##
entry main = async f(): void errors InvalidDurationError =>
    let named = read()
    let running = start propagate named
    let _value = await running
    return void
";
    let error = check(source).expect_err("missing ParseError");
    let start = source.find("start propagate").expect("start site");
    assert!(
        error.contains("ParseError") && error.contains(&format!("SourceOffset({start})")),
        "{error}"
    );
    accepted(&source.replace(
        "void errors InvalidDurationError",
        "void errors InvalidDurationError, ParseError",
    ));
}
