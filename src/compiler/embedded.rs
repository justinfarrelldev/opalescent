//! Materialize the same C sources and private headers for application and
//! native scenario linking. The compiler need not run in the source tree.
use super::CompileError;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// Keep the installed filename and embedded path in one place.
macro_rules! header {
    ($name:literal) => {
        (
            $name,
            include_bytes!(concat!("../../runtime/", $name)).as_slice(),
        )
    };
}

/// Runtime instrumentation is selected by the artifact builder, never by
/// ambient compiler flags (including cross-target CFLAGS).
#[derive(Clone, Copy)]
enum Profile {
    /// Standalone applications.
    Ordinary,
    /// An unloadable image delegates shutdown to the embedding host.
    Reload,
    /// Native test worker only, not the application under test.
    Worker,
    /// Scripted terminal integration fixtures only.
    #[cfg(feature = "integration")]
    Scripted,
}

/// Clear external definitions before the first runtime header is processed.
fn write(source_file: &Path, dir: &Path, profile: Profile) -> std::io::Result<()> {
    let mut source = std::fs::File::create(source_file)?;
    source.write_all(b"#undef OPAL_DESKTOP_LOCATION\n#undef OPAL_CHECKED_IMAGE\n#undef OPAL_SCRIPTED_TERMINAL_FIXTURE\n#undef OPAL_VIRTUAL_TEST_REPLAY\n#undef OPAL_ENABLE_INTERNAL_TESTING\n")?;
    match profile {
        Profile::Ordinary => (),
        Profile::Reload => source.write_all(b"#define OPAL_CHECKED_IMAGE\n")?,
        Profile::Worker => source.write_all(b"#define OPAL_VIRTUAL_TEST_REPLAY\n")?,
        #[cfg(feature = "integration")]
        Profile::Scripted => source.write_all(b"#define OPAL_SCRIPTED_TERMINAL_FIXTURE\n")?,
    }
    if cfg!(debug_assertions) {
        source.write_all(b"#define OPAL_ASYNC_DEBUG\n")?;
    }
    // Keep the provider independent of the build directory and the caller's
    // import path. Never include desktop code in an isolated test worker.
    if matches!(profile, Profile::Ordinary) {
        source.write_all(b"#if defined(__linux__)\nstatic const char opal_device_program[] =\n")?;
        for line in include_str!("../../runtime/opal_device.py").lines() {
            let escaped = line.replace('\\', "\\\\").replace('"', "\\\"");
            writeln!(source, "\"{escaped}\\n\"")?;
        }
        source.write_all(b";\n#define OPAL_DESKTOP_LOCATION 1\n#endif\n")?;
    }
    source.write_all(super::RUNTIME_SOURCE.as_bytes())?;
    source.write_all(b"\n#include \"opal_process_dispatch.h\"\n")?;
    source.write_all(
        concat!(
            "\n#if !OPAL_WINDOWS\n",
            include_str!("../../runtime/opal_http_request_head.h"),
            include_str!("../../runtime/opal_http_request_body.h"),
            include_str!("../../runtime/opal_http_exchange.h"),
            include_str!("../../runtime/opal_http_respond.h"),
            include_str!("../../runtime/opal_http_dispatch.h"),
            "\n#endif\n",
        )
        .as_bytes(),
    )?;
    for (name, contents) in [
        header!("opal_portability.h"),
        header!("opal_cancellation.h"),
        header!("opal_async_worker.h"),
        header!("opal_transfer_error.h"),
        header!("opal_work_pool.h"),
        header!("opal_worker_call.h"),
        header!("opal_isolated.c"),
        header!("opal_isolated_child.c"),
        header!("opal_isolated_service.c"),
        header!("opal_isolated.h"),
        header!("opal_isolated_posix.h"),
        header!("opal_isolated_wire.h"),
        header!("opal_isolated_service.h"),
        header!("opal_isolated_value.h"),
        header!("opal_isolated_value_impl.h"),
        header!("opal_isolated_value_error.h"),
        header!("opal_isolated_task.h"),
        header!("opal_process_dispatch.h"),
        header!("opal_shared_bytes.h"),
        header!("opal_async_replace.h"),
        header!("opal_scoped_file.h"),
        header!("opal_http_window.h"),
        header!("opal_http_client_headers.h"),
        header!("opal_http_gzip.h"),
        header!("opal_async_download.h"),
        header!("opal_async_shutdown.h"),
        header!("opal_async_observer.h"),
        header!("opal_async_scope.h"),
        header!("opal_async_deadline.h"),
        header!("opal_async_batch.h"),
        header!("opal_async_map.h"),
        header!("opal_async_channel.h"),
        header!("opal_async_channel_wait.h"),
        header!("opal_async_readiness.h"),
        header!("opal_testing_tcp.h"),
        header!("opal_testing_http.h"),
        header!("opal_async_each.h"),
        header!("opal_async_group.h"),
        header!("opal_async_snapshot.h"),
        header!("opal_async_diagnostic_sink.h"),
        header!("opal_module_pin.h"),
        header!("opal_unicode_letters.h"),
        header!("opal_locality.h"),
        header!("opal_locality_host.h"),
        header!("opal_parse_float.h"),
        header!("opal_string_ranges.h"),
        header!("opal_string_search.h"),
        header!("opal_string_transform.h"),
        header!("opal_string_split.h"),
        header!("opal_path_join.h"),
        header!("opal_rc.h"),
        header!("opal_runtime.h"),
        header!("opal_fs_errors.h"),
    ] {
        std::fs::write(dir.join(name), contents)?;
    }
    Ok(())
}

/// Temporary runtime source file materialized for the system C compiler.
pub struct RuntimeTempFile {
    /// Path to the temporary directory containing the runtime source and headers.
    dir: PathBuf,
    /// Path to the generated temporary C runtime source file.
    source_file: PathBuf,
}

impl RuntimeTempFile {
    /// Create a uniquely named temporary directory with runtime source and headers.
    pub(crate) fn create() -> Result<Self, CompileError> {
        Self::materialize(Profile::Ordinary)
    }

    /// Build a private runtime that cannot install process signal handlers.
    pub(super) fn reload() -> Result<Self, CompileError> {
        Self::materialize(Profile::Reload)
    }

    /// Build the worker runtime for native test cases.
    pub(crate) fn worker() -> Result<Self, CompileError> {
        Self::materialize(Profile::Worker)
    }

    /// Build a scripted terminal integration fixture.
    #[cfg(feature = "integration")]
    pub(super) fn scripted() -> Result<Self, CompileError> {
        Self::materialize(Profile::Scripted)
    }

    /// Keep each runtime profile in a private directory.
    fn materialize(profile: Profile) -> Result<Self, CompileError> {
        let timestamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|error| CompileError::Io(std::io::Error::other(error)))?
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "opal_runtime_{}_{}/",
            std::process::id(),
            timestamp
        ));
        std::fs::create_dir_all(&dir).map_err(CompileError::Io)?;

        // Write the C runtime source file
        let source_file = dir.join("opal_runtime.c");
        let runtime = Self { dir, source_file };
        write(runtime.path(), runtime.include_dir(), profile).map_err(CompileError::Io)?;
        Ok(runtime)
    }

    /// Borrow the filesystem path for this temporary runtime source file.
    #[expect(
        clippy::missing_const_for_fn,
        reason = "PathBuf deref to Path is not const on stable"
    )]
    pub(crate) fn path(&self) -> &Path {
        &self.source_file
    }

    /// Borrow the filesystem path for the temporary directory containing headers.
    #[expect(
        clippy::missing_const_for_fn,
        reason = "PathBuf deref to Path is not const on stable"
    )]
    pub(crate) fn include_dir(&self) -> &Path {
        &self.dir
    }
}

impl Drop for RuntimeTempFile {
    fn drop(&mut self) {
        drop(std::fs::remove_dir_all(&self.dir));
    }
}
