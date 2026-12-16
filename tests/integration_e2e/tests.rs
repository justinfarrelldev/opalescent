#![cfg(feature = "integration")]

use self::fs_helpers::unique_probe_target_dir;
use super::*;
use std::process::Stdio;
use std::time::Duration;

const GENERATED_BINARY_TEST_TIMEOUT: Duration = Duration::from_secs(30);

fn run_binary_with_timeout(
    binary_path: &Path,
    context: &str,
) -> Result<std::process::Output, String> {
    let child = std::process::Command::new(binary_path)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| format!("{context} should execute: {error}"))?;

    fs_helpers::wait_for_child_output_with_timeout(child, GENERATED_BINARY_TEST_TIMEOUT, context)
}
mod bytes_stdlib;
mod compile_failures;
mod compiler_owned_string_semantics;
mod fs_absolute_path_sync;
mod fs_append_file_string;
mod fs_append_log;
mod fs_copy_file;
mod fs_delete_directory_recursive;
mod fs_dir_inventory;
mod fs_directories;
mod fs_join_path_components;
mod fs_metadata;
mod fs_normalize_path;
mod fs_path_from;
mod fs_path_helpers_query;
mod fs_predicates;
mod fs_read_bytes;
mod fs_read_first_line;
mod fs_read_lines;
mod fs_read_text;
mod fs_read_text_lines;
mod fs_rename_path;
mod fs_write_file_bytes;
mod fs_write_file_string;
mod fs_write_text_atomic;
mod runtime_objects;
// The following integration test modules are planned but their files do not
// yet exist; they are commented out so `cargo fmt` can resolve the module
// tree. Re-enable each `mod` line when the corresponding `.rs` file is added.
mod fs_markdown_roundtrip;
mod fs_path_manipulation;
mod game_of_life;
mod game_of_life_full_memory_stress;
mod guard_optional_binding;
mod guard_shorthand;
mod guard_stmt;
// mod fs_management;
// mod fs_reading;
// mod fs_writing;
// mod fs_directory;
// mod fs_permissions;
mod call_temp_leak_regressions;
mod fs_directory_operations;
pub mod fs_helpers;
mod fs_rerunnability;
pub mod fs_state_guard;
mod interactive_io;
mod memory_model_counters;
mod module_interface_layout_manifests;
mod multiple_returns_projects;
mod numeric_conversions;
mod op_cat;
mod process_api_smoke;
mod process_cwd;
mod process_env;
mod process_exit;
mod process_paths;
mod project_execution;
mod project_execution_rc;
mod proposal_docs;
mod rc_counter_negative_fixture;
mod rc_store_leak_regressions;
mod record_array_ownership;
mod record_update_syntax;
mod scope_leak_counters;
mod standard_helpers;
mod stdout_text_stdlib;
mod stdout_writer_stdlib;
mod string_builder_stdlib;
mod string_editing_primitives;
mod string_indexing;
mod string_indexing_bounds;
mod string_join_stdlib;
mod string_stdlib_failures;
mod string_stdlib_projects;
mod string_stdlib_success;
mod terminal_aggregate;
mod terminal_core_prerequisites;
mod terminal_generated_testing;
mod terminal_session_input_gated;
mod terminal_simple_editor;
mod terminal_stdlib;
mod terminal_text_layout;
mod time_stdlib;

mod stdlib_error_family_test_projects;
mod warning_diagnostics;

#[cfg(feature = "windows-wine")]
mod windows_wine;

#[test]
fn smoke_void_program_compiles_links_and_runs() {
    let temp_dir = unique_probe_target_dir("smoke");
    let prepare = prepare_dir(&temp_dir);
    assert!(prepare.is_ok(), "smoke temp directory should be created");

    let source = "##\n    Description: Entry point for the smoke test program run\n##\nentry main = f(): void => { return void }";
    let binary_result = compile_program_for_tests(
        Path::new("test-projects/_smoke/src/main.op"),
        source,
        &temp_dir,
        &TargetTriple::host(),
    );
    assert!(
        binary_result.is_ok(),
        "smoke source should compile to a runnable binary"
    );
    let Ok(binary_path) = binary_result else {
        return;
    };

    let run_output_result = run_binary_with_timeout(&binary_path, "compiled smoke binary");
    assert!(
        run_output_result.is_ok(),
        "compiled smoke binary should execute"
    );
    let Ok(run_output) = run_output_result else {
        return;
    };

    assert!(
        run_output.status.success(),
        "compiled smoke binary should exit successfully"
    );
    assert!(
        run_output.stdout.is_empty(),
        "compiled smoke binary should not print anything"
    );

    let cleanup = cleanup_dir(&temp_dir);
    assert!(cleanup.is_ok(), "smoke temp directory should be removed");
}

#[test]
fn emit_object_file_creates_valid_object() {
    let temp_dir = unique_probe_target_dir("emit");
    let prepare = prepare_dir(&temp_dir);
    assert!(prepare.is_ok(), "emit temp directory should be created");

    let context = inkwell::context::Context::create();
    let source = "##\n    Description: Entry point used for object emission validation\n##\nentry main = f(): void => { return void }";
    let module_result = compile_to_module(&context, Path::new("test.op"), source);
    assert!(
        module_result.is_ok(),
        "source should compile into an LLVM module for object emission"
    );
    let Ok(module) = module_result else {
        return;
    };

    let object_path = temp_dir.join("program.o");
    let emit_result = emit_object_file(&module, &object_path, &TargetTriple::host());
    assert!(emit_result.is_ok(), "object emission should succeed");

    assert!(
        object_path.exists(),
        "object file should exist after emission"
    );

    let metadata_result = fs::metadata(&object_path);
    assert!(
        metadata_result.is_ok(),
        "object metadata should be readable"
    );
    let Ok(metadata) = metadata_result else {
        return;
    };
    assert!(
        metadata.len() > 0,
        "object file should be non-empty after emission"
    );

    let cleanup = cleanup_dir(&temp_dir);
    assert!(cleanup.is_ok(), "emit temp directory should be removed");
}

#[test]
fn link_produces_executable() {
    let temp_dir = unique_probe_target_dir("link");
    let prepare = prepare_dir(&temp_dir);
    assert!(prepare.is_ok(), "link temp directory should be created");

    let context = inkwell::context::Context::create();
    let source = "##\n    Description: Entry point used for linker executable validation\n##\nentry main = f(): void => { return void }";
    let module_result = compile_to_module(&context, Path::new("test.op"), source);
    assert!(
        module_result.is_ok(),
        "source should compile into an LLVM module for linking"
    );
    let Ok(module) = module_result else {
        return;
    };

    let object_path = temp_dir.join("program.o");
    let binary_path = temp_dir.join("program");

    let emit_result = emit_object_file(&module, &object_path, &TargetTriple::host());
    assert!(
        emit_result.is_ok(),
        "object emission should succeed before linking"
    );

    let link_result = link_object_file_for_tests(&object_path, &binary_path, &TargetTriple::host());
    assert!(
        link_result.is_ok(),
        "link step should produce an executable"
    );
    let Ok(linked_binary) = link_result else {
        return;
    };

    assert!(
        linked_binary.exists(),
        "linked binary should exist at requested output path"
    );

    #[cfg(unix)]
    {
        let metadata_result = fs::metadata(&linked_binary);
        assert!(
            metadata_result.is_ok(),
            "linked binary metadata should be readable on unix"
        );
        let Ok(metadata) = metadata_result else {
            return;
        };
        let mode = metadata.permissions().mode();
        assert!(
            mode & 0o111 != 0,
            "linked output should have executable bits on unix"
        );
    }

    let cleanup = cleanup_dir(&temp_dir);
    assert!(cleanup.is_ok(), "link temp directory should be removed");
}

#[test]
fn hello_world_compiles_links_and_runs() {
    let temp_dir = unique_probe_target_dir("hello-world");
    let prepare = prepare_dir(&temp_dir);
    assert!(
        prepare.is_ok(),
        "hello-world target directory should be created"
    );

    let execution_result: Result<(), String> = (|| {
        let source_path = Path::new("test-projects/hello-world/src/main.op");
        let source_result = fs::read_to_string(source_path);
        let source_str = match source_result {
            Ok(contents) => contents,
            Err(error) => {
                return Err(format!(
                    "hello-world source file should be readable from disk: {error}"
                ));
            }
        };

        let binary_result = compile_program_for_tests(
            source_path,
            source_str.as_str(),
            &temp_dir,
            &TargetTriple::host(),
        );
        let binary_path = match binary_result {
            Ok(path) => path,
            Err(error) => {
                return Err(format!(
                    "hello-world source should compile and link into a binary: {error}"
                ));
            }
        };

        let run_output = run_binary_with_timeout(&binary_path, "hello-world compiled binary")?;

        let stdout = String::from_utf8_lossy(&run_output.stdout);
        if !stdout.contains("Hello world") {
            return Err(format!(
                "hello-world binary stdout should contain exact greeting 'Hello world', got: '{stdout}'"
            ));
        }

        if !run_output.status.success() {
            return Err(format!(
                "hello-world binary should exit with status code 0, got: {:?}",
                run_output.status.code()
            ));
        }

        Ok(())
    })();

    let cleanup = cleanup_dir(&temp_dir);
    assert!(
        cleanup.is_ok(),
        "hello-world target directory should be removed"
    );

    let failure_message = match execution_result {
        Ok(()) => String::new(),
        Err(message) => message,
    };
    assert!(
        failure_message.is_empty(),
        "hello-world end-to-end flow should compile, link, run, print greeting, and exit cleanly: {failure_message}"
    );
}

#[test]
fn fib_recursive_compiles_links_and_runs() {
    let temp_dir = unique_probe_target_dir("fib-recursive");
    let prepare = prepare_dir(&temp_dir);
    assert!(
        prepare.is_ok(),
        "fib-recursive target directory should be created"
    );

    let execution_result: Result<(), String> = (|| {
        let source_path = Path::new("test-projects/fib-recursive/src/main.op");
        let source_result = fs::read_to_string(source_path);
        let source_str = match source_result {
            Ok(contents) => contents,
            Err(error) => {
                return Err(format!(
                    "fib-recursive source file should be readable from disk: {error}"
                ));
            }
        };

        let binary_result = compile_program_for_tests(
            source_path,
            source_str.as_str(),
            &temp_dir,
            &TargetTriple::host(),
        );
        let binary_path = match binary_result {
            Ok(path) => path,
            Err(error) => {
                return Err(format!(
                    "fib-recursive source should compile and link into a binary: {error}"
                ));
            }
        };

        let run_output = run_binary_with_timeout(&binary_path, "fib-recursive compiled binary")?;

        let stdout = String::from_utf8_lossy(&run_output.stdout);
        if !stdout.contains("fib(10) = 55") {
            return Err(format!(
                "fib-recursive binary stdout should contain 'fib(10) = 55', got: '{stdout}'"
            ));
        }

        if !run_output.status.success() {
            return Err(format!(
                "fib-recursive binary should exit with status code 0, got: {:?}",
                run_output.status.code()
            ));
        }

        Ok(())
    })();

    let cleanup = cleanup_dir(&temp_dir);
    assert!(
        cleanup.is_ok(),
        "fib-recursive target directory should be removed"
    );

    let failure_message = match execution_result {
        Ok(()) => String::new(),
        Err(message) => message,
    };
    assert!(
        failure_message.is_empty(),
        "fib-recursive end-to-end flow should compile, link, run, print fibonacci result, and exit cleanly: {failure_message}"
    );
}

#[test]
fn fib_iterative_compiles_links_and_runs() {
    let temp_dir = unique_probe_target_dir("fib-iterative");
    let prepare = prepare_dir(&temp_dir);
    assert!(
        prepare.is_ok(),
        "fib-iterative target directory should be created"
    );

    let execution_result: Result<(), String> = (|| {
        let source_path = Path::new("test-projects/fib-iterative/src/main.op");
        let source_result = fs::read_to_string(source_path);
        let source_str = match source_result {
            Ok(contents) => contents,
            Err(error) => {
                return Err(format!(
                    "fib-iterative source file should be readable from disk: {error}"
                ));
            }
        };

        let binary_result = compile_program_for_tests(
            source_path,
            source_str.as_str(),
            &temp_dir,
            &TargetTriple::host(),
        );
        let binary_path = match binary_result {
            Ok(path) => path,
            Err(error) => {
                return Err(format!(
                    "fib-iterative source should compile and link into a binary: {error}"
                ));
            }
        };

        let run_output = run_binary_with_timeout(&binary_path, "fib-iterative compiled binary")?;

        let stdout = String::from_utf8_lossy(&run_output.stdout);
        if !stdout.contains("fib(10) = 55") {
            return Err(format!(
                "fib-iterative binary stdout should contain 'fib(10) = 55', got: '{stdout}'"
            ));
        }

        if !run_output.status.success() {
            return Err(format!(
                "fib-iterative binary should exit with status code 0, got: {:?}",
                run_output.status.code()
            ));
        }

        Ok(())
    })();

    let cleanup = cleanup_dir(&temp_dir);
    assert!(
        cleanup.is_ok(),
        "fib-iterative target directory should be removed"
    );

    let failure_message = match execution_result {
        Ok(()) => String::new(),
        Err(message) => message,
    };
    assert!(
        failure_message.is_empty(),
        "fib-iterative end-to-end flow should compile, link, run, print fibonacci result, and exit cleanly: {failure_message}"
    );
}

#[test]
fn loop_expression_break_value_compiles_and_runs() {
    let temp_dir = unique_probe_target_dir("loop-expr");
    let prepare = prepare_dir(&temp_dir);
    assert!(
        prepare.is_ok(),
        "loop-expr temp directory should be created"
    );

    let source = "
import int64_to_string from standard

##
    Description: Entry point for expression loop break value test
##
entry main = f(args: string[]): void =>
    let result = loop =>
        break result: 42
    print(int64_to_string(result))
    return void
";

    let execution_result: Result<(), String> = (|| {
        let binary_result = compile_program_for_tests(
            Path::new("test-projects/_loop_expr/src/main.op"),
            source,
            &temp_dir,
            &TargetTriple::host(),
        );
        if binary_result.is_err() {
            return Err(format!(
                "loop expression source should compile: {:?}",
                binary_result.err()
            ));
        }
        let binary_path = binary_result.expect("compile succeeded");

        let run_output = run_binary_with_timeout(&binary_path, "loop expression binary")?;

        let stdout = String::from_utf8_lossy(&run_output.stdout);
        if !stdout.contains("42") {
            return Err(format!(
                "loop expression binary stdout should contain '42', got: '{stdout}'"
            ));
        }

        if !run_output.status.success() {
            return Err(format!(
                "loop expression binary should exit with status code 0, got: {:?}",
                run_output.status.code()
            ));
        }

        Ok(())
    })();

    let cleanup = cleanup_dir(&temp_dir);
    assert!(
        cleanup.is_ok(),
        "loop-expr target directory should be removed"
    );

    let failure_message = match execution_result {
        Ok(()) => String::new(),
        Err(message) => message,
    };
    assert!(
        failure_message.is_empty(),
        "loop expression should compile, run, print '42', and exit cleanly: {failure_message}"
    );
}
