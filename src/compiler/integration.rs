//! Opt-in integration links with process-local runtime reuse.
//!
//! The test executable embeds a fixed runtime and
//! headers and uses one host toolchain and flag set for its lifetime. Keep
//! only those invariant object bytes in memory, never a linked fixture or
//! path into another test's workspace. A new process always starts cold.
use super::{CompileError, CompileRunPolicy, TargetTriple};
use std::path::{Path, PathBuf};

/// Compile one fixture with the same pipeline as the CLI.
///
/// # Errors
/// Reports ordinary compiler, runtime compilation and linker errors.
pub fn compile_program(
    source_path: &Path,
    source: &str,
    output_dir: &Path,
    target: &TargetTriple,
) -> Result<PathBuf, CompileError> {
    super::compile_program_with_linker(
        source_path,
        source,
        output_dir,
        target,
        |objects, output| link(objects, output, target),
    )
}

/// Compile every module of a fixture project and link a fresh binary.
///
/// # Errors
/// Reports ordinary project, runtime compilation and linker errors.
pub fn compile_project(
    project_dir: &Path,
    output_dir: &Path,
    target: &TargetTriple,
) -> Result<PathBuf, CompileError> {
    super::compile_project_with_linker(project_dir, output_dir, target, |objects, output| {
        link(objects, output, target)
    })
}

/// Keep cross-target and platform-specific driver behavior unchanged.
fn link(
    objects: &[PathBuf],
    output: &Path,
    target: &TargetTriple,
) -> Result<PathBuf, CompileError> {
    let policy = CompileRunPolicy::bounded_for_test_harness();
    #[cfg(target_os = "linux")]
    if *target == TargetTriple::host() {
        return host::link(objects, output, target, policy);
    }
    super::link_object_files_with_policy(objects, output, target, policy)
}

/// Linux host driver with a fixed compilation profile.
#[cfg(target_os = "linux")]
mod host {
    extern crate alloc;
    use super::{CompileError, CompileRunPolicy, Path, PathBuf, TargetTriple};
    use crate::compiler::{RuntimeTempFile, build_linker_command, run_subprocess_for_phase};
    use alloc::sync::Arc;
    use std::sync::Mutex;

    /// Hold the lock through the first compile, not through subsequent links.
    /// An unsuccessful compile or read leaves the slot empty for retry.
    fn runtime(target: &TargetTriple, policy: CompileRunPolicy) -> Result<Arc<[u8]>, CompileError> {
        static OBJECT: Mutex<Option<Arc<[u8]>>> = Mutex::new(None);
        let mut slot = OBJECT
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(bytes) = slot.as_ref() {
            return Ok(Arc::clone(bytes));
        }
        let source = RuntimeTempFile::create()?;
        let object = source.path().with_extension("o");
        // Use the production driver and flags, including -pthread. Only the
        // final link is deferred until we have a specific fixture's objects.
        let mut command =
            build_linker_command(target, &[], source.path(), &object, source.include_dir());
        command.arg("-c");
        run_subprocess_for_phase(
            &mut command,
            policy.runtime_compile,
            "compile fixture runtime",
        )?;
        let bytes = Arc::from(std::fs::read(object).map_err(CompileError::Io)?);
        *slot = Some(Arc::clone(&bytes));
        drop(slot);
        Ok(bytes)
    }

    /// Recreate the object privately so fixture cleanup, parallel links and
    /// link failures are independent. No shared on-disk cache needs eviction.
    pub(super) fn link(
        objects: &[PathBuf],
        output: &Path,
        target: &TargetTriple,
        policy: CompileRunPolicy,
    ) -> Result<PathBuf, CompileError> {
        let bytes = runtime(target, policy)?;
        let dir = tempfile::tempdir().map_err(CompileError::Io)?;
        let object = dir.path().join("opal_runtime.o");
        std::fs::write(&object, bytes).map_err(CompileError::Io)?;
        crate::compiler::link_with_runtime(
            objects,
            output,
            target,
            &object,
            dir.path(),
            policy.link,
        )
    }
}
