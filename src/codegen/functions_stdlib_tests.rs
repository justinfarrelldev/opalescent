use super::*;

#[test]
fn windows_specialized_calls_supply_result_storage() {
    let source = "import type TerminalInputSequenceTimeoutMilliseconds, TerminalControlCode from 'standard.terminal'
##
  Description: Verify hidden result storage for custom runtime expression lowering.
##
entry main = async f(): void errors InvalidFrameRateError, ConstraintViolationError =>
    let _clock = propagate new FrameClock:
        frames_per_second: 30
    let _timeout = propagate constrain TerminalInputSequenceTimeoutMilliseconds from 25 as int32
    let _code = propagate constrain TerminalControlCode from 17 as uint8
    return void
";
    for triple in ["x86_64-pc-windows-msvc", "x86_64-pc-windows-gnu"] {
        let target = crate::build_system::parse_target_triple(triple).expect("Windows target");
        let context = inkwell::context::Context::create();
        let module = crate::compiler::compile_to_module_for_target(
            &context,
            std::path::Path::new("main.op"),
            source,
            &target,
        )
        .map_err(|(errors, _)| format!("{errors:?}"))
        .expect("specialized callers");
        module.verify().expect("valid calls");
        let ir = module.print_to_string().to_string();
        for symbol in [
            "frame_clock_new",
            "opal_terminal_constrain_i32_range",
            "opal_terminal_constrain_u8_control_code",
        ] {
            let call = format!("call void @{symbol}({{ i8*, i8* }}*");
            assert!(ir.contains(&call), "missing {call} in {ir}");
        }
    }
}

#[test]
fn stdlib_names_registry_exists_and_has_correct_count() {
    assert_eq!(
        STDLIB_NAMES.len()
            + STRING_STDLIB_NAMES.len()
            + terminal_session::TERMINAL_SESSION_RUNTIME_NAMES.len(),
        203
    );
    assert!(is_stdlib_runtime_name("script_storage"));
    assert!(is_stdlib_runtime_name("attempt_file"));
    assert!(is_stdlib_runtime_name("string_is_unicode_letter"));
    assert!(is_stdlib_runtime_name("local_civil_seconds"));
    assert!(is_stdlib_runtime_name("bytes_count"));
    assert!(is_stdlib_runtime_name("opal_runtime_error"));
    assert!(is_stdlib_runtime_name("print"));
    assert!(is_stdlib_runtime_name("println"));
    assert!(is_stdlib_runtime_name("random_int32"));
    assert!(is_stdlib_runtime_name("int64_to_int32"));
    assert!(!is_stdlib_runtime_name("int8_to_int16"));
    assert!(is_stdlib_runtime_name("current_working_directory_sync"));
    assert!(is_stdlib_runtime_name("exit_process"));
    assert!(is_stdlib_runtime_name("string_builder_push"));
}
