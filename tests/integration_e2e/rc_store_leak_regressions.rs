#![cfg(feature = "integration")]

use super::fs_helpers::unique_probe_target_dir;
use super::*;
use serial_test::serial;
use std::path::{Path, PathBuf};
use std::process::Command;

const RC_STORE_HARNESS_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn compile_rc_store_binary(
    temp_dir: &Path,
    fixture_name: &str,
    source: &str,
) -> Result<PathBuf, String> {
    let context = inkwell::context::Context::create();
    let source_path = Path::new(fixture_name);
    let module = compile_to_module(&context, source_path, source)
        .map_err(|error| format!("{fixture_name} should compile into an LLVM module: {error:?}"))?;

    let object_path = temp_dir.join("fixture.o");
    emit_object_file(&module, &object_path, &TargetTriple::host())
        .map_err(|error| format!("{fixture_name} object emission should succeed: {error}"))?;
    link_rc_counter_harness(temp_dir, fixture_name, &[object_path])
}

fn link_rc_counter_harness(
    temp_dir: &Path,
    fixture_name: &str,
    object_paths: &[PathBuf],
) -> Result<PathBuf, String> {
    let harness_bin = temp_dir.join("rc_store_harness");
    let fixture_path =
        repo_root().join("tests/integration_e2e/fixtures/rc_store_leak_regressions.c");

    let mut compile_command = Command::new("cc");
    if fixture_name == "perceus_host_observer.op" {
        compile_command.arg("tests/integration_e2e/fixtures/perceus_host_observer.c");
    }
    compile_command
        .arg("-std=gnu11")
        .arg("-DOPAL_ENABLE_INTERNAL_TESTING")
        .arg("-no-pie")
        .arg("-I.")
        .arg("runtime/opal_runtime.c")
        .arg("runtime/opal_error.c")
        .arg("runtime/opal_io.c")
        .arg("runtime/opal_print.c")
        .arg("runtime/opal_rng.c")
        .arg("runtime/opal_parse.c")
        .arg("runtime/opal_string.c")
        .arg("runtime/opal_bytes.c")
        .arg("runtime/opal_rc.c")
        .arg("runtime/opal_fs.c")
        .args(object_paths)
        .arg(&fixture_path)
        .arg("-o")
        .arg(&harness_bin)
        .current_dir(repo_root());

    let compile = run_command_output_with_timeout(
        &mut compile_command,
        RC_STORE_HARNESS_TIMEOUT,
        "rc store leak harness compile command",
    )?;

    if !compile.status.success() {
        return Err(format!(
            "rc store leak harness compile should succeed for {fixture_name}, status={:?}, stdout='{}', stderr='{}'",
            compile.status.code(),
            String::from_utf8_lossy(&compile.stdout),
            String::from_utf8_lossy(&compile.stderr)
        ));
    }

    Ok(harness_bin)
}

#[test]
#[serial]
fn perceus_exported_function_preserves_host_observers() {
    let output = execute_rc_store_case(
        "perceus-host-observer",
        "perceus_host_observer.op",
        include_str!("../../test-projects/perceus-host-observer/src/main.op"),
    )
    .expect("standalone host observer fixture");
    assert!(
        output.lines().any(|line| line == "still live: host"),
        "{output}"
    );
}

fn run_rc_store_case(temp_dir: &Path, fixture_name: &str, source: &str) -> Result<String, String> {
    let harness_bin = compile_rc_store_binary(temp_dir, fixture_name, source)?;
    run_rc_counter_harness(&harness_bin, fixture_name)
}

fn run_rc_counter_harness(harness_bin: &Path, fixture_name: &str) -> Result<String, String> {
    let output = run_binary_output_with_timeout(
        harness_bin,
        RC_STORE_HARNESS_TIMEOUT,
        "rc store leak harness",
    )?;

    drop(std::fs::remove_file(harness_bin));

    if !output.status.success() {
        return Err(format!(
            "rc store leak harness should exit 0 for {fixture_name}, status={:?}, stdout='{}', stderr='{}'",
            output.status.code(),
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        ));
    }

    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

fn parse_counter_line(stdout: &str, label: &str) -> Result<(usize, usize, usize), String> {
    let Some(line) = stdout
        .lines()
        .find(|line| line.starts_with(&format!("rc_store_counter:{label} alloc=")))
    else {
        return Err(format!(
            "rc store output should include 'rc_store_counter:{label} alloc=', got stdout: {stdout}"
        ));
    };

    let mut alloc: Option<usize> = None;
    let mut free: Option<usize> = None;
    let mut live_count: Option<usize> = None;

    for token in line.split_whitespace() {
        if let Some(value) = token.strip_prefix("alloc=") {
            alloc = value.parse::<usize>().ok();
        } else if let Some(value) = token.strip_prefix("free=") {
            free = value.parse::<usize>().ok();
        } else if let Some(value) = token.strip_prefix("live=") {
            live_count = value.parse::<usize>().ok();
        }
    }

    let Some(alloc_count) = alloc else {
        return Err(format!(
            "rc store output line should include parseable alloc count for {label}, line='{line}', stdout: {stdout}"
        ));
    };
    let Some(free_count) = free else {
        return Err(format!(
            "rc store output line should include parseable free count for {label}, line='{line}', stdout: {stdout}"
        ));
    };
    let Some(live_count) = live_count else {
        return Err(format!(
            "rc store output line should include parseable live count for {label}, line='{line}', stdout: {stdout}"
        ));
    };

    Ok((alloc_count, free_count, live_count))
}

fn parse_metric(stdout: &str, prefix: &str) -> Result<usize, String> {
    let Some(line) = stdout.lines().find(|line| line.starts_with(prefix)) else {
        return Err(format!(
            "rc store output should include '{prefix}<number>', got stdout: {stdout}"
        ));
    };

    let value = line
        .split_once('=')
        .and_then(|(_, parsed)| parsed.trim().parse::<usize>().ok())
        .ok_or_else(|| {
            format!(
                "rc store metric line should include parseable usize for prefix '{prefix}', line='{line}', stdout: {stdout}"
            )
        })?;

    Ok(value)
}

fn assert_rc_store_balanced(stdout: &str, test_name: &str) -> Result<(), String> {
    let (array_alloc, array_free, array_live) = parse_counter_line(stdout, "arrays")?;
    let live_heap = parse_metric(stdout, "rc_store_live_heap_bytes=")?;
    let peak_heap = parse_metric(stdout, "rc_store_peak_heap_bytes=")?;

    if array_alloc == 0 {
        return Err(format!(
            "{test_name} should exercise array allocations, got stdout: {stdout}"
        ));
    }

    if array_free != array_alloc || array_live != 0 {
        return Err(format!(
            "{test_name} should balance array counters (alloc={array_alloc}, free={array_free}, live={array_live}), stdout: {stdout}"
        ));
    }

    if live_heap != 0 {
        return Err(format!(
            "{test_name} should end with zero live heap bytes, got live_heap={live_heap}, stdout: {stdout}"
        ));
    }

    if peak_heap == 0 {
        return Err(format!(
            "{test_name} should report non-zero peak heap bytes for exercised allocations, got stdout: {stdout}"
        ));
    }

    if !stdout.contains("rc_store_counter_status=balanced") {
        return Err(format!(
            "{test_name} should report rc_store_counter_status=balanced, got stdout: {stdout}"
        ));
    }

    if !stdout.contains("rc_store_heap_status=balanced") {
        return Err(format!(
            "{test_name} should report rc_store_heap_status=balanced, got stdout: {stdout}"
        ));
    }

    Ok(())
}

fn execute_rc_store_case(
    test_name: &str,
    fixture_name: &str,
    source: &str,
) -> Result<String, String> {
    let temp_dir = unique_probe_target_dir(test_name);
    prepare_dir(&temp_dir)
        .map_err(|error| format!("{test_name} temp directory should be created: {error}"))?;

    let execution_result = run_rc_store_case(&temp_dir, fixture_name, source);
    let cleanup_result = cleanup_dir(&temp_dir)
        .map_err(|error| format!("{test_name} temp directory should be removed: {error}"));

    match (execution_result, cleanup_result) {
        (Ok(stdout), Ok(())) => Ok(stdout),
        (Err(error), Ok(())) => Err(error),
        (Ok(_), Err(cleanup_error)) => Err(cleanup_error),
        (Err(execution_error), Err(cleanup_error)) => Err(format!(
            "{execution_error}; additional cleanup failure: {cleanup_error}"
        )),
    }
}

fn run_rc_store_test_case(test_name: &str, fixture_name: &str, source: &str) {
    let execution_result = execute_rc_store_case(test_name, fixture_name, source)
        .and_then(|stdout| assert_rc_store_balanced(&stdout, test_name));

    let failure_message = execution_result.err().unwrap_or_default();
    assert!(
        failure_message.is_empty(),
        "{test_name} should complete with balanced rc store counters and heap accounting: {failure_message}"
    );
}

#[test]
fn perceus_for_loop_owns_its_snapshot_and_live_iteration() {
    let source = include_str!("../../test-projects/perceus-iterator-owners/src/main.op");
    let result = execute_rc_store_case(
        "perceus-iterator-owners",
        "perceus_iterator_owners.op",
        source,
    )
    .and_then(|stdout| {
        assert!(
            stdout.starts_with("11\n12\n21\n22\n90\ntext:22\nstop:6\n"),
            "the snapshot and returned element must remain independently alive: {stdout}"
        );
        assert_rc_store_balanced(&stdout, "perceus-iterator-owners")
    });
    assert_eq!(
        result,
        Ok(()),
        "fallthrough, break and return must each release the right loop owners"
    );
}

#[test]
fn perceus_shadowed_owners_release_by_binding_not_name() {
    let source = include_str!("../../test-projects/perceus-shadowed-owners/src/main.op");
    let result = execute_rc_store_case(
        "perceus-shadowed-owners",
        "perceus_shadowed_owners.op",
        source,
    )
    .and_then(|stdout| {
        assert!(
            stdout.starts_with("22 11\n32\n31\n42\n"),
            "outer and inner owners are distinct: {stdout}"
        );
        assert_rc_store_balanced(&stdout, "perceus-shadowed-owners")
    });
    assert_eq!(
        result,
        Ok(()),
        "return should transfer only the visible owner and release the shadowed one"
    );
}

#[test]
fn perceus_named_guard_expression_owns_its_result_on_both_edges() {
    let source = include_str!("../../test-projects/perceus-guard-expression-owners/src/main.op");
    let result = execute_rc_store_case(
        "perceus-guard-expression-owners",
        "perceus_guard_expression_owners.op",
        source,
    )
    .and_then(|stdout| {
        assert!(
            stdout.starts_with("fallback:7\nfallback:7\nreplace:8\n"),
            "the fallback must read the outer slot and initialize the new one: {stdout}"
        );
        parse_metric(&stdout, "rc_store_live_heap_bytes=")
    });
    assert_eq!(
        result,
        Ok(0),
        "the guard binding and expression result must release independent references"
    );
}

#[test]
fn perceus_return_allocations_reuse_and_release_partially_evaluated_results() {
    let source = include_str!("../../test-projects/perceus-return-owners/src/main.op");
    let result = execute_rc_store_case("perceus-return-owners", "perceus_return_owners.op", source)
        .and_then(|stdout| {
            assert!(
                stdout.starts_with("1\n22\n-1\n"),
                "allocating return or rollback changed the result: {stdout}"
            );
            assert_rc_store_balanced(&stdout, "perceus-return-owners")?;
            parse_counter_line(&stdout, "arrays")
        });
    assert_eq!(
        result,
        Ok((3, 3, 0)),
        "successful return should reuse, and failed return must clean provisional results"
    );
}

#[test]
fn perceus_tracks_dead_owners_on_each_branch_edge() {
    let source = include_str!("../../test-projects/perceus-branch-liveness/src/main.op");
    let result = execute_rc_store_case(
        "perceus-branch-liveness",
        "perceus_branch_liveness.op",
        source,
    )
    .and_then(|stdout| {
        assert!(
            stdout.starts_with("11\n22\n11\n1\n44\n33\n"),
            "reuse must not invalidate the untaken branch or a value live at the join: {stdout}"
        );
        assert_rc_store_balanced(&stdout, "perceus-branch-liveness")?;
        parse_counter_line(&stdout, "arrays")
    });
    assert_eq!(
        result,
        Ok((4, 4, 0)),
        "only the dead outer owner on the taken branch should be recycled"
    );
}

#[test]
fn perceus_functional_append_reuses_only_dead_unique_capacity() {
    let source = include_str!("../../test-projects/perceus-functional-append/src/main.op");
    let result = execute_rc_store_case(
        "perceus-functional-append",
        "perceus_functional_append.op",
        source,
    )
    .and_then(|stdout| {
        assert!(
            stdout.starts_with("4 5 5\n"),
            "append must keep shared arrays unchanged: {stdout}"
        );
        assert_rc_store_balanced(&stdout, "perceus-functional-append")?;
        parse_counter_line(&stdout, "arrays")
    });
    assert_eq!(
        result,
        Ok((3, 3, 0)),
        "two appends should reuse; the shared append must allocate"
    );
}

#[test]
fn perceus_fallback_does_not_end_an_observable_local_lifetime() {
    let source = include_str!("../../test-projects/perceus-observable-fallback/src/main.op");
    let result = execute_rc_store_case(
        "perceus-observable-fallback",
        "perceus_observable_fallback.op",
        source,
    )
    .and_then(|stdout| {
        assert!(
            stdout.starts_with("append: 2 3\narray: 11 22\nstring: old:7 new:8\n"),
            "fallback allocations must leave observed inputs alive until their scope ends: {stdout}"
        );
        assert_rc_store_balanced(&stdout, "perceus-observable-fallback")
    });
    assert_eq!(
        result,
        Ok(()),
        "all storage should be released at scope exit, not before an upgrade"
    );
}

#[test]
fn perceus_reconstructs_owned_array_at_assignment_after_reading_old_value() {
    let source = include_str!("../../test-projects/perceus-array-assignment/src/main.op");
    let result = execute_rc_store_case(
        "perceus-array-assignment",
        "perceus_array_assignment.op",
        source,
    )
    .and_then(|stdout| {
        assert_rc_store_balanced(&stdout, "perceus-array-assignment")?;
        assert!(
            stdout.lines().any(|line| line == "11 12"),
            "the assignment must read the old array before reusing it: {stdout}"
        );
        parse_counter_line(&stdout, "arrays")
    });
    assert_eq!(
        result,
        Ok((1, 1, 0)),
        "same-layout reassignment in a loop should recycle the original array every iteration"
    );
}

#[test]
fn perceus_string_reassignment_transfers_recycled_storage() {
    let source = include_str!("../../test-projects/perceus-string-assignment/src/main.op");
    let result = execute_rc_store_case(
        "perceus-string-assignment",
        "perceus_string_assignment.op",
        source,
    )
    .and_then(|stdout| {
        assert!(
            stdout.starts_with("item:42\nself:9\n"),
            "operands must survive through interpolation's final formatting pass: {stdout}"
        );
        parse_counter_line(&stdout, "strings")
    });
    assert_eq!(
        result,
        Ok((3, 3, 0)),
        "recycle dead storage, but not the operand of an in-progress render"
    );
}

#[test]
fn perceus_equal_size_dynamic_strings_recycle_a_dead_buffer() {
    let source = include_str!("../../test-projects/perceus-string-reuse/src/main.op");
    let result = execute_rc_store_case("perceus-string-reuse", "perceus_string_reuse.op", source)
        .and_then(|stdout| {
            assert!(
                stdout.starts_with("7\nitem:42\nnew:23\nexpired\n"),
                "reuse must render correct output: {stdout}"
            );
            parse_counter_line(&stdout, "strings")
        });
    assert_eq!(
        result,
        Ok((3, 3, 0)),
        "only the second interpolation may reuse the first buffer; weak observation prevents reuse"
    );
}

#[test]
fn perceus_invalid_weak_target_is_a_type_error_even_under_import_alias() {
    let source = include_str!("../../test-projects/perceus-invalid-weak-target/src/main.op");
    let context = inkwell::context::Context::create();
    let result = compile_to_module(&context, Path::new("invalid_weak_target.op"), source);
    let failure = result.expect_err("weak reference to an inline integer must be rejected");
    let message = format!("{failure:?}");
    assert!(
        message.contains("TypeChecker")
            && message.contains("weak_ref requires an RC-managed target"),
        "expected a type error, not a lowering failure: {message}"
    );
}

#[test]
fn perceus_weak_guard_consumes_call_results() {
    let source = include_str!("../../test-projects/perceus-weak-subjects/src/main.op");
    let result = execute_rc_store_case("perceus-weak-subjects", "perceus_weak_subjects.op", source)
        .and_then(|stdout| {
            assert!(
                stdout.starts_with("2\n7\n2\n7\n2\nWeakReferenceExpiredError\n"),
                "unexpected upgrade result: {stdout}"
            );
            assert_rc_store_balanced(&stdout, "perceus-weak-subjects")
        });
    assert_eq!(
        result,
        Ok(()),
        "owned handle temporaries must not keep dead headers alive"
    );
}

#[test]
fn perceus_guard_upgrades_live_weak_values_and_observes_expiration() {
    let source = include_str!("../../test-projects/perceus-weak-upgrade/src/main.op");
    let result = execute_rc_store_case("perceus-weak-upgrade", "perceus_weak_upgrade.op", source)
        .and_then(|stdout| {
            assert_rc_store_balanced(&stdout, "perceus-weak-upgrade")?;
            assert!(
                stdout.contains("live: 2\n")
                    && stdout.contains("expired:")
                    && !stdout.contains("unexpected"),
                "expected one live upgrade and one expiration: {stdout}"
            );
            parse_counter_line(&stdout, "arrays")
        });
    assert_eq!(
        result,
        Ok((2, 2, 0)),
        "weak aliases must not keep either array alive at exit"
    );
}

#[test]
fn perceus_weak_string_observes_managed_and_static_lifetimes() {
    let source = include_str!("../../test-projects/perceus-weak-strings/src/main.op");
    let result = execute_rc_store_case("perceus-weak-strings", "perceus_weak_strings.op", source)
        .and_then(|stdout| {
            assert!(
                stdout.contains("static: literal\n")
                    && stdout.contains("live: managed 43\n")
                    && stdout.contains("expired:")
                    && !stdout.contains("unexpected"),
                "weak references must preserve these three lifetime cases: {stdout}"
            );
            parse_metric(&stdout, "rc_store_live_heap_bytes=")
        });
    assert_eq!(
        result,
        Ok(0),
        "the string and weak handle payloads must all be released"
    );
}

fn measure_managed_project(project: &str) -> Result<String, String> {
    let target_dir = unique_probe_target_dir(project);
    let fixture = repo_root().join("test-projects").join(project);
    let result = (|| -> Result<String, String> {
        prepare_dir(&target_dir).map_err(|error| error.to_string())?;
        let _program = compile_project_for_tests(&fixture, &target_dir, &TargetTriple::host())
            .map_err(|error| error.to_string())?;
        let paths = std::fs::read_dir(&target_dir)
            .map_err(|error| error.to_string())?
            .map(|entry| entry.map(|file| file.path()))
            .collect::<Result<Vec<_>, _>>()
            .map_err(|error| error.to_string())?;
        let objects: Vec<_> = paths
            .into_iter()
            .filter(|path| path.extension().is_some_and(|ext| ext == "o"))
            .collect();
        let binary = link_rc_counter_harness(&target_dir, project, &objects)?;
        run_rc_counter_harness(&binary, project)
    })();
    cleanup_dir(&target_dir).map_err(|error| error.to_string())?;
    result
}

fn assert_managed_project_balanced(project: &str, expected_line: &str) {
    let result = measure_managed_project(project).and_then(|stdout| {
        assert!(
            stdout.lines().any(|line| line == expected_line),
            "{project} should observe '{expected_line}', got: {stdout}"
        );
        assert_rc_store_balanced(&stdout, project)
    });
    assert_eq!(
        result,
        Ok(()),
        "{project} should release all managed allocations at exit"
    );
}

#[test]
fn perceus_record_update_and_constructor_recycle_dead_payloads() {
    let result = measure_managed_project("perceus-record-reuse").and_then(|stdout| {
        assert!(
            stdout.starts_with("record: 2 52\n4 61\n"),
            "managed copied fields must survive reuse: {stdout}"
        );
        assert_rc_store_balanced(&stdout, "perceus-record-reuse")?;
        parse_metric(&stdout, "rc_store_reuses=")
    });
    assert_eq!(
        result,
        Ok(3),
        "record updates and an adjacent constructor each recycle one dead payload"
    );
}

#[test]
fn perceus_sum_reuse_replaces_its_child_drop_callback() {
    let result = measure_managed_project("perceus-sum-reuse").and_then(|stdout| {
        assert!(
            stdout.starts_with("12\nmanaged:22\n"),
            "variant conversion changed the old or new payload: {stdout}"
        );
        assert_rc_store_balanced(&stdout, "perceus-sum-reuse")?;
        parse_metric(&stdout, "rc_store_reuses=")
    });
    assert_eq!(
        result,
        Ok(1),
        "compatible variants can recycle storage even with different child types"
    );
}

#[test]
fn perceus_consumes_owned_array_operation_operands() {
    let source = include_str!("../../test-projects/perceus-array-operands/src/main.op");
    let result = execute_rc_store_case(
        "perceus-array-operands",
        "perceus_array_operands.op",
        source,
    )
    .and_then(|stdout| {
        assert!(
            stdout.starts_with("3 2 3\n12 3\n5 1 removed:7\n"),
            "array operations must preserve logical contents: {stdout}"
        );
        assert_rc_store_balanced(&stdout, "perceus-array-operands")
    });
    assert_eq!(
        result,
        Ok(()),
        "fresh elements must be released or transferred to their array"
    );
}

#[test]
fn perceus_releases_discarded_owned_expression_results() {
    let source = include_str!("../../test-projects/perceus-discarded-results/src/main.op");
    let result = execute_rc_store_case(
        "perceus-discarded-results",
        "perceus_discarded_results.op",
        source,
    )
    .and_then(|stdout| {
        assert!(
            stdout.starts_with("discarded\n"),
            "discarded calls failed: {stdout}"
        );
        assert_rc_store_balanced(&stdout, "perceus-discarded-results")?;
        parse_counter_line(&stdout, "strings")
    });
    assert_eq!(
        result,
        Ok((1, 1, 0)),
        "unused result ownership must not leak"
    );
}

#[test]
fn perceus_keeps_earlier_call_operands_alive_during_later_effects() {
    let source = include_str!("../../test-projects/perceus-call-operand-lifetime/src/main.op");
    let result = execute_rc_store_case(
        "perceus-call-operand-lifetime",
        "perceus_call_operand_lifetime.op",
        source,
    )
    .and_then(|stdout| {
        assert!(
            stdout.starts_with("11 101\n"),
            "the earlier operand must retain the old array: {stdout}"
        );
        assert_rc_store_balanced(&stdout, "perceus-call-operand-lifetime")
    });
    assert_eq!(
        result,
        Ok(()),
        "argument evaluation and call cleanup must preserve both owners"
    );
}

#[test]
fn perceus_releases_owned_nominal_and_weak_arguments() {
    let result = measure_managed_project("perceus-owned-call-arguments").and_then(|stdout| {
        assert!(
            stdout.starts_with("7\n7\n"),
            "temporary arguments must survive their calls: {stdout}"
        );
        assert_rc_store_balanced(&stdout, "perceus-owned-call-arguments")
    });
    assert_eq!(
        result,
        Ok(()),
        "callers must release both nominal and weak temporaries"
    );
}

#[test]
fn perceus_recursive_nominal_payloads_drop_without_recursing() {
    let result = measure_managed_project("perceus-deep-structure").and_then(|stdout| {
        assert!(
            stdout.starts_with("32768\n"),
            "deep construction corrupted its root: {stdout}"
        );
        assert_rc_store_balanced(&stdout, "perceus-deep-structure")?;
        parse_counter_line(&stdout, "arrays")
    });
    assert_eq!(
        result,
        Ok((0x8001, 0x8001, 0)),
        "drop must visit the full product/array chain"
    );
}

#[test]
fn perceus_weak_nominals_keep_their_identity_without_owning_children() {
    let result = measure_managed_project("perceus-weak-nominal").and_then(|stdout| {
        assert!(
            stdout.starts_with("live: 1 2\nWeakReferenceExpiredError\n"),
            "weak observation must preserve the old nominal identity: {stdout}"
        );
        assert_rc_store_balanced(&stdout, "perceus-weak-nominal")?;
        parse_metric(&stdout, "rc_store_reuses=")
    });
    assert_eq!(result, Ok(0), "a weak-observed record is not reused");
}

#[test]
fn perceus_owned_product_releases_nested_array_after_aliases_drop() {
    assert_managed_project_balanced("perceus-owned-products", "child: 14 22 92");
}

#[test]
fn perceus_allocation_uses_the_actual_large_variant_layout() {
    assert_managed_project_balanced("perceus-large-variant", "1 10 52");
}

#[test]
fn perceus_owned_sum_releases_its_variant_array() {
    assert_managed_project_balanced("perceus-owned-sums", "17");
}

#[test]
fn perceus_owned_array_parameters_retain_instead_of_copying() {
    let source = include_str!("../../test-projects/perceus-owned-array-parameters/src/main.op");
    let result = execute_rc_store_case(
        "perceus-owned-array-parameters",
        "perceus_owned_array_parameters.op",
        source,
    )
    .and_then(|stdout| {
        assert_rc_store_balanced(&stdout, "perceus-owned-array-parameters")?;
        assert!(
            stdout.lines().any(|line| line == "11 12 31"),
            "returning the parameter should preserve all caller references: {stdout}"
        );
        parse_counter_line(&stdout, "arrays")
    });
    assert_eq!(
        result,
        Ok((2, 2, 0)),
        "the owned-parameter ABI should retain each original array, without copying or leaking it"
    );
}

#[test]
fn perceus_second_class_parameters_borrow_original_storage() {
    let source = include_str!("../../test-projects/perceus-borrowed-parameters/src/main.op");
    let result = execute_rc_store_case(
        "perceus-borrowed-parameters",
        "perceus_borrowed_parameters.op",
        source,
    )
    .and_then(|stdout| {
        assert_rc_store_balanced(&stdout, "perceus-borrowed-parameters")?;
        assert!(
            stdout.lines().any(|line| line == "42 2"),
            "the caller's original storage must be read and updated: {stdout}"
        );
        parse_counter_line(&stdout, "arrays")
    });
    assert_eq!(
        result,
        Ok((1, 1, 0)),
        "passing an array through ref must not allocate a copy"
    );
}

#[test]
fn perceus_same_layout_reuses_only_unshared_last_use() {
    let source = include_str!("../../test-projects/perceus-array-reuse/src/main.op");
    let result = execute_rc_store_case("perceus-array-reuse", "perceus_array_reuse.op", source)
        .and_then(|stdout| {
            assert_rc_store_balanced(&stdout, "perceus-array-reuse")?;
            assert!(
                stdout.lines().any(|line| line == "11 22 21 32 41"),
                "reuse must preserve all values and the outstanding alias: {stdout}"
            );
            parse_counter_line(&stdout, "arrays")
        });
    assert_eq!(
        result,
        Ok((3, 3, 0)),
        "four literals should allocate three arrays: reuse the first, but not a shared or differently sized payload"
    );
}

#[test]
#[serial(fs)]
fn rc_store_direct_assignment() {
    let source = "
##
  Description: RC store regression for direct assignment from a fresh array value.
##
entry main = f(args: string[]): void =>
    let mutable board: int8[] = [0]
    board = [1, 0, 1, 0]
    return void
";

    run_rc_store_test_case(
        "rc_store_direct_assignment",
        "rc_store_direct_assignment",
        source,
    );
}

#[test]
#[serial(fs)]
fn rc_store_push_no_grow() {
    let source = "
##
  Description: RC store regression for push path with reserved capacity and no growth.
##
entry main = f(args: string[]): void =>
    let mutable values: int64[] = [1, 2]
    values.push(3)
    return void
";

    run_rc_store_test_case("rc_store_push_no_grow", "rc_store_push_no_grow", source);
}

#[test]
#[serial(fs)]
fn rc_store_push_grow() {
    let source = "
##
  Description: RC store regression for push path that grows backing capacity.
##
entry main = f(args: string[]): void =>
    let mutable values: int64[] = [1]
    values.push(2)
    values.push(3)
    return void
";

    run_rc_store_test_case("rc_store_push_grow", "rc_store_push_grow", source);
}

#[test]
#[serial(fs)]
fn rc_store_self_overwrite() {
    let source = "
##
  Description: RC store regression for self-overwrite assignment.
##
entry main = f(args: string[]): void =>
    let mutable values: int64[] = [1, 2, 3]
    values = values
    return void
";

    run_rc_store_test_case("rc_store_self_overwrite", "rc_store_self_overwrite", source);
}

#[test]
#[serial(fs)]
fn rc_store_aliased_source_safety() {
    let source = "
##
  Description: RC store regression for aliased source assignment safety.
##
entry main = f(args: string[]): void =>
    let mutable source: int64[] = [9, 8, 7]
    let alias = source
    source = alias
    if alias.length > 0:
        print('alias-live')
    return void
";

    run_rc_store_test_case(
        "rc_store_aliased_source_safety",
        "rc_store_aliased_source_safety",
        source,
    );
}

#[test]
#[serial(fs)]
fn rc_store_second_class_ref_adjacent() {
    let source = "
##
  Description: Returns the first scalar cell for ref-adjacent assignment coverage.
##
let identity_value = f(x: int32): int32 =>
    return x

##
  Description: RC store regression near second-class-reference adjacency and assignment overwrite.
##
entry main = f(args: string[]): void errors IndexOutOfBoundsError =>
    let mutable values: int32[] = [4, 5]
    let first_cell = propagate values.at(0)
    let head = identity_value(first_cell)
    if head > 0:
        values = [head, 6]
    return void
";

    run_rc_store_test_case(
        "rc_store_second_class_ref_adjacent",
        "rc_store_second_class_ref_adjacent",
        source,
    );
}

#[test]
#[serial(fs)]
fn board_reassignment_from_user_fn_no_leak() {
    let source = "
##
  Description: Builds the next generation as a fresh local board for reassignment leak coverage.
##
let next_generation = f(board: int8[], width: int64, height: int64): int8[] errors IndexOutOfBoundsError =>
    let mutable next_board: int8[] = []
    let mutable y: int64 = 0
    while y < height:
        let mutable x: int64 = 0
        while x < width:
            next_board.push(propagate board.at((y * width) + x))
            x = x + 1
        y = y + 1
    return next_board

##
  Description: Reassigns a mutable board from a fresh user function return many times.
##
entry main = f(args: string[]): void errors IndexOutOfBoundsError =>
    let width: int64 = 2
    let height: int64 = 2
    let mutable board: int8[] = [1, 0, 1, 0]
    let mutable generation: int64 = 0
    while generation < 128:
        let next_board: int8[] = propagate next_generation(board, width, height)
        board = next_board
        generation = generation + 1
    return void
";

    run_rc_store_test_case(
        "board_reassignment_from_user_fn_no_leak",
        "board_reassignment_from_user_fn_no_leak",
        source,
    );
}
