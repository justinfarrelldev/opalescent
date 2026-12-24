//! Type-level separation of construction, execution and observation.
use super::{TypeChecker, parse_pipeline};

fn check(source: &str) -> Result<(), String> {
    let program = parse_pipeline(source);
    TypeChecker::new()
        .type_check_program(&program)
        .map_err(|errors| format!("{errors:?}"))
}

#[track_caller]
fn accepted(source: &str) {
    check(source).expect("positive control should type check");
}

#[test]
fn array_callbacks_cannot_request_addresses_of_by_value_elements() {
    for call in [
        "map(f(ref n: int64): int64 => n + 1)",
        "filter((f(mutable ref n: int64): bool => n > 0))",
        "reduce(0, f(total: int64, ref n: int64): int64 => total + n)",
        "map(increment)",
    ] {
        let source = format!(
            "let increment = f(ref n: int64): int64 => n + 1\n\nentry main = async f(): void =>\n    let numbers: int64[] = [1, 2]\n    let _result = numbers.{call}\n    return void\n"
        );
        let error = check(&source).expect_err("by-value callback cannot provide an address");
        assert!(
            error.contains("array callbacks require owned parameters"),
            "{call}: {error}"
        );
    }
}

mod acquisition;
mod batches;
mod capability;
mod loop_labels;
mod start;

#[test]
fn break_labels_distinguish_header_reads_from_definite_writes() {
    let source = include_str!("../../../test-projects/async-label-after-break/src/main.op");
    let error = check(source).expect_err("a continue changed the producer");
    assert!(error.contains("ambiguous awaited result labels"), "{error}");
    accepted(&source.replace(
        "        break",
        "        selected = original\n        break",
    ));
}

#[test]
fn aliases_cannot_erase_borrowed_callback_modes() {
    for source_value in [
        "increment",
        "(increment)",
        "(f(ref n: int64): int64 => n + 1)",
    ] {
        let source = format!(
            "let increment = f(ref n: int64): int64 => n + 1\n\nentry main = async f(): void =>\n    let alias = {source_value}\n    let numbers: int64[] = [1, 2]\n    let _result = numbers.map(alias)\n    return void\n"
        );
        let error = check(&source).expect_err("borrow mode erased through an alias");
        assert!(error.contains("borrowed parameters"), "{source}: {error}");
    }
}

#[test]
fn implicit_returns_cannot_export_an_immediate_borrow() {
    for mode in ["ref", "mutable ref"] {
        for body in ["value", "(value)", "\n        return value\n    "] {
            let source = format!(
                "entry main = async f(): void =>\n    let mutable n: int64 = 7\n    let _result = (f({mode} value: int64): int64 => {body})({mode} n)\n    return void\n"
            );
            let error = check(&source).expect_err("borrowed parameter returned directly");
            assert!(error.contains("escape through return"), "{source}: {error}");
        }
    }
}

#[test]
fn borrowed_integer_slots_do_not_undergo_value_coercions() {
    for mode in ["ref", "mutable ref"] {
        for ty in ["int32", "uint64", "int64"] {
            let source = format!(
                "entry main = async f(): void =>\n    let mutable n: {ty} = 7\n    let _result = (f({mode} value: int64): int64 => value + 1)({mode} n)\n    return void\n"
            );
            let result = check(&source);
            assert_eq!(result.is_ok(), ty == "int64", "{source}: {result:?}");
        }
    }
    accepted(
        "let add = f(value: int64): int64 => value + 1\n\nentry main = async f(): void =>\n    let n: int32 = 7\n    let _result = add(n)\n    return void\n",
    );
}

#[test]
fn immediate_callback_borrows_require_the_declared_mode() {
    for (parameter, argument, allowed) in [
        ("ref", "ref n", true),
        ("mutable ref", "mutable ref n", true),
        ("ref", "n", false),
        ("mutable ref", "ref n", false),
        ("ref", "mutable ref n", false),
    ] {
        let source = format!(
            "entry main = async f(): void =>\n    let mutable n: int64 = 7\n    let _result = (f({parameter} value: int64): int64 => value + 1)({argument})\n    return void\n"
        );
        let result = check(&source);
        assert_eq!(result.is_ok(), allowed, "{source}: {result:?}");
    }
}

#[test]
fn scheduler_reachability_tracks_callback_invocation_not_storage() {
    capability::scheduler_tracks_zipped_callbacks();
    let source = "let compute = f(): int64 =>\n    return 1\n\nlet unused = f(): int64 =>\n    return 2\n\nlet invoke = f(callback: f(): int64, ignored: f(): int64): int64 =>\n    return callback()\n\nentry main = async f(): void =>\n    let _value = invoke(compute, unused)\n    return void\n";
    let mut checker = TypeChecker::new();
    checker
        .type_check_program(&parse_pipeline(source))
        .expect("checked callback");
    let helpers = checker.scheduler_helpers();
    let local = helpers
        .get("__main__")
        .expect("local scheduler dependencies");
    assert!(
        local.contains("compute") && local.contains("invoke"),
        "{helpers:?}"
    );
    assert!(!local.contains("unused"), "{helpers:?}");
}

#[test]
fn scheduler_reachability_preserves_canonical_provider_and_private_helpers() {
    let mut provider = TypeChecker::new();
    provider.set_current_module_path("pkg/work.op".to_owned());
    let library = "let inner = f(): int64 =>
    return 7

public work = f(): int64 =>
    return inner()

entry main = f(): void =>
    return void
";
    provider
        .type_check_program(&parse_pipeline(library))
        .expect("checked provider");
    let mut view = provider
        .module_interface("pkg/work.op")
        .expect("provider interface");
    let mut caller = TypeChecker::new();
    caller.register_module_interface(view.clone());
    view.module_path = "./work".to_owned();
    caller.register_module_interface(view);
    let source = "import work as run from ./work

entry main = async f(): void =>
    let _value = run()
    return void
";
    caller
        .type_check_program(&parse_pipeline(source))
        .expect("checked alias");
    let reached = caller.scheduler_helpers();
    let names = reached.get("pkg/work.op").expect("original provider");
    assert!(
        names.contains("inner") && names.contains("work"),
        "{reached:?}"
    );
}

#[test]
fn missing_provider_effects_cannot_authorize_scheduler_execution() {
    let mut provider = TypeChecker::new();
    provider.set_current_module_path("pkg/work.op".to_owned());
    let library =
        "public work = f(): int64 =>\n    return 1\n\nentry main = f(): void =>\n    return void\n";
    provider
        .type_check_program(&parse_pipeline(library))
        .expect("checked dependency");
    let mut view = provider.module_interface("pkg/work.op").expect("interface");
    view.effects = None;
    view.module_path = "./work".to_owned();
    for (effect, invocation, reject) in [
        ("async ", "run()", true),
        ("async ", "invoke(run)", true),
        ("", "run()", false),
    ] {
        let mut caller = TypeChecker::new();
        caller.register_module_interface(view.clone());
        let source = format!(
            "import work as run from ./work\n\nlet invoke = f(callback: f(): int64): int64 =>\n    return callback()\n\nentry main = {effect}f(): void =>\n    let _value = {invocation}\n    return void\n"
        );
        let result = caller.type_check_program(&parse_pipeline(&source));
        if reject {
            let errors = result.expect_err("unverified execution");
            let text = errors.first().expect("scheduler diagnostic").to_string();
            assert!(
                text.contains("unverified scheduler") && text.contains("./work::work"),
                "{text}"
            );
            if invocation == "invoke(run)" {
                assert!(text.contains("invoke -> ./work::work"), "{text}");
            }
        } else {
            result.expect("ordinary synchronous caller");
        }
    }
}

/// Generate a fresh revision with both passive function declaration styles.
fn projection_provider() -> crate::type_system::module_resolver::ModuleInterface {
    let mut checker = TypeChecker::new();
    checker.set_current_module_path("pkg/factory.op".to_owned());
    let library = "public identity = f(callback: f(): void): f(): void => callback\npublic passive = f(): void =>\n    return void\npublic let exported = f(): void =>\n    return void\n\nentry main = f(): void =>\n    return void\n";
    checker
        .type_check_program(&parse_pipeline(library))
        .expect("factory");
    checker
        .module_interface("pkg/factory.op")
        .expect("interface")
}

#[test]
fn projected_callback_requires_revision_when_factory_or_callback_executes() {
    let original = projection_provider();
    let mut missing = original.clone();
    missing.effects = None;
    for (view, verified) in [
        (original.clone(), true),
        (missing, false),
        (projection_provider(), false),
    ] {
        for (call, invokes_factory_result) in [
            ("", false),
            ("    invoke()\n", true),
            (
                "    let mutable selected = silent\n    let mutable turn: int64 = 0\n    loop =>\n        if turn is 0:\n            selected = invoke\n            turn = 1\n            continue\n        break\n    selected()\n",
                true,
            ),
            (
                "    let mutable selected = silent\n    let safe, action = loop =>\n        let previous = selected\n        selected = invoke\n        break safe: previous, action: selected\n    safe()\n",
                false,
            ),
            (
                "    let mutable selected = silent\n    let safe, action = loop =>\n        let previous = selected\n        selected = invoke\n        break safe: previous, action: selected\n    action()\n",
                true,
            ),
            (
                "    let mutable selected = silent\n    loop =>\n        selected = invoke\n        break\n    selected()\n",
                true,
            ),
            (
                "    let mutable choices = box(invoke)\n    let action = choices.pop()\n    action()\n",
                true,
            ),
            (
                "    let safe, action = loop =>\n        break safe: silent, action: invoke\n    action()\n",
                true,
            ),
            (
                "    let safe, action = loop =>\n        break safe: silent, action: invoke\n    safe()\n",
                false,
            ),
            (
                "    let action = loop =>\n        if true:\n            break action: invoke\n        break action: silent\n    action()\n",
                true,
            ),
            (
                "    let action = loop =>\n        let inner = loop =>\n            break inner: invoke\n        break action: silent\n    action()\n",
                false,
            ),
        ] {
            for (before, after) in [
                ("let invoke = preserve(identity(silent))", ""),
                ("", "let invoke: f(): void = preserve(identity(silent))"),
                (
                    "",
                    "let invoke: f(): void = next\nlet next: f(): void = preserve(identity(silent))",
                ),
            ] {
                let mut caller = TypeChecker::new();
                caller.register_module_interface(original.clone());
                let mut alias = view.clone();
                alias.module_path = "./factory".to_owned();
                caller.register_module_interface(alias);
                let source = format!(
                    "import identity, passive, exported from ./factory\n\nlet silent = f(): void =>\n    return void\n\nlet preserve = f(callback: f(): void): f(): void => callback\n{before}\nlet box = f<T>(callback: T): T[] => [callback]\n\nentry main = async f(): void =>\n{call}    return void\n\n{after}\n"
                );
                // Reading the lazy value executes identity(silent) even if
                // its result is discarded. Passing a function reference to
                // preserve instead must still require an actual invocation.
                for (program, runs, target) in [
                    (source.clone(), !call.is_empty(), "::identity"),
                    (
                        source.replace("identity(silent)", "passive"),
                        invokes_factory_result,
                        "::passive",
                    ),
                    (
                        source.replace("identity(silent)", "exported"),
                        invokes_factory_result,
                        "::exported",
                    ),
                ] {
                    let result = caller.type_check_program(&parse_pipeline(&program));
                    if runs && !verified {
                        let errors = result.expect_err("unknown executed provider");
                        let text = errors.first().expect("diagnostic").to_string();
                        assert!(
                            text.contains("unverified scheduler") && text.contains(target),
                            "{text}"
                        );
                    } else {
                        result.expect("verified or never invoked");
                    }
                }
            }
        }
    }
}

#[test]
fn changed_provider_requires_rechecking_transitive_scheduler_callers() {
    let provider = |value: i64| {
        let mut checker = TypeChecker::new();
        checker.set_current_module_path("pkg/data.op".to_owned());
        let source = format!(
            "public value = f(): int64 =>\n    return {value}\n\nentry main = f(): void =>\n    return void\n"
        );
        checker
            .type_check_program(&parse_pipeline(&source))
            .expect("provider");
        checker.module_interface("pkg/data.op").expect("interface")
    };
    let original = provider(1);
    let replacement = provider(2);
    let mut adapter = TypeChecker::new();
    adapter.set_current_module_path("pkg/adapter.op".to_owned());
    adapter.register_module_interface(original.clone());
    let mut view = original.clone();
    view.module_path = "./data".to_owned();
    adapter.register_module_interface(view);
    let relay = "import value from ./data\n\npublic relay = f(): int64 =>\n    return value()\n\nentry main = f(): void =>\n    return void\n";
    adapter
        .type_check_program(&parse_pipeline(relay))
        .expect("adapter");
    let interface = adapter
        .module_interface("pkg/adapter.op")
        .expect("interface");
    for (dependency, changed) in [(original, false), (replacement, true)] {
        let mut caller = TypeChecker::new();
        caller.register_module_interface(dependency);
        caller.register_module_interface(interface.clone());
        let mut alias = interface.clone();
        alias.module_path = "./adapter".to_owned();
        caller.register_module_interface(alias);
        let source = "import relay from ./adapter\n\nentry main = async f(): void =>\n    let _v = relay()\n    return void\n";
        let result = caller.type_check_program(&parse_pipeline(source));
        if changed {
            let errors =
                result.expect_err("same offset and signature cannot prove identical effects");
            let text = errors.first().expect("diagnostic").to_string();
            assert!(text.contains("relay -> pkg/data.op::value"), "{text}");
        } else {
            result.expect("same checked provider");
        }
    }
}

#[test]
fn diagnostic_is_not_a_scheduler_checkpoint() {
    for (effect, body, warned) in [
        ("async ", "diagnostic('busy')", true),
        ("async ", "await yield_now()", false),
        ("async ", "break", false),
        ("async ", "while true:\n            break", true),
        ("", "diagnostic('sync')", false),
    ] {
        let source = format!(
            "import diagnostic, yield_now from standard.async\n\nentry main = {effect}f(): void =>\n    while true:\n        {body}\n    return void\n"
        );
        let mut checker = TypeChecker::new();
        checker
            .type_check_program(&parse_pipeline(&source))
            .expect("accepted program with warning checks");
        let found = checker
            .warnings()
            .iter()
            .any(|warning| warning.to_string().contains("monopolize"));
        assert_eq!(found, warned, "{body}: {:?}", checker.warnings());
    }
}

#[test]
fn blocking_console_checks_prelude_module_alias_and_terminal() {
    accepted("entry main = f(): void =>\n    let _n = random_int32(1, 5)\n    return void\n");
    for (imports, call, export) in [
        ("", "let _n = random_int32(1, 5)", "random_int32"),
        ("", "print(42)", "print"),
        (
            "import standard as io from standard",
            "io.println('test')",
            "println",
        ),
        (
            "import terminal_clear_screen_sync from standard",
            "terminal_clear_screen_sync()",
            "terminal_clear_screen_sync",
        ),
    ] {
        let source =
            format!("{imports}\n\nentry main = async f(): void =>\n    {call}\n    return void\n");
        let actual = check(&source).err().unwrap_or_default();
        assert!(
            actual.contains(&format!("`{export}` can block in async code")),
            "{call}: {actual}"
        );
        if export.starts_with("terminal") {
            assert!(
                actual.contains("outside the scheduler")
                    && !actual.contains("terminal_clear_screen_async")
            );
        }
    }
}

#[test]
fn blocking_console_reports_actual_export_and_arguments() {
    for (blocking, replacement, args) in [
        ("print", "print_async", "value"),
        ("println", "println_async", "text"),
        ("print_text_sync", "print_text_async", "text"),
        (
            "flush_standard_output_sync",
            "flush_standard_output_async",
            "",
        ),
        ("writer_write_sync", "writer_write_async", "writer, text"),
        ("writer_flush_sync", "writer_flush_async", "writer"),
    ] {
        for local in [blocking, "emit"] {
            let alias = if local == blocking { "" } else { " as emit" };
            let source = format!(
                "import {blocking}{alias} from standard\n\nlet example = async f(writer: StdoutWriter, value: int64, text: string): void =>\n    {local}({args})\n    return void\n\nentry main = f(): void =>\n    return void\n"
            );
            let actual = check(&source).err().unwrap_or_default();
            assert!(
                actual.contains(&format!(
                    "`{blocking}` can block in async code; use `{replacement}` instead"
                )),
                "{blocking}: {actual}"
            );
            assert!(actual.contains(&format!("import `{replacement}` from `standard.async` and use `propagate await {replacement}({args})`")), "{actual}");
        }
    }
}

#[test]
fn blocking_console_instantiates_only_executed_callbacks() {
    let source = include_str!("../../../test-projects/async-blocking-callback/src/main.op");
    for program in [
        source.to_owned(),
        source.replace("forward(selected)", "forward(display)"),
        source.replace("forward(selected)", "forward((selected))"),
    ] {
        let message = check(&program).err().unwrap_or_default();
        assert!(
            message.contains("main -> forward -> display -> print"),
            "{message}"
        );
    }
    let safe = source.replace("render('message')", "let unused = render");
    accepted(&safe);
    let distinct = format!(
        "let silent = f(text: string): void =>\n    return void\n\nlet log = f(): void =>\n    forward(display)\n    return void\n\n{}",
        source.replace("forward(selected)", "forward(silent)")
    );
    accepted(&distinct);
}

#[test]
fn missing_observation_advice_tracks_remaining_errors_and_first_move() {
    let source = include_str!("../../../test-projects/async-missing-await/src/main.op");
    let moved = source.replace(
        "let running = pending",
        "let intermediate = (pending)\n    let running = intermediate",
    );
    let error = check(&moved).err().unwrap_or_default();
    assert!(
        error.contains("created at line 7, first moved at line 8"),
        "{error}"
    );
    assert!(
        error.contains("propagate await running") && !error.contains("discard"),
        "{error}"
    );
    let supervised = moved.replace("start independent", "start propagate");
    let supervised_error = check(&supervised).err().unwrap_or_default();
    assert!(
        supervised_error.contains("`await running`") && !supervised_error.contains("guard await"),
        "{supervised_error}"
    );
    let bare = source.replace(
        "let pending = start independent sleep_ms(1)\n    let running = pending",
        "sleep_ms(1)",
    );
    let bare_error = check(&bare).err().unwrap_or_default();
    assert!(
        bare_error.contains("guard await sleep_ms(1)")
            && bare_error.contains("propagate await sleep_ms(1)"),
        "{bare_error}"
    );
}

#[test]
fn short_circuit_preserves_both_callback_states_after_the_left_operand() {
    let source = include_str!("../../../test-projects/async-blocking-skipped-write/src/main.op");
    for condition in ["false and", "true or"] {
        let skipped = source.replace("false and", condition);
        let error = check(&skipped).err().unwrap_or_default();
        assert!(error.contains("main -> display -> print"), "{error}");
        accepted(&skipped.replace(condition, "replace(mutable ref render) and"));
    }
    let evaluated = source
        .replace("render = silent", "render = display")
        .replace("mutable render = display", "mutable render = silent")
        .replace("false and", "true and");
    let error = check(&evaluated).err().unwrap_or_default();
    assert!(
        error.contains("main -> replace -> display -> print"),
        "{error}"
    );
}

#[test]
fn mutable_callback_effects_are_projected_at_exits_not_every_store() {
    let source = include_str!("../../../test-projects/async-blocking-ref-write/src/main.op");
    accepted(&source.replace("render = display", "render = display\n    render = silent"));
    accepted(&source.replace("render('blocked')", "render = silent\n    render('safe')"));
    let initially_blocking = source.replace("mutable render = silent", "mutable render = display");
    accepted(&initially_blocking.replace(
        "render = display\n    return void",
        "render = silent\n    return void",
    ));
    for program in [
        initially_blocking.replace("    render = display\n", ""),
        source.replace(
            "render = display",
            "if true:\n        render = display\n        return void\n    render = silent",
        ),
    ] {
        let error = check(&program).err().unwrap_or_default();
        assert!(error.contains("replace -> display -> print"), "{error}");
    }
}

#[test]
fn reduction_carries_callback_results_to_the_next_iteration() {
    let source = include_str!("../../../test-projects/async-blocking-reduce/src/main.op");
    let error = check(source).err().unwrap_or_default();
    assert!(error.contains("display -> print"), "{error}");
    accepted(&source.replace("return next", "return previous"));
}

#[test]
fn array_mapper_receives_the_element_not_itself() {
    let source = include_str!("../../../test-projects/async-blocking-pop/src/main.op");
    let mapped = source.replace(
        "let render = choices.pop()\n    render('blocked')",
        "let mapped = choices.map(invoke)",
    );
    let invoke = "let invoke = f(render: f(string): void): boolean =>\n    render('blocked')\n    return true\n\n";
    let error = check(&format!("{invoke}{mapped}"))
        .err()
        .unwrap_or_default();
    assert!(
        error.contains("main -> invoke -> display -> print"),
        "{error}"
    );
    let identity =
        "let identity = f(render: f(string): void): f(string): void =>\n    return render\n\n";
    let selected = source.replace(
        "let render = choices.pop()",
        "let mutable mapped = choices.map(identity)\n    let render = mapped.pop()",
    );
    let returned = check(&format!("{identity}{selected}"))
        .err()
        .unwrap_or_default();
    assert!(
        returned.contains("identity -> display -> print"),
        "{returned}"
    );
}

#[test]
fn borrowed_callbacks_read_the_slot_at_callee_entry() {
    for source in [
        include_str!("../../../test-projects/async-blocking-borrow-keep/src/main.op"),
        include_str!("../../../test-projects/async-blocking-borrow-late/src/main.op"),
    ] {
        let error = check(source).err().unwrap_or_default();
        assert!(error.contains("replace -> display -> print"), "{error}");
        let cleared = source
            .replace("render = display", "render = silent")
            .replace("mutable render = silent", "mutable render = display");
        accepted(&cleared);
    }
}

#[test]
fn callback_arguments_observe_only_preceding_writes() {
    let source = include_str!("../../../test-projects/async-blocking-later-argument/src/main.op");
    let error = check(source).err().unwrap_or_default();
    assert!(error.contains("display -> print"), "{error}");
    accepted(
        &source
            .replace("render = display", "render = silent")
            .replace("mutable render = silent", "mutable render = display"),
    );
    let reversed = source
        .replace(
            "enabled: boolean, callback: f(string): void",
            "callback: f(string): void, enabled: boolean",
        )
        .replace(
            "replace(mutable ref render), render",
            "render, replace(mutable ref render)",
        );
    accepted(&reversed);
}

#[test]
fn push_observes_the_receiver_after_argument_writebacks() {
    let source = include_str!("../../../test-projects/async-blocking-push-reset/src/main.op");
    let error = check(source).err().unwrap_or_default();
    assert!(error.contains("display -> print"), "{error}");
    let replaced = source
        .replace("[silent]", "[display]")
        .replace("silent, display)", "silent, silent)");
    accepted(&replaced);
}

#[test]
fn array_operations_preserve_selected_callback_effects() {
    let source = include_str!("../../../test-projects/async-blocking-push/src/main.op");
    for (imports, operation) in [
        ("", "choices.push(display)"),
        (
            "import append as grow from standard\n",
            "choices = grow(choices, display)",
        ),
        (
            "import array_filled as fill from standard\n",
            "choices = fill(2, display)",
        ),
        (
            "import reserve from standard\n",
            "choices = reserve([display, display], 4)",
        ),
        ("", "choices = propagate choices.insert(1, display)"),
    ] {
        let program = format!(
            "{imports}{}",
            source.replace("choices.push(display)", operation).replace(
                "errors IndexOutOfBoundsError",
                "errors IndexOutOfBoundsError, AllocationFailureError"
            )
        );
        let error = check(&program).err().unwrap_or_default();
        assert!(
            error.contains("main -> display -> print"),
            "{operation}: {error}"
        );
        accepted(&program.replace("render('blocked')", "let unused = render"));
    }
}

#[test]
fn callback_reads_are_not_invocations_or_whole_array_replacements() {
    let array = include_str!("../../../test-projects/async-blocking-at-write/src/main.op");
    accepted(&array.replace("render('blocked')", "let unused = render"));
    accepted(&array.replace(
        "choices[0] = display",
        "choices[0] = display\n    choices = [silent]",
    ));
    let sibling = array
        .replace("[silent]", "[display, silent]")
        .replace("choices[0] = display", "choices[1] = silent");
    let error = check(&sibling).err().unwrap_or_default();
    assert!(error.contains("main -> display -> print"), "{error}");
    let borrowed = include_str!("../../../test-projects/async-blocking-ref/src/main.op");
    accepted(&borrowed.replace("    render('blocked')\n", ""));
}

#[test]
fn blocking_callback_captures_and_alternatives() {
    let captured = include_str!("../../../test-projects/async-blocking-capture/src/main.op");
    let captured_error = check(captured).err().unwrap_or_default();
    assert!(
        captured_error.contains("main -> forward -> invoke -> display -> print"),
        "{captured_error}"
    );
    accepted(&captured.replace("print(text)", "let unused = text"));
    let variable = include_str!("../../../test-projects/async-blocking-reassign/src/main.op");
    // Definite replacement must not retain a dead blocking alternative.
    accepted(&variable.replace(
        "selected = silent\n    selected = display",
        "selected = display\n    selected = silent",
    ));
    for assignment in [
        "selected = display",
        "if true:\n        selected = display",
        "if true:\n        selected = display\n    else:\n        selected = silent",
    ] {
        let error = check(&variable.replace("selected = display", assignment))
            .err()
            .unwrap_or_default();
        assert!(
            error.contains("main -> forward -> display -> print"),
            "{error}"
        );
    }
}

#[test]
fn inline_callback_output_is_checked_only_when_invoked() {
    let source = "let call = f(render: f(string): void): void =>\n    render('test')\n    return void\n\nentry main = async f(): void =>\n    call(f(text: string): void => print(text))\n    return void\n";
    let error = check(source).err().unwrap_or_default();
    assert!(error.contains("main -> call -> lambda -> print"), "{error}");
    accepted(&source.replace("render('test')", "let unused = render"));
}

#[test]
fn blocking_console_traces_helpers_but_allows_sync_entry() {
    let source = include_str!("../../../test-projects/async-blocking-output/src/main.op");
    accepted(&source.replace("async f", "f"));
    let actual = check(source).err().unwrap_or_default();
    assert!(
        actual.contains("main -> render -> display -> println"),
        "{actual}"
    );
    assert!(actual.contains("println_async") && !actual.contains("await println_async"));
}

#[test]
fn comparison_does_not_bypass_operation_flow_or_hide_a_read() {
    let bad = include_str!("../../../test-projects/async-compare-operation/src/main.op");
    assert!(check(bad).is_err_and(|error| error.contains("unobserved promise")));
    let valid = include_str!("../../../test-projects/async-frame-owners/src/main.op");
    let mut checker = TypeChecker::new();
    checker
        .type_check_program(&parse_pipeline(valid))
        .expect("accepted program with warning checks");
    assert!(
        !checker
            .warnings()
            .iter()
            .any(|w| w.to_string().contains("'current'"))
    );
}

#[test]
fn guard_success_must_not_drop_a_cold_operation() {
    let source = include_str!("../../../test-projects/async-guarded-discard/src/main.op");
    for binding in ["pending", "_"] {
        let program = source.replace("into pending", &format!("into {binding}"));
        let error = check(&program).err().unwrap_or_default();
        assert!(error.contains("unobserved promise"), "{binding}: {error}");
    }
    accepted(include_str!(
        "../../../test-projects/async-guarded-factory/src/main.op"
    ));
}

#[test]
fn promise_parameters_are_owned_on_entry() {
    let source = "let take = async f(work: Promise<int64 errors ParseError>): int64 errors ParseError =>\n    return propagate await work\n\nentry main = f(): void =>\n    return void\n";
    accepted(source);
    let unused = check(&source.replace("propagate await work", "42"));
    assert!(unused.is_err_and(|message| message.contains("unobserved")));
    let wrong = check(&source.replace(">): int64 errors ParseError", ">): int64"));
    assert!(wrong.is_err());
}

#[test]
fn async_callback_identity_survives_a_parameter() {
    let source = include_str!("../../../test-projects/async-callback/src/main.op");
    accepted(source);
    let wrong = source
        .replace("callback: async f", "callback: f")
        .replace("return await callback(text)", "return callback(text)");
    assert!(
        check(&wrong).is_err(),
        "a synchronous callback must not receive a cold factory"
    );
}

#[test]
fn local_direct_and_named_await() -> Result<(), String> {
    check(
        "import yield_now from standard.async\n\nlet later = async f(value: string): string =>\n    await yield_now()\n    return value\n\nentry main = async f(): void =>\n    let pending = later('opal')\n    let result = await pending\n    let again = await later(result)\n    return void\n",
    )
}

#[test]
fn cold_construction_does_not_observe_errors() -> Result<(), String> {
    start::nested_discard();
    check(
        "import string_to_int32 from standard\n\nlet number = async f(s: string): int32 errors ParseError =>\n    return propagate string_to_int32(s)\n\nentry main = async f(): void errors ParseError =>\n    let pending = number('12')\n    let result = propagate await pending\n    return void\n",
    )
}

#[test]
fn reject_synchronous_await_even_inside_an_async_parent() {
    for source in [
        "let later = async f(): int64 => 1\nentry main = f(): void =>\n    let value = await later()\n    return void\n",
        "let later = async f(): int64 => 1\nentry main = async f(): void =>\n    let nested = f(): int64 => await later()\n    return void\n",
    ] {
        let result = check(source);
        assert!(result.is_err_and(|message| message.contains("await requires an async function")));
    }
}

#[test]
fn async_captures_respect_lexical_shadowing() {
    let bad = check_entry("let mutable n: int64 = 1\nlet read = async f(): int64 => n");
    assert!(
        bad.as_ref()
            .is_err_and(|message| message.contains("mutable capture")),
        "{bad:?}"
    );
    check_entry("let mutable n: int64 = 1\nlet read = async f(n: int64): int64 => n")
        .expect("shadowed immutable parameter");
}

#[test]
fn earlier_call_borrows_cannot_cross_later_awaits() {
    let src = "let assign = f(mutable ref n: int64, value: int64): void =>\n    n = value\n    return void\nlet later = async f(): int64 => 2\nentry main = async f(): void =>\n    let mutable n: int64 = 1\n    assign(mutable ref n, await later())\n    return void\n";
    let bad = check(src);
    assert!(
        bad.as_ref()
            .is_err_and(|message| message.contains("borrow across suspension")),
        "{bad:?}"
    );
    accepted(&src.replace(
        "assign(mutable ref n, await later())",
        "let value = await later()\n    assign(mutable ref n, value)",
    ));
}

#[test]
fn borrowed_async_inputs_cannot_enter_a_frame() {
    for qualifier in ["ref", "mutable ref"] {
        let result = check(&format!(
            "let later = async f({qualifier} s: string): void =>\n    return void\n"
        ));
        assert!(result.is_err_and(|message| message.contains("async parameters must be owned")));
    }
}

#[test]
fn awaited_labels_survive_moves_and_forwarding() {
    let src = "let pair = async f(text: string): left: string, right: string =>\n    return left: text, right: text\n\nlet forwarded = async f(): left: string, right: string =>\n    let work = pair('hello')\n    return await work\n\nentry main = async f(): void =>\n    let pending = forwarded()\n    let moved = pending\n    let left: a, right: b = await moved\n    return void\n";
    accepted(src);
    assert!(check(&src.replace("left: a, right: b", "right: b, left: a")).is_err());
}

#[test]
fn callable_labels_follow_assignment_capture_and_branch_joins() {
    let source = include_str!("../../../test-projects/async-label-reassign/src/main.op");
    let correct = source.replace("first: a, second: b", "left: a, right: b");
    accepted(&correct);
    let branch = correct.replace(
        "    selected = replacement",
        "    if true:\n        selected = replacement",
    );
    assert!(
        check(&branch)
            .unwrap_err()
            .contains("ambiguous awaited result labels")
    );
    let both = branch.replace(
        "    let left: a",
        "    else:\n        selected = replacement\n    let left: a",
    );
    accepted(&both);
    let capture = correct.replace("let mutable selected = original\n    selected = replacement", "let selected = replacement\n    let run = async f(): void =>").replace("    let left: a, right: b = await selected()", "        let left: a, right: b = await selected()\n        return void\n    await run()");
    accepted(&capture);
    assert!(check(&capture.replace("left: a, right: b", "first: a, second: b")).is_err());
}

#[test]
fn symbolic_factories_and_expression_returns_preserve_effects() {
    let src = include_str!("../../../test-projects/async-blocking-returned/src/main.op");
    let looping = src.replace("    let work = make(display)\n    await work()", "    let build = make\n    let mutable turn: int64 = 0\n    while turn < 2:\n        let work = build(display)\n        await work()\n        turn = turn + 1");
    for source in [
        looping.as_str(),
        include_str!("../../../test-projects/async-blocking-expression/src/main.op"),
        include_str!("../../../test-projects/async-blocking-nested-return/src/main.op"),
    ] {
        let error = check(source).unwrap_err();
        assert!(error.contains("display -> print"), "{error}");
        accepted(&source.replace("print(text)", "let unused = text"));
    }
    let labels = include_str!("../../../test-projects/async-label-loop/src/main.op");
    assert!(
        check(labels)
            .unwrap_err()
            .contains("ambiguous awaited result labels")
    );
    accepted(&labels.replace("other = replacement", "other = original"));
    accepted(&labels.replace("other = replacement", "other = selected"));
}

#[test]
fn callbacks_keep_effects_through_returns_and_loop_conditions() {
    let source = include_str!("../../../test-projects/async-blocking-returned/src/main.op");
    assert!(
        check(source)
            .unwrap_err()
            .contains("make -> later -> display -> print")
    );
    accepted(&source.replace("await work()", "let unused = work"));
    accepted(&source.replace("print(text)", "let unused = text"));
    let predicate = include_str!("../../../test-projects/async-blocking-predicate/src/main.op");
    for initial in ["quiet", "f(): boolean => true"] {
        let conditional = predicate.replace("= quiet", &format!("= {initial}"));
        assert!(check(&conditional).unwrap_err().contains("noisy -> print"));
        accepted(&conditional.replace("print('blocked')", "let unused = 1"));
    }
}

#[test]
fn callback_loop_aliases_reach_a_fixed_point() {
    let source = include_str!("../../../test-projects/async-blocking-backedge/src/main.op");
    let chain = source
        .replace(
            "    let mutable turn",
            "    let mutable other = silent\n    let mutable turn",
        )
        .replace("turn < 2", "turn < 3")
        .replace(
            "selected = display",
            "selected = other\n        other = display",
        );
    assert!(check(&chain).unwrap_err().contains("display -> print"));
    accepted(&chain.replace("other = display", "other = selected"));
}

fn check_entry(statements: &str) -> Result<(), String> {
    check(&format!(
        "import yield_now from standard.async\n\nentry main = async f(): void =>\n    {}\n    return void\n",
        statements.replace('\n', "\n    ")
    ))
}

#[test]
fn reject_unobserved_and_repeated_operations() {
    for (body, expected) in [
        ("yield_now()", "unobserved"),
        ("let suspended = yield_now()", "unobserved"),
        (
            "let suspended = yield_now()\nawait suspended\nawait suspended",
            "already consumed",
        ),
        (
            "let x = yield_now()\nlet y = x\nawait x\nawait y",
            "already consumed",
        ),
        ("let x = yield_now()\nif true:\n    await x", "inconsistent"),
        (
            "let x = yield_now()\nwhile true:\n    await x\n    continue",
            "backedge",
        ),
    ] {
        let result = check_entry(body);
        assert!(
            result
                .as_ref()
                .is_err_and(|message| message.contains(expected)),
            "{body}: {result:?}"
        );
    }
}

#[test]
fn both_branches_may_consume_one_owner() -> Result<(), String> {
    check_entry(
        "let pending = yield_now()\nif true:\n    await pending\nelse:\n    await pending",
    )?;
    check_entry("while false:\n    let pending = yield_now()\n    await pending")
}

#[test]
fn async_call_is_not_an_ordinary_result() {
    let result = check("let later = async f(): int64 => 1\nlet wrong = f(): int64 => later()\n");
    assert!(result.is_err(), "a cold call cannot act like an integer");
}
