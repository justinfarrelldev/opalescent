//! Structural checks independent of the C scheduler and runtime counters.
use super::lower;
use crate::codegen::stack_slots::place_fixed_slots;
use crate::compiler::compile_to_module;
use inkwell::{
    context::Context,
    values::{AnyValue, InstructionOpcode},
};
use std::path::Path;

/// Neither guard form may extract an inactive payload, even if LLVM would
/// later discard the value. The sentinel is the only valid field on error.
#[test]
fn guard_payloads_are_read_only_on_success() {
    let context = Context::create();
    let source = include_str!("../../../test-projects/async-weak-result/src/main.op");
    let module = compile_to_module(&context, Path::new("main.op"), source)
        .map_err(|(errors, _)| format!("{errors:?}"))
        .expect("compile both guard forms");
    let mut reads = Vec::new();
    for function in module.get_functions() {
        for block in function.get_basic_block_iter() {
            for instruction in block.get_instructions() {
                if instruction.get_opcode() == InstructionOpcode::ExtractValue
                    && instruction
                        .get_name()
                        .is_some_and(|name| name.to_bytes().starts_with(b"guard.ok"))
                {
                    reads.push(block.get_name().to_string_lossy().into_owned());
                }
            }
        }
    }
    assert_eq!(reads.len(), 2, "{reads:?}");
    for prefix in ["guard.expr.success", "guard.success"] {
        assert!(
            reads.iter().any(|block| block.starts_with(prefix)),
            "{reads:?}"
        );
    }
}

/// The enclosing listener, each accepted peer and the group manager own
/// different close obligations. An immediately lent parameter owns none.
fn scoped_slots() {
    for (fixture, names) in [
        (
            include_str!("../../../test-projects/async-download/src/main.op"),
            &["response", "output"][..],
        ),
        (
            include_str!("../../../test-projects/async-tcp-echo/src/main.op"),
            &["listener", "peer"][..],
        ),
        (
            include_str!("../../../test-projects/async-tcp-accept/src/main.op"),
            &["listener", "_peer", "_next"][..],
        ),
        (
            include_str!("../../../test-projects/async-service-loop/src/main.op"),
            &["service"][..],
        ),
    ] {
        let context = Context::create();
        let module = compile_to_module(&context, Path::new("main.op"), fixture)
            .map_err(|(errors, _)| format!("{errors:?}"))
            .expect("compile scoped owners");
        let ir = module.print_to_string().to_string();
        for name in names {
            assert_scoped_slot(&ir, name);
            if *name == "response" {
                let lease = ir
                    .lines()
                    .find(|line| line.contains("store i8* %body.lease"))
                    .and_then(|line| line.split_once("i8** %"))
                    .and_then(|(_, slot)| slot.split_once(','))
                    .expect("the iterator must have its own registration slot")
                    .0;
                assert_scoped_slot(&ir, lease);
                for close in ["download_end", "download_close", "file_close"] {
                    let call = format!("call i8* @opal_std_{close}(");
                    assert!(ir.contains(&call), "missing consuming close: {close}");
                }
            }
            if *name == "service" {
                let mut joins = 0_usize;
                for (offset, _) in ir.match_indices("call i8* @opal_std_group_end_close(") {
                    let (_, joined) = ir
                        .get(..offset)
                        .expect("call boundary")
                        .rsplit_once("group.joined")
                        .expect("joined block");
                    assert!(
                        joined.contains("%service,") && joined.contains("!opal.owner.retire"),
                        "group must remain owned until join: {joined}"
                    );
                    joins = joins.saturating_add(1);
                }
                assert!(joins > 0);
            }
        }
        place_fixed_slots(&module);
        lower(&module, None).expect("verify registered owners");
        module.verify().expect("valid registered owner resumption");
    }
}

fn assert_scoped_slot(ir: &str, name: &str) {
    let slot = format!("** %{name},");
    let stores: Vec<_> = ir
        .lines()
        .filter(|line| line.contains("store ") && line.contains(&slot))
        .collect();
    assert_eq!(
        stores
            .iter()
            .filter(|s| s.contains("!opal.owner.publish"))
            .count(),
        1,
        "{name} publication: {stores:?}"
    );
    assert!(
        stores
            .iter()
            .any(|s| s.contains("null") && s.contains("!opal.owner.retire")),
        "{name} retirement: {stores:?}"
    );
}

/// Runtime balance alone cannot prove that the suspended writer slot is
/// cleared before its consuming close. Inspect the pre-demotion stores too.
fn writer_slot() {
    let fixture = include_str!("../../../test-projects/async-http-server/tests/writer.test.op");
    let (functions, _) = fixture
        .split_once("scenario scoped")
        .expect("writer scenario");
    let (_, helpers) = functions.split_once('\n').expect("skip testing import");
    let source = format!(
        "{helpers}## Description: Exercise writer cleanup. ##\nentry main = async f(): void errors HttpServerErrors, TcpBusyError =>\n    propagate await dispatch('127.0.0.1:0')\n    return void\n"
    );
    let context = Context::create();
    let module = compile_to_module(&context, Path::new("main.op"), &source)
        .map_err(|(errors, _)| format!("{errors:?}"))
        .expect("compile scoped writer");
    let ir = module.print_to_string().to_string();
    assert_scoped_slot(&ir, "writer");
    assert_scoped_slot(&ir, "server");
    let mut checked = 0_usize;
    let mut retired = false;
    for line in ir.lines() {
        if line.contains("using.cleanup.load") && line.contains(" = load ") {
            retired = false;
        } else if line.contains("%writer,") && line.contains("!opal.owner.retire") {
            retired = true;
        } else if line.contains("call void @__opal_using_cleanup_http_abort(")
            && line.contains("using.cleanup.load")
        {
            // Late success is disposed directly from the child packet instead.
            assert!(retired, "live writer at consuming close: {line}");
            checked = checked.saturating_add(1);
        }
    }
    assert!(
        checked >= 2,
        "expected both ordinary and exceptional writer exits"
    );
    place_fixed_slots(&module);
    lower(&module, None).expect("verify writer ownership through all exits");
    module.verify().expect("valid writer resumption");
}

#[test]
fn late_acquisition_closes_only_on_initialized_success() {
    scoped_slots();
    writer_slot();
    let context = Context::create();
    let source = include_str!("../../../test-projects/async-using-late/src/main.op");
    let module = compile_to_module(&context, Path::new("main.op"), source)
        .map_err(|(errors, _)| format!("{errors:?}"))
        .expect("compile resource-producing callback");
    place_fixed_slots(&module);
    lower(&module, None).expect("lower acquisition");
    module.verify().expect("valid lowered acquisition");
    let mut closes = Vec::new();
    let mut infallible = Vec::new();
    let mut immediate = Vec::new();
    for function in module.get_functions() {
        let mut sites = Vec::new();
        for block in function.get_basic_block_iter() {
            for inst in block.get_instructions() {
                if inst.get_opcode() == InstructionOpcode::Call
                    && inst
                        .print_to_string()
                        .to_string()
                        .contains("@__opal_using_cleanup_cancellation_source_drop")
                {
                    sites.push(block.get_name().to_string_lossy().into_owned());
                }
            }
        }
        // Resumer symbols are anonymous. A fallible late packet tests its
        // sentinel; a guaranteed success closes directly on completion.
        if sites
            .iter()
            .any(|block| block.starts_with("cancel.success"))
        {
            closes.extend(sites);
        } else if sites
            .iter()
            .any(|name| name.starts_with("cancel.completed"))
        {
            infallible.extend(sites);
        } else {
            immediate.extend(sites);
        }
    }
    // Each consumer can stop at the first poll after registration. That
    // unwind is exclusive with the ordinary lexical return.
    assert_eq!(
        infallible.len(),
        3,
        "late success, registered stop or normal return: {infallible:?}"
    );
    for paths in [&immediate, &closes, &infallible] {
        assert_eq!(
            paths
                .iter()
                .filter(|name| name.starts_with("cancel.unwind"))
                .count(),
            1,
            "{paths:?}"
        );
    }
    assert_eq!(
        immediate.len(),
        2,
        "registered stop or normal return: {immediate:?}"
    );
    assert_eq!(
        closes
            .iter()
            .filter(|block| block.starts_with("cancel.success"))
            .count(),
        1,
        "{closes:?}"
    );
    assert_eq!(
        closes.len(),
        3,
        "registered stop, normal return or late close: {closes:?}"
    );
}

#[test]
fn resumed_slots_are_heap_resident_and_inputs_move_once() {
    conditional_terminal_prefix();
    let context = Context::create();
    let source = include_str!("../../../test-projects/async-cancel-prefix/src/main.op");
    let module = compile_to_module(&context, Path::new("main.op"), source)
        .map_err(|(errors, _)| format!("{errors:?}"))
        .expect("compile fixture");
    place_fixed_slots(&module);
    lower(&module, None).expect("valid test IR");
    let mut resumers = 0_usize;
    for function in module.get_functions() {
        if !function.get_name().to_bytes().starts_with(b"__opal.resume") {
            continue;
        }
        resumers += 1;
        for block in function.get_basic_block_iter() {
            for instruction in block.get_instructions() {
                assert_ne!(instruction.get_opcode(), InstructionOpcode::Alloca);
            }
        }
    }
    assert_eq!(resumers, 2);
    let ir = module.print_to_string().to_string();
    assert!(ir.contains("!opal.owner.publish"));
    assert!(ir.contains("!opal.owner.retire"));
    assert!(ir.contains("!opal.owner.transfer"));
    assert!(ir.contains("cancel.unwind"));
    assert!(!ir.contains("call void @__opal.suspend"));
    assert!(!ir.contains("call void @__opal.cancel.exit"));
}

fn conditional_terminal_prefix() {
    let context = Context::create();
    let source = "import yield_now from standard.async
let unreachable_job = async f(): void =>
    return void
##
  Description: Keep terminal paths out of the owner merge.
##
entry main = async f(): void =>
    loop =>
        let pending = if true:
            break
            unreachable_job()
        else:
            yield_now()
        await pending
        return void
    return void
";
    let module = compile_to_module(&context, Path::new("main.op"), source)
        .map_err(|(errors, _)| format!("{errors:?}"))
        .expect("conditional terminal prefix");
    let ir = module.print_to_string().to_string();
    assert!(
        !ir.lines()
            .any(|line| line.contains("call ") && line.contains("@unreachable_job(")),
        "terminal arm must not construct an owner"
    );
    assert!(
        !ir.contains("owner.selected = phi"),
        "one continuing edge needs no phi"
    );
    module.verify().expect("valid conditional predecessors");
    let scoped = source.replace("import yield_now", "import cancellation_source_new from standard.system\nimport yield_now").replace("main = async f(): void =>", "main = async f(): void errors AllocationFailureError =>").replace("            break", "            using _resource = propagate cancellation_source_new():\n                break");
    let with_close = compile_to_module(&context, Path::new("main.op"), &scoped)
        .map_err(|(errors, _)| format!("{errors:?}"))
        .expect("scoped terminal prefix");
    let scoped_ir = with_close.print_to_string().to_string();
    assert!(
        !scoped_ir
            .lines()
            .any(|line| line.contains("call ") && line.contains("@unreachable_job(")),
        "using must preserve the terminal exit"
    );
    with_close
        .verify()
        .expect("valid scoped conditional predecessors");
    let nested = source.replace("        else:\n            yield_now()", "        else if false:\n            break\n            unreachable_job()\n        else:\n            break\n            unreachable_job()");
    let detached = compile_to_module(&context, Path::new("main.op"), &nested)
        .map_err(|(errors, _)| format!("{errors:?}"))
        .expect("all alternatives exit");
    detached.verify().expect("valid detached continuation");
    let detached_ir = detached.print_to_string().to_string();
    assert!(
        !detached_ir.contains("br label %owner.ready"),
        "no branch may publish a result when every path exits"
    );
}

#[test]
fn callable_capture_pins_even_a_foreign_provider() {
    let context = Context::create();
    let source = include_str!("../../../test-projects/async-callback/src/main.op");
    let module = compile_to_module(&context, Path::new("main.op"), source)
        .map_err(|(errors, _)| format!("{errors:?}"))
        .expect("compile fixture");
    place_fixed_slots(&module);
    lower(&module, None).expect("valid test IR");
    let ir = module.print_to_string().to_string();
    assert_eq!(ir.matches("call void @opal_async_pin_callable(").count(), 1);
}

#[test]
fn captured_callback_and_nested_literal_are_protected_before_invocation() {
    let context = Context::create();
    let source = include_str!("../../../test-projects/async-closure/src/main.op");
    let module = compile_to_module(&context, Path::new("main.op"), source)
        .map_err(|(errors, _)| format!("{errors:?}"))
        .expect("compile fixture");
    let factory = module
        .get_function("make_callback")
        .expect("callback factory");
    let ir = factory.print_to_string().to_string();
    assert!(ir.contains("call i8* @opal_rc_capture_provider("), "{ir}");
    assert!(ir.contains("call i8* @opal_string_move_to_heap("), "{ir}");
}

/// An otherwise balanced schedule must not close a live owner and clear
/// its slot afterwards, or retire a different owner with the same layout.
fn misordered_resource_close(operation: &str, swapped: bool, extracted: bool) {
    let context = Context::create();
    let module = context.create_module("misordered");
    let pointer = context.i8_type().ptr_type(inkwell::AddressSpace::default());
    let signature = context.void_type().fn_type(&[pointer.into()], false);
    let close = module.add_function(operation, signature, None);
    let aggregate = context.struct_type(&[pointer.into()], false);
    let function = module.add_function(
        "broken",
        context.void_type().fn_type(&[aggregate.into()], false),
        None,
    );
    let builder = context.create_builder();
    builder.position_at_end(context.append_basic_block(function, "entry"));
    let slot = builder.build_alloca(pointer, "owner").expect("owner");
    let other = builder.build_alloca(pointer, "other").expect("other");
    let packet = function
        .get_first_param()
        .expect("packet")
        .into_struct_value();
    let input = builder
        .build_extract_value(packet, 0, "resource")
        .expect("handle");
    let store = |target, value: inkwell::values::BasicValueEnum<'_>, marker| {
        builder
            .build_store(target, value)
            .expect("store")
            .set_metadata(context.metadata_node(&[]), context.get_kind_id(marker))
            .expect("marker");
    };
    store(slot, input, "opal.owner.publish");
    store(other, input, "opal.owner.publish");
    let handle = if extracted {
        input
    } else {
        builder.build_load(slot, "handle").expect("load")
    };
    if swapped {
        store(other, pointer.const_null().into(), "opal.owner.retire");
    }
    builder
        .build_call(close, &[handle.into()], "")
        .expect("consume");
    store(slot, pointer.const_null().into(), "opal.owner.retire");
    if !swapped {
        store(other, pointer.const_null().into(), "opal.owner.retire");
    }
    builder.build_return(None).expect("return");
    module.verify().expect("valid LLVM");
    let error = super::ownership::verify(function).expect_err("live slot at consuming close");
    assert!(error.to_string().contains("consuming close"), "{error}");
}

#[test]
fn retirement_metadata_cannot_substitute_for_clearing_the_owner() {
    for operation in [
        "__opal_using_cleanup_tcp_close",
        "__opal_using_cleanup_http_abort",
        "opal_std_group_end_close",
    ] {
        misordered_resource_close(operation, false, false);
        misordered_resource_close(operation, true, false);
        misordered_resource_close(operation, false, true);
    }
    let context = Context::create();
    let module = context.create_module("broken_cleanup");
    let pointer = context.i8_type().ptr_type(inkwell::AddressSpace::default());
    let function = module.add_function(
        "broken",
        context.void_type().fn_type(&[pointer.into()], false),
        None,
    );
    let builder = context.create_builder();
    builder.position_at_end(context.append_basic_block(function, "entry"));
    let slot = builder
        .build_alloca(pointer, "owner")
        .expect("valid test IR");
    let value = function.get_first_param().expect("pointer parameter");
    for marker in ["opal.owner.publish", "opal.owner.retire"] {
        let store = builder.build_store(slot, value).expect("valid test IR");
        store
            .set_metadata(context.metadata_node(&[]), context.get_kind_id(marker))
            .expect("attach ownership metadata");
    }
    builder.build_return(None).expect("valid test IR");
    module.verify().expect("valid test IR");
    let error =
        super::ownership::verify(function).expect_err("retiring a nonzero pointer must fail");
    assert!(error.to_string().contains("not cleared"), "{error}");
}

#[test]
fn shielded_cleanup_does_not_recursively_emit_impossible_stop_edges() {
    let context = Context::create();
    let source = format!(
        "let release = f(): void =>\n    return void\n\n##\n  Description: Drain six cleanups in order.\n##\nentry main = async f(): void =>\n{}    return void\n",
        "    defer release()\n".repeat(6)
    );
    let module = compile_to_module(&context, Path::new("main.op"), &source)
        .map_err(|(errors, _)| format!("{errors:?}"))
        .expect("compile cleanup sequence");
    let ir = module.print_to_string().to_string();
    for marker in [
        "call void @opal_async_shield_enter(",
        "call void @opal_async_shield_leave(",
    ] {
        assert_eq!(ir.matches(marker).count(), 6, "{marker}");
    }
}

/// Verify the allowlist slot survives lowering and the submitting task
/// never calls the target body directly.
fn isolated_factory(context: &Context) {
    let source = include_str!("../../../test-projects/async-isolated/src/main.op");
    let target = crate::build_system::targets::parse_target_triple("x86_64-unknown-linux-gnu")
        .expect("Linux target");
    let module = crate::compiler::compile_to_module_for_target(
        context,
        Path::new("main.op"),
        source,
        &target,
    )
    .map_err(|(errors, _)| format!("{errors:?}"))
    .expect("compile isolated entry");
    place_fixed_slots(&module);
    lower(&module, None).expect("lower process owner");
    module.verify().expect("valid isolated module");
    let ir = module.print_to_string().to_string();
    for marker in [
        "section \"opal_process_entries\"",
        "call i32 @opal_std_process_slot(",
        "call i8* @opal_std_process_new(",
        "call void @opal_std_process_word(",
    ] {
        assert_eq!(ir.matches(marker).count(), 1, "{marker}");
    }
    let thunk = module
        .get_function("__opal.worker.invoke")
        .expect("isolated target");
    let body = thunk.print_to_string().to_string();
    assert!(body.contains("@opal_std_work_return_text"), "{body}");
    assert!(!body.contains("@opal_std_process_new"), "{body}");
    let asynchronous = source
        .replace("describe = f", "describe = async f")
        .replace(
            "    return 'value",
            "    await yield_now()\n    return 'value",
        )
        .replace("import print_async", "import yield_now, print_async");
    let resumed = crate::compiler::compile_to_module_for_target(
        context,
        Path::new("main.op"),
        &asynchronous,
        &target,
    )
    .map_err(|(errors, _)| format!("{errors:?}"))
    .expect("compile process scheduler");
    place_fixed_slots(&resumed);
    lower(&resumed, None).expect("lower process scheduler");
    resumed.verify().expect("valid child scheduler");
    let driver = resumed
        .get_function("__opal.worker.invoke")
        .expect("async entry")
        .print_to_string()
        .to_string();
    for marker in [
        "@opal_async_run(",
        "@opal_async_child_cancelled(",
        "@opal_async_take(",
        "@opal_async_release(",
    ] {
        assert!(driver.contains(marker), "{driver}");
    }
}

#[test]
fn windows_exports_the_callable_factory() {
    use crate::build_system::targets::parse_target_triple;
    let context = Context::create();
    isolated_factory(&context);
    for triple in ["x86_64-pc-windows-msvc", "x86_64-pc-windows-gnu"] {
        let windows = parse_target_triple(triple).expect("valid Windows triple");
        let blocking = crate::compiler::compile_to_module_for_target(
            &context,
            Path::new("main.op"),
            include_str!("../../../test-projects/async-run-blocking/abi/direct.op"),
            &windows,
        )
        .map_err(|(errors, _)| format!("{errors:?}"))
        .expect("compile native blocking call");
        place_fixed_slots(&blocking);
        lower(&blocking, None).expect("lower native blocking call");
        blocking.verify().expect("valid Windows blocking ABI");
        let thunk = blocking
            .get_function("__opal.worker.invoke")
            .expect("blocking thunk");
        let ir = thunk.print_to_string().to_string();
        assert!(ir.contains("call void @sleep_ms_sync("), "{triple}: {ir}");
        let parser = crate::compiler::compile_to_module_for_target(
            &context,
            Path::new("main.op"),
            include_str!("../../../test-projects/async-threaded-parser/src/main.op"),
            &windows,
        )
        .map_err(|(errors, _)| format!("{errors:?}"))
        .expect("compile worker parser");
        place_fixed_slots(&parser);
        lower(&parser, None).expect("lower worker parser");
        parser.verify().expect("valid Windows worker ABI");
        let worker = parser
            .get_function("__opal.worker.invoke")
            .expect("worker thunk");
        let body = worker.print_to_string().to_string();
        assert!(
            body.contains("call void @opal_std_string_to_int64_chunked("),
            "{triple}: {body}"
        );
        assert!(body.contains("@opal_async_helper_poll"), "{triple}: {body}");
    }
    let target = parse_target_triple("x86_64-pc-windows-msvc").expect("valid triple");
    let source = include_str!("../../../test-projects/async-callback/src/main.op");
    let module = crate::compiler::compile_to_module_for_target(
        &context,
        Path::new("main.op"),
        source,
        &target,
    )
    .map_err(|(errors, _)| format!("{errors:?}"))
    .expect("compile fixture");
    place_fixed_slots(&module);
    lower(&module, None).expect("valid test IR");
    let ir = module.print_to_string().to_string();
    assert!(
        ir.lines()
            .any(|line| line.starts_with("define dllexport") && line.contains("@greet("))
    );
    assert!(
        !ir.lines()
            .any(|line| line.contains("dllexport") && line.contains("__opal.cold"))
    );
}

#[test]
fn lazy_initialization_only_publishes_after_the_helper_stop_check() {
    let context = Context::create();
    let source = "let make = f(n: int64): int64 =>\n    let mutable i = 0\n    while i < n:\n        i = i + 1\n    return i\nlet cached: int64 = make(100)\n##\n  Description: Scheduled read of a lazily initialized constant.\n##\nentry main = async f(): void =>\n    let _value = cached\n    return void\n";
    let module = compile_to_module(&context, Path::new("main.op"), source)
        .map_err(|(errors, _)| format!("{errors:?}"))
        .expect("compile lazy helper");
    let body = |name| {
        module
            .get_function(name)
            .expect("defined")
            .print_to_string()
            .to_string()
    };
    assert!(body("make").contains("@opal_async_helper_poll"));
    let init = body("__opalescent_value_cached");
    let (_, publish) = init
        .split_once("@opal_async_helper_stopped")
        .expect("test stopped before publishing");
    assert!(publish.contains("store i1 true"), "{init}");
    assert!(
        module
            .print_to_string()
            .to_string()
            .contains("call i32 @opal_async_take_helper_stop")
    );
}

#[test]
fn recursive_helpers_poll_but_unreachable_synchronous_loops_do_not() {
    let context = Context::create();
    let source = include_str!("../../../test-projects/async-recursive-deadline/src/main.op");
    let module = compile_to_module(&context, Path::new("main.op"), source)
        .map_err(|(errors, _)| format!("{errors:?}"))
        .expect("compile recursive helper");
    let body = |name| {
        module
            .get_function(name)
            .expect("declared helper")
            .print_to_string()
            .to_string()
    };
    assert!(!body("_synchronous_only").contains("opal_async_"));
    let recursive = body("count");
    assert_eq!(recursive.matches("@opal_async_helper_poll").count(), 1);
    assert_eq!(recursive.matches("@opal_async_helper_stopped").count(), 2);
    assert!(body("__opal.cold.body.compute").contains("@opal_async_take_helper_stop"));
}

#[test]
fn scalar_scan_symbols_cannot_capture_user_functions() {
    let source = "let opal_string_length_chunked = f(): int64 => 1
let opal_string_index_chunked = f(): int64 => 2
##
  Description: Private source functions do not supply the scan ABI.
##
entry main = async f(): void =>
    let text = 'été'
    let _length = text.length
    let _first = guard text.at(0) into found else 'x'
    let _one = opal_string_length_chunked()
    let _two = opal_string_index_chunked()
    return void
";
    let context = Context::create();
    let module = compile_to_module(&context, Path::new("main.op"), source)
        .map_err(|(errors, _)| format!("{errors:?}"))
        .expect("compile private functions");
    module
        .verify()
        .expect("runtime ABI is distinct from source functions");
}

#[test]
fn synchronous_search_and_repeat_preserve_the_ordinary_runtime_abi() {
    for (source, ordinary, checked) in [
        (
            include_str!("../../../test-projects/async-search-deadline/src/main.op"),
            "@string_find_last_index_of_text(",
            "@opal_std_string_find_last_index_of_text_chunked(",
        ),
        (
            include_str!("../../../test-projects/async-repeat-deadline/src/main.op"),
            "@opal_std_string_repeat(",
            "@opal_std_string_repeat_chunked(",
        ),
    ] {
        let context = Context::create();
        let program = source.replace("async f", "f");
        let module = compile_to_module(&context, Path::new("main.op"), &program)
            .map_err(|(errors, _)| format!("{errors:?}"))
            .expect("compile synchronous text queries");
        module.verify().expect("text query signatures");
        let ir = module.print_to_string().to_string();
        assert!(ir.contains(ordinary));
        assert!(!ir.contains("@opal_async_helper_poll"));
        // A synchronous callback thunk can still use the explicit packet
        // ABI but must not import the scheduler or install an active poll.
        for call in ir
            .lines()
            .filter(|line| line.contains("call void") && line.contains(checked))
        {
            assert!(call.contains("null"), "{call}");
        }
    }
}

#[test]
fn byte_scan_callbacks_do_not_introduce_synchronous_polling() {
    let source = include_str!("../../../test-projects/async-byte-scans/src/main.op");
    let share = include_str!("../../../test-projects/async-share-bytes-callback/src/main.op");
    let compile = |fixture: &str, scheduled| {
        let context = Context::create();
        let program = if scheduled {
            fixture.to_owned()
        } else {
            fixture.replace("async f", "f")
        };
        let module = compile_to_module(&context, Path::new("main.op"), &program)
            .map_err(|(errors, _)| format!("{errors:?}"))
            .expect("compile direct and indirect byte scans");
        module.verify().expect("byte scan signatures");
        module.print_to_string().to_string()
    };
    for scheduled in [false, true] {
        let ir = compile(source, scheduled);
        assert_eq!(ir.contains("@opal_async_helper_poll"), scheduled);
        assert_eq!(
            ir.contains("@opal_std_bytes_find_index_or_chunked"),
            scheduled
        );
        assert_eq!(ir.contains("@__opal.scalar.bytes_count.checked"), scheduled);

        let share_ir = compile(share, scheduled);
        assert!(share_ir.contains("@__opal.scalar.ShareBytes("));
        assert_eq!(
            share_ir.contains("@__opal.scalar.ShareBytes.checked("),
            scheduled
        );
    }
}

#[test]
fn scheduled_scalar_scans_only_poll_on_cancellable_paths() {
    let source = "import string_length as count from standard
##
  Description: Measure a borrowed and an evaluated string.
##
entry main = async f(): void =>
    let text = 'été'
    let _direct = count(text)
    let via: f(string): int64 = count
    let _indirect = via(text)
    let words = [text]
    let _mapped = words.map(count)
    let _bound = text.length
    let _temporary = ('{text}x').length
    let _first = guard text.at(0) into found else 'x'
    return void
";
    for scheduled in [true, false] {
        let context = Context::create();
        let program = if scheduled {
            source.to_owned()
        } else {
            source.replace("async f", "f")
        };
        let module = compile_to_module(&context, Path::new("main.op"), &program)
            .map_err(|(errors, _)| format!("{errors:?}"))
            .expect("compile scan paths");
        let ir = module.print_to_string().to_string();
        let checked = ir
            .matches("call i64 @opal_std_string_length_chunked")
            .count();
        assert_eq!(ir.contains("@opal_std_string_index_chunked"), scheduled);
        assert_eq!(checked, if scheduled { 6 } else { 0 }, "{ir}");
        assert_eq!(ir.contains("@opal_async_helper_poll"), scheduled);
    }
}

#[test]
fn indirect_count_signature_does_not_call_an_unrelated_source_symbol() {
    let context = Context::create();
    let source = "let string_length = f(): int64 => 42
let answer = f(text: string): int64 => string_length()
##
  Description: Do not interpret a source helper as a scalar scan.
##
entry main = async f(): void =>
    let value = answer
    let _result = value('not a scan')
    return void
";
    let module = compile_to_module(&context, Path::new("main.op"), source)
        .map_err(|(errors, _)| format!("{errors:?}"))
        .expect("same-shaped callback");
    module
        .verify()
        .expect("compatible scalar callback declarations");
}

#[test]
fn ordinary_source_has_no_async_slots_or_polling() {
    let context = Context::create();
    let source = include_str!("../../../test-projects/print-types/src/main.op");
    let module = compile_to_module(&context, Path::new("main.op"), source)
        .map_err(|(errors, _)| format!("{errors:?}"))
        .expect("compile fixture");
    place_fixed_slots(&module);
    let original = module.print_to_string();
    lower(&module, None).expect("valid test IR");
    assert_eq!(original.to_bytes(), module.print_to_string().to_bytes());
    let ir = original.to_string();
    assert!(!ir.contains("opal.owner.") && !ir.contains("opal_async_"));
}
