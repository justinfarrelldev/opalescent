#![cfg(feature = "integration")]

use super::*;
use crate::tests::fs_helpers::{unique_probe_target_dir, wait_for_child_output_with_timeout};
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

    wait_for_child_output_with_timeout(child, GENERATED_BINARY_TEST_TIMEOUT, context)
}

#[test]
fn perceus_second_class_reference_cannot_escape() {
    let cases = [
        (
            "return",
            "let leak = f(ref values: int64[]): int64[] =>\n    return values\n",
        ),
        (
            "store in a local",
            "let leak = f(ref values: int64[]): void =>\n    let alias = values\n    return void\n",
        ),
        (
            "store in an array",
            "let leak = f(ref values: int64[]): void =>\n    let aliases = [values]\n    return void\n",
        ),
        (
            "closure capture",
            "let leak = f(ref values: int64[]): void =>\n    let reader = f(): int64 =>\n        return values.length\n    return void\n",
        ),
    ];
    for (label, definition) in cases {
        let source = format!(
            "{definition}\n##\n    Description: A borrowed parameter cannot escape into an owned value.\n##\nentry main = f(): void =>\n    return void\n"
        );
        let context = inkwell::context::Context::create();
        let failure = compile_to_module(&context, Path::new("perceus_borrow_escape.op"), &source)
            .expect_err("second-class reference escape must be rejected");
        let diagnostic = format!("{failure:?}");
        assert!(
            diagnostic.contains("TypeChecker") && diagnostic.contains("second-class borrow"),
            "{label}: expected the borrow escape diagnosis, got {diagnostic}"
        );
    }
}

#[test]
fn perceus_rejects_borrows_of_two_names_for_the_same_payload() {
    let source = include_str!("../../test-projects/perceus-payload-alias/src/main.op");
    let context = inkwell::context::Context::create();
    let failure = compile_to_module(&context, Path::new("perceus_payload_alias.op"), source)
        .expect_err("one RC payload cannot have overlapping mutable and shared borrows");
    let message = format!("{failure:?}");
    assert!(
        message.contains("TypeChecker") && message.contains("overlapping"),
        "expected a type checker alias diagnosis: {message}"
    );
}

#[test]
fn perceus_accepts_disjoint_heap_borrows() -> Result<(), String> {
    let project =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("test-projects/perceus-disjoint-borrow");
    let target_dir = unique_probe_target_dir("perceus-disjoint-borrow");
    prepare_dir(&target_dir).map_err(|error| error.to_string())?;
    let run = compile_project_for_tests(&project, &target_dir, &TargetTriple::host())
        .map_err(|error| error.to_string())
        .and_then(|binary| run_binary_with_timeout(&binary, "disjoint heap borrows"));
    cleanup_dir(&target_dir).map_err(|error| error.to_string())?;
    let output = run?;
    if output.status.success() && String::from_utf8_lossy(&output.stdout).trim() == "2 1" {
        Ok(())
    } else {
        Err(format!(
            "disjoint borrows should preserve both original values: {output:?}"
        ))
    }
}

#[test]
fn perceus_module_values_respect_static_string_lifetime() -> Result<(), String> {
    let project =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("test-projects/perceus-module-owned-values");
    let target_dir = unique_probe_target_dir("perceus-module-owned-values");
    prepare_dir(&target_dir).map_err(|error| error.to_string())?;
    let run = compile_project_for_tests(&project, &target_dir, &TargetTriple::host())
        .map_err(|error| error.to_string())
        .and_then(|binary| run_binary_with_timeout(&binary, "module string RC"));
    cleanup_dir(&target_dir).map_err(|error| error.to_string())?;
    let output = run?;
    if output.status.success() && output.stdout == b"static greeting\nstatic greeting\n" {
        Ok(())
    } else {
        Err(format!(
            "both cache reads should return the same static literal safely: {output:?}"
        ))
    }
}

#[test]
fn perceus_borrowed_import_preserves_the_callee_parameter_modes() -> Result<(), String> {
    let project =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("test-projects/perceus-borrowed-imports");
    let target_dir = unique_probe_target_dir("perceus-borrowed-imports");
    prepare_dir(&target_dir).map_err(|error| error.to_string())?;
    let run = compile_project_for_tests(&project, &target_dir, &TargetTriple::host())
        .map_err(|error| error.to_string())
        .and_then(|binary| run_binary_with_timeout(&binary, "cross-module borrows"));
    cleanup_dir(&target_dir).map_err(|error| error.to_string())?;
    let output = run?;
    if !output.status.success() || String::from_utf8_lossy(&output.stdout).trim() != "42" {
        return Err(format!(
            "aliased import should update the caller's value to 42; status {}, stdout {}, stderr {}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
        ));
    }
    Ok(())
}

#[test]
fn rc_basic_compiles_and_runs() {
    let cwd = std::env::current_dir();
    assert!(
        cwd.is_ok(),
        "current working directory should be readable for integration tests"
    );
    let Ok(cwd_path) = cwd else {
        return;
    };

    let project_dir = cwd_path.join("test-projects/rc-basic");
    let temp_dir = unique_probe_target_dir("rc-basic");
    println!("rc-basic target dir: {}", temp_dir.display());
    let prepare = prepare_dir(&temp_dir);
    assert!(
        prepare.is_ok(),
        "rc-basic target directory should be created"
    );

    let execution_result: Result<(), String> = (|| {
        let binary_result =
            compile_project_for_tests(&project_dir, &temp_dir, &TargetTriple::host());
        let binary_path = match binary_result {
            Ok(path) => path,
            Err(error) => {
                return Err(format!(
                    "rc-basic project should compile into a binary: {error}"
                ));
            }
        };

        let run_output = run_binary_with_timeout(&binary_path, "rc-basic compiled binary")?;
        let stdout = String::from_utf8_lossy(&run_output.stdout);
        if stdout.trim() != "rc-basic: hello world" {
            return Err(format!(
                "rc-basic stdout should equal 'rc-basic: hello world', got: '{stdout}'"
            ));
        }
        if !run_output.status.success() {
            return Err(format!(
                "rc-basic binary should exit with status code 0, got: {:?}",
                run_output.status.code()
            ));
        }
        Ok(())
    })();

    let cleanup = cleanup_dir(&temp_dir);
    assert!(
        cleanup.is_ok(),
        "rc-basic target directory should be removed"
    );
    let failure_message = execution_result.err().unwrap_or_default();
    assert!(
        failure_message.is_empty(),
        "rc-basic should compile, run, and print expected output: {failure_message}"
    );
}

#[test]
fn rc_reuse_compiles_and_runs() {
    let cwd = std::env::current_dir();
    assert!(
        cwd.is_ok(),
        "current working directory should be readable for integration tests"
    );
    let Ok(cwd_path) = cwd else {
        return;
    };

    let project_dir = cwd_path.join("test-projects/rc-reuse");
    let temp_dir = unique_probe_target_dir("rc-reuse");
    println!("rc-reuse target dir: {}", temp_dir.display());
    let prepare = prepare_dir(&temp_dir);
    assert!(
        prepare.is_ok(),
        "rc-reuse target directory should be created"
    );

    let execution_result: Result<(), String> = (|| {
        let binary_result =
            compile_project_for_tests(&project_dir, &temp_dir, &TargetTriple::host());
        let binary_path = match binary_result {
            Ok(path) => path,
            Err(error) => {
                return Err(format!(
                    "rc-reuse project should compile into a binary: {error}"
                ));
            }
        };

        let run_output = run_binary_with_timeout(&binary_path, "rc-reuse compiled binary")?;
        let stdout = String::from_utf8_lossy(&run_output.stdout);
        if stdout.trim() != "rc-reuse: first second" {
            return Err(format!(
                "rc-reuse stdout should equal 'rc-reuse: first second', got: '{stdout}'"
            ));
        }
        if !run_output.status.success() {
            return Err(format!(
                "rc-reuse binary should exit with status code 0, got: {:?}",
                run_output.status.code()
            ));
        }
        Ok(())
    })();

    let cleanup = cleanup_dir(&temp_dir);
    assert!(
        cleanup.is_ok(),
        "rc-reuse target directory should be removed"
    );
    let failure_message = execution_result.err().unwrap_or_default();
    assert!(
        failure_message.is_empty(),
        "rc-reuse should compile, run, and print expected output: {failure_message}"
    );
}

#[test]
fn iterative_drop_compiles_and_runs() {
    let cwd = std::env::current_dir();
    assert!(
        cwd.is_ok(),
        "current working directory should be readable for integration tests"
    );
    let Ok(cwd_path) = cwd else {
        return;
    };

    let project_dir = cwd_path.join("test-projects/iterative-drop");
    let temp_dir = unique_probe_target_dir("iterative-drop");
    println!("iterative-drop target dir: {}", temp_dir.display());
    let prepare = prepare_dir(&temp_dir);
    assert!(
        prepare.is_ok(),
        "iterative-drop target directory should be created"
    );

    let execution_result: Result<(), String> = (|| {
        let binary_result =
            compile_project_for_tests(&project_dir, &temp_dir, &TargetTriple::host());
        let binary_path = match binary_result {
            Ok(path) => path,
            Err(error) => {
                return Err(format!(
                    "iterative-drop project should compile into a binary: {error}"
                ));
            }
        };

        let run_output = run_binary_with_timeout(&binary_path, "iterative-drop compiled binary")?;
        let stdout = String::from_utf8_lossy(&run_output.stdout);
        if stdout.trim() != "iterative-drop: done" {
            return Err(format!(
                "iterative-drop stdout should equal 'iterative-drop: done', got: '{stdout}'"
            ));
        }
        if !run_output.status.success() {
            return Err(format!(
                "iterative-drop binary should exit with status code 0, got: {:?}",
                run_output.status.code()
            ));
        }
        Ok(())
    })();

    let cleanup = cleanup_dir(&temp_dir);
    assert!(
        cleanup.is_ok(),
        "iterative-drop target directory should be removed"
    );
    let failure_message = execution_result.err().unwrap_or_default();
    assert!(
        failure_message.is_empty(),
        "iterative-drop should compile, run, and print expected output: {failure_message}"
    );
}

#[test]
fn weak_ref_compiles_and_runs() {
    let cwd = std::env::current_dir();
    assert!(
        cwd.is_ok(),
        "current working directory should be readable for integration tests"
    );
    let Ok(cwd_path) = cwd else {
        return;
    };

    let project_dir = cwd_path.join("test-projects/weak-ref");
    let temp_dir = unique_probe_target_dir("weak-ref");
    println!("weak-ref target dir: {}", temp_dir.display());
    let prepare = prepare_dir(&temp_dir);
    assert!(
        prepare.is_ok(),
        "weak-ref target directory should be created"
    );

    let execution_result: Result<(), String> = (|| {
        let binary_result =
            compile_project_for_tests(&project_dir, &temp_dir, &TargetTriple::host());
        let binary_path = match binary_result {
            Ok(path) => path,
            Err(error) => {
                return Err(format!(
                    "weak-ref project should compile into a binary: {error}"
                ));
            }
        };

        let run_output = run_binary_with_timeout(&binary_path, "weak-ref compiled binary")?;
        let stdout = String::from_utf8_lossy(&run_output.stdout);
        if stdout.trim() != "weak-ref: ok" {
            return Err(format!(
                "weak-ref stdout should equal 'weak-ref: ok', got: '{stdout}'"
            ));
        }
        if !run_output.status.success() {
            return Err(format!(
                "weak-ref binary should exit with status code 0, got: {:?}",
                run_output.status.code()
            ));
        }
        Ok(())
    })();

    let cleanup = cleanup_dir(&temp_dir);
    assert!(
        cleanup.is_ok(),
        "weak-ref target directory should be removed"
    );
    let failure_message = execution_result.err().unwrap_or_default();
    assert!(
        failure_message.is_empty(),
        "weak-ref should compile, run, and print expected output: {failure_message}"
    );
}
