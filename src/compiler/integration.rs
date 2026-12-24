//! Opt-in integration links with process-local runtime reuse.
//!
//! The test executable embeds a fixed runtime and
//! headers and uses one host toolchain and flag set for its lifetime. Keep
//! only those invariant object bytes in memory, never a linked fixture or
//! path into another test's workspace. A new process always starts cold.
use super::{CompileError, CompileRunPolicy, TargetTriple};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// One original link-command budget, including cache contention and a cold compile.
#[derive(Clone, Copy)]
pub struct LinkBudget {
    /// Shared start time for all phases of this fixture's link.
    start: Instant,
    /// Original limit before separating the runtime compilation.
    limit: Duration,
}

impl LinkBudget {
    /// Start the finite integration-harness deadline.
    #[must_use]
    pub fn start(timeout: Duration) -> Self {
        Self {
            start: Instant::now(),
            limit: timeout,
        }
    }

    /// Time available for the next subprocess.
    ///
    /// # Errors
    /// Returns a timeout instead of starting a command after the deadline.
    pub fn remaining(self) -> Result<Duration, &'static str> {
        self.limit
            .checked_sub(self.start.elapsed())
            .filter(|d| !d.is_zero())
            .ok_or("runtime compile/link budget exhausted")
    }

    /// Wait for a cold build without queuing indefinitely behind retries.
    ///
    /// # Errors
    /// Returns a timeout when a competing build consumes the entire budget.
    pub fn lock<T>(
        self,
        slot: &std::sync::Mutex<T>,
    ) -> Result<std::sync::MutexGuard<'_, T>, &'static str> {
        loop {
            let left = self.remaining()?;
            match slot.try_lock() {
                Ok(guard) => return Ok(guard),
                Err(std::sync::TryLockError::Poisoned(error)) => return Ok(error.into_inner()),
                Err(std::sync::TryLockError::WouldBlock) => {
                    std::thread::sleep(left.min(Duration::from_millis(5)));
                }
            }
        }
    }
}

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
    super::compile_project_with_linker(
        project_dir,
        output_dir,
        target,
        super::object::Image::Executable,
        |objects, output| link(objects, output, target),
    )
}

/// Scripted terminal fixtures alone link a distinct, test-only runtime.
/// The normal compiler and native test application never select this profile.
#[cfg(feature = "integration")]
pub mod scripted {
    use super::{CompileError, CompileRunPolicy, Path, PathBuf, TargetTriple};
    use crate::compiler::{self, RuntimeTempFile};

    /// Build a single scripted terminal fixture.
    ///
    /// # Errors
    /// Returns any compile or link failure.
    pub fn compile_program(
        source_path: &Path,
        source: &str,
        output: &Path,
        target: &TargetTriple,
    ) -> Result<PathBuf, CompileError> {
        compiler::compile_program_with_linker(
            source_path,
            source,
            output,
            target,
            |objects, binary| link(objects, binary, target),
        )
    }

    /// Build a scripted terminal project.
    ///
    /// # Errors
    /// Returns any compile or link failure.
    pub fn compile_project(
        project: &Path,
        output: &Path,
        target: &TargetTriple,
    ) -> Result<PathBuf, CompileError> {
        compiler::compile_project_with_linker(
            project,
            output,
            target,
            compiler::object::Image::Executable,
            |objects, binary| link(objects, binary, target),
        )
    }

    /// Only the temporary integration translation unit defines the fixture macro.
    fn link(
        objects: &[PathBuf],
        output: &Path,
        target: &TargetTriple,
    ) -> Result<PathBuf, CompileError> {
        #[cfg(target_os = "linux")]
        if *target == TargetTriple::host() {
            return super::host::link(objects, output, target, super::host::Profile::Scripted);
        }
        let runtime = RuntimeTempFile::scripted()?;
        compiler::link_materialized_runtime(
            objects,
            output,
            target,
            CompileRunPolicy::bounded_for_test_harness(),
            &runtime,
        )
    }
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
        return host::link(objects, output, target, host::Profile::Ordinary);
    }
    super::link_object_files_with_policy(objects, output, target, policy)
}

/// Linux host driver with a fixed compilation profile.
#[cfg(target_os = "linux")]
mod host {
    extern crate alloc;
    use super::{CompileError, CompileRunPolicy, LinkBudget, Path, PathBuf, TargetTriple};
    use crate::bounded_proc::RunPolicy;
    use crate::compiler::{RuntimeTempFile, build_linker_command, run_subprocess_for_phase};
    use alloc::sync::Arc;
    use std::sync::Mutex;

    /// Preserve the original link policy's process-group and grace settings.
    fn remaining(mut policy: RunPolicy, budget: LinkBudget) -> Result<RunPolicy, CompileError> {
        if let RunPolicy::Bounded {
            ref mut timeout, ..
        } = policy
        {
            *timeout = budget.remaining().map_err(expired)?;
        }
        Ok(policy)
    }

    /// Report deadline exhaustion even if no new child was launched.
    fn expired(message: &str) -> CompileError {
        CompileError::Linker {
            phase: "link object files",
            timed_out: true,
            stderr: message.to_owned(),
        }
    }

    /// Each translation profile has a distinct cache. A scripted object
    /// must never reach the ordinary compiler or a real terminal probe.
    #[derive(Clone, Copy)]
    pub(super) enum Profile {
        /// Default embedded application runtime.
        Ordinary,
        /// Terminal simulator for separately linked fixtures.
        #[cfg(feature = "integration")]
        Scripted,
    }

    /// Hold the lock through the first compile, not through subsequent links.
    /// An unsuccessful compile or read leaves the slot empty for retry.
    fn runtime(
        target: &TargetTriple,
        policy: RunPolicy,
        budget: LinkBudget,
        profile: Profile,
    ) -> Result<Arc<[u8]>, CompileError> {
        static ORDINARY: Mutex<Option<Arc<[u8]>>> = Mutex::new(None);
        #[cfg(feature = "integration")]
        static SCRIPTED: Mutex<Option<Arc<[u8]>>> = Mutex::new(None);
        let (cache, create): (_, fn() -> Result<RuntimeTempFile, CompileError>) = match profile {
            Profile::Ordinary => (&ORDINARY, RuntimeTempFile::create),
            #[cfg(feature = "integration")]
            Profile::Scripted => (&SCRIPTED, RuntimeTempFile::scripted),
        };
        let mut slot = budget.lock(cache).map_err(expired)?;
        if let Some(bytes) = slot.as_ref() {
            return Ok(Arc::clone(bytes));
        }
        let source = create()?;
        let object = source.path().with_extension("o");
        // Use the production driver and flags, including -pthread. Only the
        // final link is deferred until we have a specific fixture's objects.
        let mut command =
            build_linker_command(target, &[], source.path(), &object, source.include_dir());
        command.arg("-c");
        run_subprocess_for_phase(
            &mut command,
            remaining(policy, budget)?,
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
        profile: Profile,
    ) -> Result<PathBuf, CompileError> {
        let policy = CompileRunPolicy::bounded_for_test_harness();
        let timeout = policy
            .link
            .timeout()
            .ok_or_else(|| expired("missing fixture link timeout"))?;
        let budget = LinkBudget::start(timeout);
        let bytes = runtime(target, policy.link, budget, profile)?;
        let dir = tempfile::tempdir().map_err(CompileError::Io)?;
        let object = dir.path().join("opal_runtime.o");
        std::fs::write(&object, bytes).map_err(CompileError::Io)?;
        crate::compiler::link_with_runtime(
            objects,
            output,
            target,
            &object,
            dir.path(),
            remaining(policy.link, budget)?,
        )
    }
}
