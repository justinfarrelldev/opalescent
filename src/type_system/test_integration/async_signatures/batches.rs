use super::{accepted, check};

#[test]
fn grouped_guards_consume_moved_settled_items() {
    accepted(&iteration(
        "let moved = item\n        guard (moved) else err =>\n            continue",
    ));
    accepted(
        &include_str!("../../../../test-projects/async-settled/src/main.op")
            .replace("guard outcome", "guard (outcome)"),
    );
}

#[test]
fn ordinary_arguments_cannot_discharge_settlements() {
    for (import, call) in [("diagnostic", "diagnostic"), ("diagnostic as log", "log")] {
        for value in ["item", "results"] {
            let source = iteration(&format!("{call}({value})")).replace(
                "import all_settled",
                &format!("import {import}, all_settled"),
            );
            let source = if value == "results" {
                source.replace("    for item in results:\n        ", "    ")
            } else {
                source
            };
            let err = check(&source).expect_err("consumer must be guard or iteration");
            assert!(err.contains("checked outcome"), "{err}");
        }
    }
}

#[test]
fn batch_rejects_multiple_success_fields_before_observation() {
    let source = "import all_settled, discard_promise from standard.async\n\nlet pair = async f(): left: int64, right: int64 =>\n    return left: 1, right: 2\n\nentry main = async f(): void =>\n    discard_promise(all_settled([pair()]))\n    return void\n";
    assert!(check(source).unwrap_err().contains("one success"));
}

#[test]
fn mapper_checks_admission_and_deferred_validation() {
    let parallel = include_str!("../../../../test-projects/async-map-threaded/src/main.op");
    accepted(parallel);
    accepted(&parallel.replace(", label)", ", ((label)))"));
    for (source, diagnostic) in [
        (
            include_str!("../../../../test-projects/async-map-threaded/negative/template.op")
                .to_owned(),
            "generic mapper",
        ),
        (
            parallel.replace("label = f", "label = async f"),
            "unary synchronous",
        ),
        (
            parallel.replace("[3, 1, 4]", "['invalid']"),
            "input elements",
        ),
        (
            parallel
                .replace("'item {value}'", "'{shared} {value}'")
                .replace(
                    "## Description: Produce",
                    "let shared = 'cached'\n## Description: Produce",
                ),
            "worker isolation",
        ),
    ] {
        let error = check(&source).expect_err("invalid parallel mapper");
        assert!(error.contains(diagnostic), "{error}");
    }
    let source = include_str!("../../../../test-projects/async-map-concurrent/src/main.op");
    accepted(source);
    for (replacement, diagnostic) in [
        ("inputs, 0, parse", "positive int32"),
        ("inputs, -1, parse", "positive int32"),
        ("inputs, 2147483648, parse", "positive int32"),
        ("inputs, 1, string_to_int64", "async function"),
        ("inputs, 1, yield_now", "async function"),
        ("inputs, 1, start independent parse('1')", "async function"),
        ("[1,2], 2, parse", "async function"),
    ] {
        let err =
            check(&source.replace("inputs, 1, parse", replacement)).expect_err("invalid mapper");
        assert!(err.contains(diagnostic), "{replacement}: {err}");
    }
    let unchecked = source.replace(
        "propagate await concurrent(inputs, limit",
        "await concurrent(inputs, limit",
    );
    assert!(
        check(&unchecked)
            .unwrap_err()
            .contains("InvalidConcurrencyLimitError")
    );
}

#[test]
fn mapper_bitwise_limits_have_checked_width() {
    let source = include_str!("../../../../test-projects/async-map-concurrent/src/main.op");
    let constant = "4294967296 / 2147483647";
    for limit in [
        "(0 as int32) band (1 as int32)",
        "(1 as int32) bxor (1 as int32)",
        "(1 as int32) bshl (31 as int32)",
        "(((0 as int32) - 1) bushr (31 as int32)) band (2 as int32)",
    ] {
        let error = check(&source.replace(constant, limit)).unwrap_err();
        assert!(error.contains("positive int32"), "{limit}: {error}");
    }
    accepted(&source.replace(constant, "(0 as int32) bor (1 as int32)"));
}

#[test]
fn shift_counts_do_not_narrow_a_limit() {
    let source = include_str!("../../../../test-projects/async-map-concurrent/src/main.op");
    accepted(&source.replace("4294967296 / 2147483647", "1 bshl (7 as int8)"));
}

#[test]
fn narrow_shift_count_peers_must_fit_before_folding_or_emission() {
    let project = include_str!("../../../../test-projects/async-map-concurrent/src/main.op");
    for count in ["(32 as int8) / 257", "257 / (32 as int8)"] {
        let dynamic = format!(
            "entry main = f(): void =>\n    let n: int32 = 1\n    let _x = n bshr ({count})\n    return void\n"
        );
        let folded = project.replace(
            "4294967296 / 2147483647",
            &format!("(1 as int32) bshr ({count})"),
        );
        for source in [dynamic, folded] {
            let error = check(&source).expect_err("257 cannot be represented by int8");
            assert!(error.contains("int8"), "{error}");
            accepted(&source.replace("257", if count.starts_with('2') { "16" } else { "64" }));
        }
    }
}

#[test]
fn arithmetic_shift_fills_unsigned_sign_bit() {
    let source = include_str!("../../../../test-projects/async-map-concurrent/src/main.op");
    accepted(&source.replace(
        "4294967296 / 2147483647",
        "(((128 as uint8) bshr (7 as uint8)) band (2 as uint8)) as int32",
    ));
}

#[test]
fn leading_literal_cannot_retype_a_typed_array_peer() {
    let source = "import map_concurrent, discard_promise from standard.async
let echo = async f(n: int64): int64 => n
entry main = async f(): void =>
    let small: int32 = 1
    let wide: int64 = 2
    let xs = [10, small, wide]
    discard_promise(map_concurrent(xs, 1, echo))
    return void\n";
    let err = check(source).unwrap_err();
    assert!(err.contains("int32") && err.contains("int64"), "{err}");
    accepted(&source.replace("10, small, wide", "10, 11, wide"));
}

#[test]
fn intermediate_integer_widths_preserve_limit_proofs() {
    let source = include_str!("../../../../test-projects/async-map-concurrent/src/main.op");
    let constant = "4294967296 / 2147483647";
    for ty in ["int16", "uint8", "int8", "uint32"] {
        let zero = source.replace(constant, &format!("(0 as {ty}) as int32"));
        assert!(check(&zero).unwrap_err().contains("positive int32"));
        accepted(&source.replace(constant, &format!("(1 as {ty}) as int32")));
    }
}

const FACTORIES: &str = "import timeout, all_settled, map_concurrent from standard.async
let display = f(text: string): void =>
    print(text)
    return void
let silent = f(_text: string): void =>
    return void
let select = async f(_n: int64): f(string): void =>
    return display
let safe = async f(_n: int64): f(string): void =>
    return silent
let install = f<T>(mutable ref dst: T, src: T): int32 =>
    dst = src
    return 10
let split = f<T>(a: T, b: T): left: T, right: T =>
    return left: a, right: b
entry main = async f(): void errors TimeoutError, InvalidDurationError =>";

#[test]
fn batch_result_effect_precedes_timeout_writeback() {
    for batch in [
        "all_settled([selected(1)])",
        "map_concurrent([1], 1, selected)",
    ] {
        let source = format!(
            "{FACTORIES}
    let mutable selected = select
    let results = propagate await timeout({batch}, install(mutable ref selected, safe))
    for item in results:
        guard item into render else err =>
            continue
        render('blocked')
    return void\n"
        );
        assert!(check(&source).unwrap_err().contains("print_async"));
        accepted(
            &source
                .replace("selected = select", "selected = safe")
                .replace("selected, safe", "selected, select"),
        );
    }
}

#[test]
fn batch_result_effect_precedes_member_argument_writeback() {
    let factories = FACTORIES.replace("_n: int64", "_n: int32");
    let source = format!("{factories}
    let mutable selected = select
    let results = propagate await timeout(all_settled([selected(install(mutable ref selected, safe))]), install(mutable ref selected, select))
    for item in results:
        guard item into render else err =>
            continue
        render('blocked')
    return void\n");
    assert!(check(&source).unwrap_err().contains("print_async"));
    accepted(
        &source
            .replace("selected = select", "selected = safe")
            .replace("selected, safe", "selected, select"),
    );
}

#[test]
fn explicit_cancel_includes_unread_error_leaves() {
    for batch in [
        "all_settled([sleep_ms(1)])",
        "all_settled([all_settled([sleep_ms(1)])])",
        "map_concurrent([1 as int32], 1, sleep_ms)",
    ] {
        let source = format!(
            "import cancel_operation, sleep_ms, all_settled, map_concurrent from standard.async
entry main = async f(): void =>
    let running = start {batch}
    await cancel_operation(running)
    return void\n"
        );
        assert!(check(&source).unwrap_err().contains("InvalidDurationError"));
        accepted(
            &source
                .replace("void =>", "void errors InvalidDurationError =>")
                .replace("await cancel_operation", "propagate await cancel_operation"),
        );
    }
}

#[test]
fn iteration_keeps_destructured_factory_ordinal() {
    for batch in ["all_settled([chosen(1)])", "map_concurrent([1], 1, chosen)"] {
        let source = format!(
            "{FACTORIES}
    let left, right = split([safe], [select])
    for chosen in right:
        let results = await {batch}
        for item in results:
            guard item into render else err =>
                continue
            render('blocked')
    return void\n"
        );
        assert!(check(&source).unwrap_err().contains("print_async"));
        accepted(&source.replace("chosen in right", "chosen in left"));
    }
}

const GENERIC_MAPPER: &str = "import map_concurrent, discard_promise from standard.async
let apply = async f(callback: f(string): string): string =>
    return callback('value')
let identity = f(text: string): string => text
let prepare = f<T>(items: T[], mapper: async f(T): string): void =>
    discard_promise(map_concurrent(items, 1, mapper))
    return void
entry main = async f(): void =>
    prepare([identity], apply)
    return void\n";

#[test]
fn nested_projection_does_not_constrain_unrelated_calls() {
    let wrappers = "let passthrough = f<V>(ys: V[]): V[] => ys\nlet forward = f<U>(xs: U[]): U[] => passthrough(xs)\n";
    let source = format!(
        "import map_concurrent, discard_promise from standard.async
{wrappers}let identity = f(text: string): string => text
let echo = async f(text: string): string => text
entry main = async f(): void =>
    discard_promise(map_concurrent(forward(['ok']), 1, echo))
    let callbacks = forward([identity])
    let _size = callbacks.length
    return void\n"
    );
    accepted(&source);
    let retained = GENERIC_MAPPER
        .replace("let prepare", &format!("{wrappers}let prepare"))
        .replace("map_concurrent(items,", "map_concurrent(forward(items),");
    assert!(
        check(&retained)
            .unwrap_err()
            .contains("synchronous callback provider")
    );
}

#[test]
fn recursive_projection_snapshots_deferred_arguments_before_rebinding() {
    let wrappers = "let passthrough = f<V>(ys: V[]): V[] => ys
let forward = f<U>(xs: U[], ys: U[], swap: boolean): U[] =>
    if swap:
        return forward(ys, passthrough(xs), false)
    return ys
";
    let source = format!(
        "import clear from standard\n{}",
        GENERIC_MAPPER
            .replace("let prepare", &format!("{wrappers}let prepare"))
            .replace(
                "map_concurrent(items,",
                "map_concurrent(forward(items, clear(items), true),"
            )
    );
    let err = check(&source).unwrap_err();
    assert!(err.contains("synchronous callback provider"), "{err}");
}

#[test]
fn recursive_projection_resolves_the_invoked_formal_at_each_call() {
    let wrappers = "let passthrough = f<V>(ys: V[]): V[] => ys
let forward = f<U>(transform: f(U[]): U[], xs: U[], again: boolean): U[] =>
    if again:
        return forward(transform, xs, false)
    return transform(xs)
";
    let source = GENERIC_MAPPER
        .replace("let prepare", &format!("{wrappers}let prepare"))
        .replace(
            "map_concurrent(items,",
            "map_concurrent(forward(passthrough, items, true),",
        );
    let err = check(&source).expect_err("the named transform returns the retained array");
    assert!(err.contains("synchronous callback provider"), "{err}");
    let discarded = source.replace("let passthrough", "let empty = f<V>(ys: V[]): V[] => clear(ys)\nlet passthrough")
        .replace("discard_promise(map_concurrent(forward(passthrough, items, true)", "let _local = forward(passthrough, items, true)\n    discard_promise(map_concurrent(forward(empty, items, true)");
    accepted(&format!("import clear from standard\n{discarded}"));
}

#[test]
fn mapper_inside_a_higher_order_wrapper_checks_transform_inputs() {
    let source = GENERIC_MAPPER
        .replace(
            "let prepare",
            "let passthrough = f<V>(ys: V[]): V[] => ys\nlet prepare",
        )
        .replace("items: T[]", "transform: f(T[]): T[], items: T[]")
        .replace("map_concurrent(items,", "map_concurrent(transform(items),")
        .replace("prepare([identity]", "prepare(passthrough, [identity]");
    let err = check(&source).expect_err("the mapped transform preserves a raw callback array");
    assert!(err.contains("synchronous callback provider"), "{err}");
    let mixed = source.replace("let prepare", "let empty = f<V>(ys: V[]): V[] => clear(ys)\nlet echo = async f(text: string): string => text\nlet prepare")
        .replace("prepare(passthrough, [identity], apply)", "prepare(passthrough, ['ok'], echo)\n    prepare(empty, [identity], apply)");
    let mixed = format!("import clear from standard\n{mixed}");
    accepted(&mixed);
    let unsafe_call = mixed.replace("prepare(empty,", "prepare(passthrough,");
    assert!(
        check(&unsafe_call)
            .unwrap_err()
            .contains("synchronous callback provider")
    );
}

const DEFERRED_MAPPER: &str = "import map_concurrent, discard_promise from standard.async
import clear from standard
let identity = f(text: string): string => text
let apply = async f(callback: f(string): string): string => callback('value')
let passthrough = f<V>(ys: V[]): V[] => ys
let empty = f<V>(ys: V[]): V[] => clear(ys)
let prepare = f<T>(transform: f(T[]): T[], items: T[], mapper: async f(T): string): f(): void =>
    return f(): void =>
        discard_promise(map_concurrent(transform(items), 1, mapper))
        return void
entry main = async f(): void =>
    let launch = prepare(passthrough, [identity], apply)
    launch()
    return void\n";

#[test]
fn mapper_closure_remembers_its_factory_arguments_until_invoked() {
    accepted(&DEFERRED_MAPPER.replace("    launch()\n", ""));
    accepted(&DEFERRED_MAPPER.replace("prepare(passthrough,", "prepare(empty,"));
    let zipped = DEFERRED_MAPPER.replace("    launch()", "    let safe = prepare(empty, [identity], apply)\n    let left = [launch]\n    let right = [safe]\n    let pairs = left.zip(right)\n    for pair in pairs:\n        let run = pair.first\n        run()");
    accepted(&zipped.replace("pair.first", "pair.second"));
    let selected = check(&zipped).expect_err("selected launch retains its provider through zip");
    assert!(
        selected.contains("synchronous callback provider"),
        "{selected}"
    );
    let forwarded = zipped.replace("entry main", "let invoke = f(item: Pair<string, f(): void>): void =>\n    let run = item.second\n    run()\n    return void\nentry main")
        .replace("let pairs = left.zip(right)", "let tags = ['go']\n    let pairs = tags.zip(left)")
        .replace("let run = pair.first\n        run()", "invoke(pair)");
    accepted(&forwarded.replace("tags.zip(left)", "tags.zip(right)"));
    let via_formal = check(&forwarded).expect_err("Pair formal retains its selected provider");
    assert!(
        via_formal.contains("synchronous callback provider"),
        "{via_formal}"
    );
    let error = check(DEFERRED_MAPPER).expect_err("launch retains the concrete provider");
    assert!(error.contains("synchronous callback provider"), "{error}");
}

#[test]
fn named_mapper_closure_keeps_lexical_captures() {
    let named = DEFERRED_MAPPER
        .replace("return f(): void =>", "let run = f(): void =>")
        .replace(
            "        return void\nentry main",
            "        return void\n    return run\nentry main",
        );
    accepted(&named.replace("prepare(passthrough,", "prepare(empty,"));
    let error = check(&named).expect_err("binding a local lambda does not erase captures");
    assert!(error.contains("synchronous callback provider"), "{error}");
}

#[test]
fn wrapped_launches_keep_distinct_capture_environments() {
    let wrapped = DEFERRED_MAPPER.replace("entry main", "let inspect = f(action: f(): void): void =>\n    return void\nlet wrap = f(action: f(): void): f(): void =>\n    return f(): void =>\n        action()\n        return void\nentry main")
        .replace("    launch()", "    let unused = wrap(launch)\n    inspect(unused)\n    let safe = wrap(prepare(empty, [identity], apply))\n    safe()");
    accepted(&wrapped);
    let error =
        check(&wrapped.replace("    safe()", "    unused()")).expect_err("nested retaining launch");
    assert!(error.contains("synchronous callback provider"), "{error}");
}

#[test]
fn swapped_mapper_closures_preserve_argument_positions() {
    let wrapped = DEFERRED_MAPPER.replace("entry main", "let inspect = f(action: f(): void): void =>\n    return void\nlet wrap = f(first: f(): void, second: f(): void): f(): void =>\n    return f(): void =>\n        first()\n        return void\nentry main")
        .replace("    launch()", "    let cleared = prepare(empty, [identity], apply)\n    let unused = wrap(launch, cleared)\n    inspect(unused)\n    let safe = wrap(cleared, launch)\n    safe()");
    let repeated = wrapped
        .replace(
            "wrap(launch, cleared)",
            "wrap(wrap(launch, cleared), cleared)",
        )
        .replace(
            "wrap(cleared, launch)",
            "wrap(wrap(cleared, launch), cleared)",
        );
    let forwarded = repeated.replace("wrap(", "relay(").replace(
        "entry main",
        "let relay = f(one: f(): void, two: f(): void): f(): void => wrap(one, two)\nentry main",
    );
    for program in [wrapped, repeated, forwarded] {
        accepted(&program);
        let error =
            check(&program.replace("    safe()", "    unused()")).expect_err("first slot retains");
        assert!(error.contains("synchronous callback provider"), "{error}");
    }
}

#[test]
fn imported_mapper_launcher_checks_only_when_invoked() {
    use super::{TypeChecker, parse_pipeline};
    let (definitions, _) = DEFERRED_MAPPER
        .split_once("entry main")
        .expect("fixture entry");
    let provider = format!(
        "{definitions}##\n  Description: Return a delayed mapper launch.\n##\npublic make = f(): f(): void =>\n    return f(): void =>\n        let launch = prepare(passthrough, [identity], apply)\n        launch()\n        return void\nentry main = f(): void =>\n    return void\n"
    );
    let early = provider.replace("return f(): void =>\n        let launch = prepare(passthrough, [identity], apply)\n        launch()\n        return void", "return prepare(passthrough, [identity], apply)");
    for module in [provider, early] {
        let mut checker = TypeChecker::new();
        checker.set_current_module_path(String::from("./provider"));
        checker
            .type_check_program(&parse_pipeline(&module))
            .expect("creating a launcher is safe");
        let check_client = |call: &str| {
            let mut client = TypeChecker::new();
            client.register_module_interface(
                checker
                    .module_interface("./provider")
                    .expect("provider interface"),
            );
            let source = format!(
                "import make from ./provider\nentry main = async f(): void =>\n    let action = make()\n{call}    return void\n"
            );
            client
                .type_check_program(&parse_pipeline(&source))
                .map_err(|errors| format!("{errors:?}"))
        };
        check_client("").expect("unused launcher");
        let error =
            check_client("    action()\n").expect_err("invoked dependency retains provider");
        assert!(
            error.contains("synchronous callback provider") && error.contains("SourceOffset(88)"),
            "{error}"
        );
    }
}

#[test]
fn forwarding_helper_reuse_is_not_a_recursive_capture() {
    use super::{TypeChecker, parse_pipeline};
    let (definitions, _) = DEFERRED_MAPPER
        .split_once("entry main")
        .expect("fixture entry");
    let provider = format!(
        "{definitions}##\n  Description: Retaining factory.\n##\npublic bad = f(): f(): void =>\n    return prepare(passthrough, [identity], apply)\n##\n  Description: Clearing factory.\n##\npublic good = f(): f(): void =>\n    return prepare(empty, [identity], apply)\nentry main = f(): void =>\n    return void\n"
    );
    // Vary implicit vs explicit returns independently at all three boundaries.
    for mask in 0_u8..16 {
        let module = if mask & 1 != 0 {
            provider.replace("=>\n    return prepare", "=> prepare")
        } else {
            provider.clone()
        };
        let annotated = if mask & 8 != 0 {
            module.replace(
                "[identity], apply)\n",
                "[identity], apply) # keep provenance\n",
            )
        } else {
            module
        };
        let mut checker = TypeChecker::new();
        checker.set_current_module_path(String::from("./provider"));
        checker
            .type_check_program(&parse_pipeline(&annotated))
            .expect("factories alone are safe");
        let check_client = |action: &str| {
            let mut client = TypeChecker::new();
            client.register_module_interface(
                checker
                    .module_interface("./provider")
                    .expect("provider interface"),
            );
            let source = format!(
                "import bad, good from ./provider
let wrap = f(x: f(): void, y: f(): void): f(): void =>
    return f(): void =>
        x()
        return void
let relay = f(x: f(): void, y: f(): void): f(): void =>
    return wrap(x, y)
let build = f(a: f(): f(): void, b: f(): f(): void): f(): void =>
    return relay(relay(a(), b()), good())
entry main = async f(): void =>
    let unused = build(bad, good)
    let safe = build(good, bad)
    {action}()
    return void\n"
            );
            let mut program = source;
            if mask & 2 != 0 {
                program = program.replace("=>\n    return wrap", "=> wrap");
            }
            if mask & 4 != 0 {
                program = program.replace("=>\n    return relay", "=> relay");
            }
            client
                .type_check_program(&parse_pipeline(&program))
                .map_err(|errors| format!("{errors:?}"))
        };
        check_client("safe").expect("only the clearing path is invoked");
        let error = check_client("unused").expect_err("retaining path accepted");
        assert!(
            error.contains("synchronous callback provider"),
            "{mask}: {error}"
        );
    }
}

#[test]
fn unused_mapper_launcher_is_not_an_invocation_root() {
    let unused = DEFERRED_MAPPER.replace(
        "    launch()",
        "    let delayed = f(): void =>\n        launch()\n        return void",
    );
    accepted(&unused);
    let error = check(&format!(
        "{}    delayed()\n    return void\n",
        unused
            .strip_suffix("    return void\n")
            .expect("main return")
    ))
    .expect_err("invoked local lambda retains");
    assert!(error.contains("synchronous callback provider"), "{error}");
}

#[test]
fn nongeneric_enclosing_call_supplies_the_mapper_transform() {
    let source = "import map_concurrent, discard_promise from standard.async
let identity = f(text: string): string => text
let apply = async f(callback: f(string): string): string => callback('value')
let passthrough = f<V>(value: V): V => value
let prepare = f<T>(transform: f(T): T, item: T, mapper: async f(T): string): void =>
    discard_promise(map_concurrent([transform(item)], 1, mapper))
    return void
let relay = f(transform: f(f(string): string): f(string): string): void =>
    prepare(transform, identity, apply)
    return void
entry main = async f(): void =>
    relay(passthrough)
    return void\n";
    accepted(&source.replace(
        "discard_promise(map_concurrent([transform(item)], 1, mapper))",
        "discard_promise(mapper(transform(item)))",
    ));
    let error = check(source).expect_err("relay supplies a retaining transform");
    assert!(error.contains("synchronous callback provider"), "{error}");
}

#[test]
fn generic_mapper_checks_returned_capture() {
    let projected = GENERIC_MAPPER
        .replace(
            "let prepare",
            "let forward = f<U>(xs: U[]): U[] => xs\nlet prepare",
        )
        .replace("map_concurrent(items,", "map_concurrent(forward(items),");
    assert!(
        check(&projected)
            .unwrap_err()
            .contains("synchronous callback provider")
    );
}

#[test]
fn generic_mapper_checks_new_aggregate_capture() {
    let scalar = GENERIC_MAPPER
        .replace("items: T[]", "item: T")
        .replace("map_concurrent(items,", "map_concurrent([item],")
        .replace("[identity]", "identity");
    assert!(
        check(&scalar)
            .unwrap_err()
            .contains("synchronous callback provider")
    );
    accepted(&scalar.replace(
        "discard_promise(map_concurrent([item], 1, mapper))",
        "discard_promise(mapper(item))",
    ));
}

#[test]
fn generic_mapper_checks_concrete_capture() {
    let product = GENERIC_MAPPER.replace("items: T[]", "item: Pair<string, T>")
        .replace("map_concurrent(items,", "map_concurrent([item.second],")
        .replace("    prepare([identity], apply)", "    let tags = ['go']\n    let callbacks = [identity]\n    let pairs = tags.zip(callbacks)\n    for item in pairs:\n        prepare(item, apply)");
    let sibling = product
        .replace("mapper: async f(T)", "mapper: async f(string)")
        .replace("item.second", "item.first")
        .replace("callback: f(string): string", "text: string")
        .replace("return callback('value')", "return text");
    accepted(&sibling);
    let error = check(&product).expect_err("a selected raw callback still requires a provider");
    assert!(error.contains("synchronous callback provider"), "{error}");
    let source = GENERIC_MAPPER;
    let err = check(source).unwrap_err();
    assert!(err.contains("synchronous callback provider"), "{err}");
    let through = source.replace("entry main", "let relay = f<T>(xs: T[], transform: async f(T): string): void =>\n    prepare(xs, transform)\n    return void\nentry main").replace("prepare([identity]", "relay([identity]");
    assert!(
        check(&through)
            .unwrap_err()
            .contains("synchronous callback provider")
    );
    accepted(&through.replace(
        "discard_promise(map_concurrent(items, 1, mapper))",
        "let _size = items.length",
    ));
    accepted(
        &source
            .replace("callback: f(string): string", "callback: string")
            .replace("callback('value')", "callback")
            .replace("[identity]", "['value']"),
    );
}

#[test]
fn batch_results_project_returned_callable_effects() {
    for batch in ["all_settled([select(1)])", "map_concurrent([1], 1, select)"] {
        let source = format!(
            "import all_settled, map_concurrent from standard.async\nlet display = f(text: string): void =>\n    print(text)\n    return void\nlet select = async f(_n: int64): f(string): void =>\n    return display\nentry main = async f(): void =>\n    let results = await {batch}\n    for item in results:\n        guard item into render else err =>\n            continue\n        let invoke = render\n        invoke('blocked')\n    return void\n"
        );
        accepted(&source.replace("invoke('blocked')", ""));
        let err = check(&source).expect_err("invoking the returned callback reaches print");
        assert!(err.contains("print_async"), "{batch}: {err}");
    }
}

#[test]
fn mapper_capture_checks_raw_callback_providers() {
    let source = "import map_concurrent, discard_promise from standard.async\nlet apply = async f(callback: f(string): string): string =>\n    return callback('value')\nlet identity = f(text: string): string => text\nentry main = async f(): void =>\n    discard_promise(map_concurrent([identity], 1, apply))\n    return void\n";
    assert!(
        check(source)
            .unwrap_err()
            .contains("synchronous callback provider")
    );
}

#[test]
fn mapper_iteration_variable_shadows_borrow_signature() {
    let source = include_str!("../../../../test-projects/async-map-concurrent/src/main.op");
    let shadow = source.replace(
        "let parse =",
        "let callback = f(ref text: string): int64 => text.length\nlet parse =",
    );
    accepted(&shadow.replace(
        "    discard_promise(concurrent(inputs, 1, parse))",
        "    for callback in [parse]:\n        discard_promise(concurrent(inputs, 1, callback))",
    ));
}

fn iteration(body: &str) -> String {
    format!(
        "import all_settled, sleep_ms from standard.async\n\nentry main = async f(): void =>\n    let results = await all_settled([sleep_ms(5)])\n    for item in results:\n        {body}\n    return void\n"
    )
}

#[test]
fn settlement_transfers_one_obligation_per_iteration() {
    accepted(include_str!(
        "../../../../test-projects/async-settled/src/main.op"
    ));
    let observe = "guard item else err =>\n            continue";
    accepted(&iteration(observe));
    accepted(&iteration(&format!(
        "{observe}\n        loop =>\n            break"
    )));
    for (body, diagnostic) in [
        ("continue".to_owned(), "item"),
        (
            format!("{observe}\n        break"),
            "unread batch outcomes in `results`",
        ),
        (
            format!("{observe}\n        return void"),
            "unread batch outcomes in `results`",
        ),
        (format!("{observe}\n        {observe}"), "already consumed"),
    ] {
        let error = check(&iteration(&body)).expect_err("cannot abandon checked outcomes");
        assert!(error.contains(diagnostic), "{body}: {error}");
    }
    let twice = iteration(observe).replace("    return void", "    for other in results:\n        guard other else err =>\n            continue\n    return void");
    assert!(check(&twice).unwrap_err().contains("already consumed"));
}

#[test]
fn batch_literals_move_cold_members_only_once() {
    let dynamic = include_str!("../../../../test-projects/async-dynamic-choice/src/main.op");
    accepted(dynamic);
    let guarded = dynamic
        .replace("let group = race", "let words = [1]\n    let group = race")
        .replace(
            "[value(1), value(await second())]",
            "[value(guard words.at(0) into local else 0)]",
        );
    for leaked in [
        guarded
            .replacen("[]", "[value(local)]", 1)
            .replace("propagate await group", "await group"),
        guarded.replace(
            "return propagate await group",
            "let _outside = local\n    return propagate await group",
        ),
    ] {
        let errors = check(&leaked).expect_err("batch-local guard must not escape its branch");
        assert!(errors.contains("local"), "{errors}");
    }
    let unhandled = dynamic.replacen("propagate await group", "await group", 1);
    assert!(check(&unhandled).unwrap_err().contains("EmptyBatchError"));
    let both_empty = dynamic.replace("[value(1), value(await second())]", "[]");
    assert!(check(&both_empty).unwrap_err().contains("nonempty batch"));
    for selector in ["(false)", "not true", "not (not false)"] {
        let known = dynamic.replace("if include:", &format!("if {selector}:"));
        let error = check(&known).expect_err("known empty selector");
        assert!(error.contains("nonempty batch"), "{error}");
    }
    accepted(&unhandled.replace("if include:", "if not (false):"));
    let nonempty = unhandled.replacen("[]", "[value(4)]", 1);
    accepted(&nonempty);
    let inconsistent = dynamic
        .replace(
            "let group = race",
            "let moved = value(1)\n    let group = race",
        )
        .replace("[value(1), value(await second())]", "[moved]");
    assert!(
        check(&inconsistent)
            .unwrap_err()
            .contains("inconsistent obligation")
    );
    let all = include_str!("../../../../test-projects/async-all/src/main.op");
    accepted(all);
    for invalid in [
        "all([value('one'), yield_now()])",
        "all([all_settled([yield_now()])])",
    ] {
        let source = all
            .replace("import all,", "import all_settled, all,")
            .replace("all([])", invalid);
        assert!(check(&source).unwrap_err().contains("batch members"));
    }
    let choice = include_str!("../../../../test-projects/async-choice/src/main.op");
    accepted(choice);
    for name in ["race", "first_success"] {
        let empty = choice.replace(
            "first_success([yield_now(), yield_now()])",
            &format!("{name}([])"),
        );
        assert!(check(&empty).unwrap_err().contains("nonempty"));
        let unchecked = choice
            .replace("race([pending", &format!("{name}([pending"))
            .replace("propagate await selected", "await selected");
        assert!(
            check(&unchecked)
                .unwrap_err()
                .contains("InvalidDurationError")
        );
    }
    accepted(include_str!(
        "../../../../test-projects/async-batch-cold/src/main.op"
    ));
    for (input, diagnostic) in [
        ("[first, first]", "already consumed"),
        ("[first, number()]", "same success"),
        ("first", "batch literal"),
        ("[start first]", "cold promise"),
    ] {
        let source = format!(
            "import all_settled, discard_promise, yield_now from standard.async\n\nlet number = async f(): int64 => 3\n\nentry main = async f(): void =>\n    let first = yield_now()\n    discard_promise(all_settled({input}))\n    return void\n"
        );
        let error = check(&source).expect_err("invalid batch input");
        assert!(error.contains(diagnostic), "{input}: {error}");
    }
}
