//! Exercise the actual fixtures rather than maintaining copies of their source.
use super::*;

fn run_fixture(project: &str, expected: &str) -> Result<(), String> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("test-projects")
        .join(project);
    let output = tempfile::tempdir().map_err(|error| error.to_string())?;
    let binary = compile_project_for_tests(&path, output.path(), &TargetTriple::host())
        .map_err(|error| error.to_string())?;
    let result = run_binary_output_with_timeout(&binary, Duration::from_secs(30), project)?;
    let stdout = String::from_utf8_lossy(&result.stdout);
    if !result.status.success() || stdout != expected {
        return Err(format!(
            "{project}: expected {expected:?}, got {stdout:?}; {}: {}",
            result.status,
            String::from_utf8_lossy(&result.stderr)
        ));
    }
    Ok(())
}

#[test]
fn nested_unhandled_transform_is_rejected() -> Result<(), String> {
    let source = "import string_split, string_join from standard\n##\n  Description: Outer propagation cannot handle inner errors.\n##\nentry main = f(): void errors AllocationFailureError =>\n    let value = propagate string_join(string_split('', ','), '|')\n    print(value)\n    return void\n";
    expect_unhandled_transform(source)
}

#[test]
fn unhandled_transform_is_rejected() -> Result<(), String> {
    let source = "import string_split from standard\n##\n  Description: Require callers to handle all split errors.\n##\nentry main = f(): void =>\n    let parts = string_split('a,b', ',')\n    print(parts.length)\n    return void\n";
    expect_unhandled_transform(source)
}

fn expect_unhandled_transform(source: &str) -> Result<(), String> {
    let output = tempfile::tempdir().map_err(|error| error.to_string())?;
    let result = compile_program_for_tests(
        Path::new("unchecked.op"),
        source,
        output.path(),
        &TargetTriple::host(),
    );
    if let Err(CompileError::Report { report, .. }) = result {
        if report.entries().iter().any(|entry| {
            matches!(
                &entry.1,
                &CompilerError::TypeChecker(TypeError::UnhandledCallError { .. })
            )
        }) {
            return Ok(());
        }
    }
    Err("expected an unhandled string_split error".to_owned())
}

#[test]
fn string_transformations() -> Result<(), String> {
    run_fixture(
        "string-transformations",
        "Éx:ÉxÉ:ÉxÉx::Éaz:ÉX:\n[a ][ a][][]\n5:|a||b|:1:a-猫:0\naaa:aaaaa:zz:ÉxÉx\na.a\n255\na:3\n",
    )
}

#[cfg(target_os = "linux")]
#[test]
fn transformation_failure_rollback() -> Result<(), String> {
    let output = tempfile::tempdir().map_err(|error| error.to_string())?;
    let binary = output.path().join("standard_helpers_probe");
    let status = Command::new("cc")
        .args([
            "-std=gnu11",
            "-DOPAL_ENABLE_INTERNAL_TESTING",
            "-Iruntime",
            "tests/integration_e2e/standard_helpers_probe.c",
            "runtime/opal_string.c",
            "runtime/opal_bytes.c",
            "runtime/opal_fs.c",
            "-ffunction-sections",
            "-Wl,--gc-sections",
            "-Wl,--wrap=stat",
            "runtime/opal_rc.c",
            "-Wl,--wrap=opal_test_malloc_for_test",
            "-ldl",
            "-o",
        ])
        .arg(&binary)
        .status()
        .map_err(|error| error.to_string())?;
    if !status.success() {
        return Err(format!("compiling rollback probe: {status}"));
    }
    let result =
        run_binary_output_with_timeout(&binary, Duration::from_secs(30), "rollback probe")?;
    if !result.status.success() {
        return Err(format!(
            "rollback probe failed: {}",
            String::from_utf8_lossy(&result.stderr)
        ));
    }
    Ok(())
}

#[test]
fn binary_and_array_queries() -> Result<(), String> {
    run_fixture(
        "binary-queries",
        "0\n1\n17\n1\n4\n4294967296\n128\n255:128\n255\nbinary ok\n",
    )
}

#[cfg(unix)]
#[test]
fn strict_file_sizes() -> Result<(), String> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("test-projects/file-size");
    let output = tempfile::tempdir().map_err(|error| error.to_string())?;
    let root = output.path();
    let binary = compile_project_for_tests(&path, root, &TargetTriple::host())
        .map_err(|error| error.to_string())?;
    fs::write(root.join("empty"), []).map_err(|error| error.to_string())?;
    fs::write(root.join("data"), [0, 255, 0]).map_err(|error| error.to_string())?;
    for (target, link) in [("data", "link"), ("absent", "dangling"), ("cycle", "cycle")] {
        std::os::unix::fs::symlink(target, root.join(link)).map_err(|error| error.to_string())?;
    }
    let directory_size = fs::metadata(root)
        .map_err(|error| error.to_string())?
        .len()
        .to_string();
    for (name, expected) in [
        ("empty", "0"),
        ("data", "3"),
        ("link", "3"),
        (".", directory_size.as_str()),
        ("absent", "FileNotFoundError"),
        ("dangling", "FileNotFoundError"),
        ("data/child", "InvalidPathError"),
        ("", "InvalidPathError"),
        ("cycle", "MetadataUnavailableError"),
    ] {
        let result = run_command_output_with_timeout(
            Command::new(&binary).current_dir(root).arg(name),
            Duration::from_secs(10),
            "file-size",
        )?;
        let fails = expected.ends_with("Error");
        let actual = String::from_utf8_lossy(if fails {
            &result.stderr
        } else {
            &result.stdout
        });
        if result.status.success() == fails || actual.trim() != expected {
            return Err(format!(
                "file_size_sync({name:?}): expected {expected}, got {actual:?} ({})",
                result.status
            ));
        }
    }
    Ok(())
}

#[test]
fn byte_width_and_filesystem_purity() -> Result<(), String> {
    let output = tempfile::tempdir().map_err(|error| error.to_string())?;
    for (pure, declaration) in [
        (
            true,
            "import file_size_sync as string_find_index_or from standard\nimport type FilesystemMetadataErrors from standard.errors\npure probe = f(path: FilesystemPath): int64 errors FilesystemMetadataErrors =>\n    return propagate string_find_index_or(path)",
        ),
        (
            false,
            "import string_array_contains from standard\nlet probe = f(): boolean =>\n    return string_array_contains([[1]], 'x')",
        ),
        (
            false,
            "import string_array_find_index_or from standard\nlet probe = f(): int64 =>\n    return string_array_find_index_or([[1]], 'x', -1)",
        ),
        (
            false,
            "import bytes_contains from standard\nlet probe = f(data: Bytes): boolean =>\n    return bytes_contains(data, 256 / 2)",
        ),
        (
            false,
            "import bytes_contains from standard\nlet probe = f(data: Bytes): boolean =>\n    return bytes_contains(data, 512 / 2)",
        ),
        (
            true,
            "import file_size_sync as size from standard\nimport type FilesystemMetadataErrors from standard.errors\npure probe = f(path: FilesystemPath): int64 errors FilesystemMetadataErrors =>\n    return propagate size(path)",
        ),
        (
            false,
            "import bytes_contains as has from standard\nlet probe = f(data: Bytes): boolean =>\n    return has(data, 256)",
        ),
        (
            false,
            "import bytes_find_index_or from standard\nlet probe = f(data: Bytes, wide: int64): int64 =>\n    return bytes_find_index_or(data, wide, -1)",
        ),
    ] {
        let source = format!(
            "{declaration}\n##\n  Description: Reject unsafe implicit conversions and impure calls.\n##\nentry main = f(): void =>\n    return void\n"
        );
        let result = compile_program_for_tests(
            Path::new("invalid.op"),
            &source,
            output.path(),
            &TargetTriple::host(),
        );
        let Err(CompileError::Report { report, .. }) = result else {
            return Err(format!("missing diagnostic for {source}"));
        };
        if !report.entries().iter().any(|entry| {
            matches!(
                (pure, &entry.1),
                (
                    true,
                    &CompilerError::TypeChecker(TypeError::PurityViolation { .. })
                ) | (
                    false,
                    &CompilerError::TypeChecker(TypeError::TypeMismatch { .. })
                )
            )
        }) {
            return Err(format!("wrong diagnostic for {source}"));
        }
    }
    Ok(())
}

#[test]
fn reject_native_helper_collision() -> Result<(), String> {
    let output = tempfile::tempdir().map_err(|error| error.to_string())?;
    let source = "##\n  Description: Avoid a symbol collision.\n##\npublic let opal_std_string_is_ascii = f(): boolean =>\n    return true\n##\n  Description: Verify a reserved name diagnostic.\n##\nentry main = f(): void =>\n    print(opal_std_string_is_ascii())\n    return void\n";
    let result = compile_program_for_tests(
        Path::new("collision.op"),
        source,
        output.path(),
        &TargetTriple::host(),
    );
    if !matches!(result, Err(error) if error.to_string().contains("reserved for standard helpers"))
    {
        return Err(String::from("missing reserved helper prefix diagnostic"));
    }
    Ok(())
}

#[test]
fn string_queries() -> Result<(), String> {
    run_fixture("string-queries", "queries ok\n")
}

#[test]
fn crossed_aliases_callbacks_and_local_names() -> Result<(), String> {
    run_fixture("string-query-aliases", "7\n1\nfalse\n2\ntrue\n")
}

#[test]
fn query_requires_import_and_correct_types() -> Result<(), String> {
    let output = tempfile::tempdir().map_err(|error| error.to_string())?;
    for (imports, args) in [
        ("", "'hello', 'o'"),
        ("import string_ends_with from standard", "'hello', 1"),
    ] {
        let source = format!(
            "{imports}\n##\n  Description: Verify that invalid query calls are rejected.\n##\nentry main = f(): void =>\n    print(string_ends_with({args}))\n    return void\n"
        );
        let compiled = compile_program_for_tests(
            Path::new("bad_query.op"),
            &source,
            output.path(),
            &TargetTriple::host(),
        );
        let Err(CompileError::Report { report, .. }) = compiled else {
            return Err(format!("expected a diagnostic report for {source}"));
        };
        if !report.entries().iter().any(|entry| {
            matches!(
                (imports.is_empty(), &entry.1),
                (
                    true,
                    &CompilerError::TypeChecker(TypeError::SymbolNotFound { .. })
                ) | (
                    false,
                    &CompilerError::TypeChecker(TypeError::TypeMismatch { .. })
                )
            )
        }) {
            return Err(format!("wrong diagnostic for {source}"));
        }
    }
    Ok(())
}
