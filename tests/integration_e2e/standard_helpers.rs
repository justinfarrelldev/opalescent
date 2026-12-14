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
fn string_queries() -> Result<(), String> {
    run_fixture("string-queries", "queries ok\n")
}

#[test]
fn crossed_aliases_callbacks_and_local_names() -> Result<(), String> {
    run_fixture("string-query-aliases", "7\n1\nfalse\n2\n")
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
