//! Build-once test-only native executables, reused by fresh attempt processes.
extern crate alloc;
use super::checking::CheckedNativeProject;
use super::identity::CaseIdentity;
use super::project::NativeTestProject;
use crate::codegen::context::CodegenContext;
use alloc::fmt::Write;
use inkwell::context::Context;
use inkwell::targets::FileType;
use std::path::{Path, PathBuf};
use thiserror::Error;

/// Test runtime/descriptor/worker protocol version, separate from production ABI.
pub const NATIVE_TEST_ABI_VERSION: u32 = 1;

/// A reusable executable artifact; this is never a production cache entry.
#[derive(Debug)]
pub struct NativeTestArtifact {
    /// Absolute native worker executable path.
    pub executable: PathBuf,
    /// Stable selected identities; listing never runs setup or worker code.
    pub cases: Vec<CaseIdentity>,
}

/// Compilation/infrastructure failure, distinct from an executed test failure.
#[derive(Debug, Error)]
pub enum NativeArtifactError {
    /// Native source/LLVM/static consistency failure.
    #[error("native test compilation failed: {0}")]
    Compilation(String),
    /// Artifact materialization or compiler invocation failure.
    #[error("native test artifact I/O failed: {0}")]
    Io(#[from] std::io::Error),
    /// Compiler/linker diagnostics are retained, not interpreted as test failures.
    #[error("native test artifact link failed: {0}")]
    Link(String),
}

/// Build a complete checked suite into one native executable in a private directory.
///
/// The caller owns the private build-product directory. The higher-level
/// `artifact_cache` publishes and verifies persistent test-only entries; this
/// low-level builder never reads or overwrites another build's products.
///
/// # Errors
/// Returns compilation or infrastructure errors; never runs application/setup code.
pub fn build_native_artifact(
    project: &NativeTestProject,
    checked: &CheckedNativeProject,
    directory: &Path,
) -> Result<NativeTestArtifact, NativeArtifactError> {
    if checked.suite.cases.is_empty() {
        return Err(NativeArtifactError::Compilation(
            "no selected native cases".to_owned(),
        ));
    }
    std::fs::create_dir_all(directory)?;
    let directory = std::fs::canonicalize(directory)?;
    // Refuse directory reuse rather than overwrite an artifact another worker uses.
    let _build_claim = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(directory.join("native-build.lock"))?;
    let llvm = Context::create();
    let codegen = CodegenContext::new(&llvm, "opalescent_native_tests");
    let compiled = crate::codegen::native_project::emit_checked_project(&codegen, project, checked)
        .map_err(|error| NativeArtifactError::Compilation(error.to_string()))?;
    crate::codegen::stack_slots::place_fixed_slots(&codegen.module);
    crate::codegen::suspension::lower(&codegen.module, Some(&codegen))
        .map_err(|error| NativeArtifactError::Compilation(error.to_string()))?;
    codegen
        .module
        .verify()
        .map_err(|error| NativeArtifactError::Compilation(error.to_string()))?;
    let object = directory.join("native-tests.o");
    let machine = codegen.target_machine.as_ref().ok_or_else(|| {
        NativeArtifactError::Compilation("native target machine is unavailable".to_owned())
    })?;
    machine
        .write_to_file(&codegen.module, FileType::Object, &object)
        .map_err(|error| NativeArtifactError::Compilation(error.to_string()))?;
    let runtime = crate::compiler::RuntimeTempFile::worker()
        .map_err(|error| NativeArtifactError::Compilation(error.to_string()))?;
    let mut inputs = vec![object];
    for &(name, contents) in TEST_SOURCES {
        let path = runtime.include_dir().join(name);
        std::fs::write(&path, contents)?;
        if Path::new(name)
            .extension()
            .and_then(std::ffi::OsStr::to_str)
            .is_some_and(|extension| extension.eq_ignore_ascii_case("c"))
        {
            inputs.push(path);
        }
    }
    let runtime_path = runtime.path().to_owned();
    #[cfg(all(test, target_os = "linux"))]
    let runtime_path = fixture_objects::prepare(
        &codegen.target,
        &mut inputs[1..],
        &runtime_path,
        runtime.include_dir(),
    )?;
    let registry = directory.join("native-registry.c");
    std::fs::write(&registry, registry_source(&compiled)?)?;
    inputs.push(registry);
    let executable = directory.join(if cfg!(windows) {
        "native-tests.exe"
    } else {
        "native-tests"
    });
    let staged = directory.join(if cfg!(windows) {
        "native-tests.pending.exe"
    } else {
        "native-tests.pending"
    });
    let mut linker = build_test_linker_command(
        &codegen.target,
        &inputs,
        &runtime_path,
        &staged,
        runtime.include_dir(),
    );
    run_driver(&mut linker)?;
    std::fs::rename(staged, &executable)?;
    Ok(NativeTestArtifact {
        executable,
        cases: compiled
            .cases
            .iter()
            .map(|case| case.identity.clone())
            .collect(),
    })
}

/// Surface both output streams from a failed C compilation or final link.
fn run_driver(command: &mut std::process::Command) -> Result<(), NativeArtifactError> {
    let output = command.output()?;
    if !output.status.success() {
        return Err(NativeArtifactError::Link(format!(
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        )));
    }
    Ok(())
}

/// Test-only link additions are shared with cache key construction.
pub(super) fn build_test_linker_command(
    target: &crate::build_system::targets::TargetTriple,
    inputs: &[PathBuf],
    runtime: &Path,
    output: &Path,
    include: &Path,
) -> std::process::Command {
    let mut linker =
        crate::compiler::build_linker_command(target, inputs, runtime, output, include);
    if cfg!(target_os = "linux") {
        linker.arg("-lutil");
    }
    linker
}

/// Only libtest has a fixed set of embedded worker sources and one test
/// toolchain for the lifetime of its process. Never reuse a suite's registry,
/// generated LLVM object, executable, or temporary directory.
#[cfg(all(test, target_os = "linux"))]
mod fixture_objects {
    use super::{NativeArtifactError, Path, PathBuf, build_test_linker_command};
    use crate::build_system::targets::TargetTriple;
    use std::sync::Mutex;

    /// Compile each translation unit with the link driver's own flags. Publish
    /// only a complete set, so a failed first invocation can be retried.
    pub(super) fn prepare(
        target: &TargetTriple,
        sources: &mut [PathBuf],
        runtime: &Path,
        include: &Path,
    ) -> Result<PathBuf, NativeArtifactError> {
        static OBJECTS: Mutex<Option<Vec<Vec<u8>>>> = Mutex::new(None);
        let mut cache = OBJECTS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut main = runtime.to_owned();
        let mut built = Vec::new();
        for (index, source) in sources
            .iter_mut()
            .chain(core::iter::once(&mut main))
            .enumerate()
        {
            let object = source.with_extension("o");
            if let Some(bytes) = cache.as_ref() {
                std::fs::write(&object, &bytes[index])?;
            } else {
                let mut driver = build_test_linker_command(target, &[], source, &object, include);
                super::run_driver(driver.arg("-c"))?;
                built.push(std::fs::read(&object)?);
            }
            *source = object;
        }
        if cache.is_none() {
            *cache = Some(built);
        }
        drop(cache);
        Ok(main)
    }
}

/// Static registry strings encode complete identities, never example positions.
fn registry_source(
    compiled: &crate::codegen::native_project::CompiledNativeProject<'_>,
) -> Result<String, NativeArtifactError> {
    let mut source = "#include \"opal_testing_worker.h\"\n".to_owned();
    for case in &compiled.cases {
        writeln!(
            source,
            "extern const OpalTestCaseDescriptor {};",
            case.symbol
        )
        .map_err(|error| NativeArtifactError::Compilation(error.to_string()))?;
    }
    source.push_str("const OpalTestCompiledCase opal_test_compiled_cases[] = {\n");
    for case in &compiled.cases {
        let identity = serde_json::to_string(&case.identity)
            .map_err(|error| NativeArtifactError::Compilation(error.to_string()))?;
        // JSON escaping of the serialized JSON identity is also a safe C string
        // literal: the identity's own control characters are already escaped.
        let literal = serde_json::to_string(&identity)
            .map_err(|error| NativeArtifactError::Compilation(error.to_string()))?;
        writeln!(source, "{{{literal}, &{}}},", case.symbol)
            .map_err(|error| NativeArtifactError::Compilation(error.to_string()))?;
    }
    source.push_str("};\nconst size_t opal_test_compiled_case_count = sizeof(opal_test_compiled_cases)/sizeof(opal_test_compiled_cases[0]);\n");
    Ok(source)
}

/// Embedded test-only units are linked in addition to the unchanged application runtime.
const TEST_SOURCES: &[(&str, &str)] = &[
    (
        "opal_testing_attachments.h",
        include_str!("../../../runtime/opal_testing_attachments.h"),
    ),
    (
        "opal_testing_attachments.c",
        include_str!("../../../runtime/opal_testing_attachments.c"),
    ),
    (
        "opal_testing_terminal.h",
        include_str!("../../../runtime/opal_testing_terminal.h"),
    ),
    (
        "opal_testing_terminal.c",
        include_str!("../../../runtime/opal_testing_terminal.c"),
    ),
    (
        "opal_testing_screen.h",
        include_str!("../../../runtime/opal_testing_screen.h"),
    ),
    (
        "opal_testing_screen.c",
        include_str!("../../../runtime/opal_testing_screen.c"),
    ),
    (
        "opal_testing_workspace.h",
        include_str!("../../../runtime/opal_testing_workspace.h"),
    ),
    (
        "opal_testing_workspace.c",
        include_str!("../../../runtime/opal_testing_workspace.c"),
    ),
    (
        "opal_testing_runtime.h",
        include_str!("../../../runtime/opal_testing_runtime.h"),
    ),
    (
        "opal_testing_runtime.c",
        include_str!("../../../runtime/opal_testing_runtime.c"),
    ),
    (
        "opal_testing_lifecycle.h",
        include_str!("../../../runtime/opal_testing_lifecycle.h"),
    ),
    (
        "opal_testing_lifecycle.c",
        include_str!("../../../runtime/opal_testing_lifecycle.c"),
    ),
    (
        "opal_testing_values.h",
        include_str!("../../../runtime/opal_testing_values.h"),
    ),
    (
        "opal_testing_values.c",
        include_str!("../../../runtime/opal_testing_values.c"),
    ),
    (
        "opal_testing_doubles.h",
        include_str!("../../../runtime/opal_testing_doubles.h"),
    ),
    (
        "opal_testing_doubles.c",
        include_str!("../../../runtime/opal_testing_doubles.c"),
    ),
    (
        "opal_testing_polling.h",
        include_str!("../../../runtime/opal_testing_polling.h"),
    ),
    (
        "opal_testing_polling.c",
        include_str!("../../../runtime/opal_testing_polling.c"),
    ),
    (
        "opal_testing_matchers.h",
        include_str!("../../../runtime/opal_testing_matchers.h"),
    ),
    (
        "opal_testing_matchers.c",
        include_str!("../../../runtime/opal_testing_matchers.c"),
    ),
    (
        "opal_testing_offline.h",
        include_str!("../../../runtime/opal_testing_offline.h"),
    ),
    (
        "opal_testing_worker.h",
        include_str!("../../../runtime/opal_testing_worker.h"),
    ),
    (
        "opal_testing_worker.c",
        include_str!("../../../runtime/opal_testing_worker.c"),
    ),
];
