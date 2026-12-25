//! Checked whole-project reload on supported desktop hosts. Unlike the raw C plugin loader,
//! this host accepts only source projects, never unverified object metadata.
use crate::compiler::{CompileError, reload};
use core::ffi::{c_char, c_int, c_void};
use core::sync::atomic::{AtomicBool, Ordering};
use libloading::Library;
use std::path::Path;

/// Private versioned image entry. Only the host knows the atomic representation.
type Entry = unsafe extern "C" fn(
    c_int,
    *mut *mut c_char,
    extern "C" fn(*const c_void) -> c_int,
    *const c_void,
    extern "C" fn(unsafe extern "C" fn(*mut c_void), *mut c_void),
) -> c_int;

/// Serialize process-wide backend initialization and release across all images.
/// Only a native service worker may enter this section, never a scheduler.
extern "C" fn serialize_backend(action: unsafe extern "C" fn(*mut c_void), data: *mut c_void) {
    static BACKEND: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _guard = BACKEND
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    // SAFETY: The checked runtime provides the action and its matching live
    // context together. It joins every caller before returning from entry.
    unsafe {
        action(data);
    }
}

/// The image calls this on the local executor only, never from a signal handler.
extern "C" fn shutdown_requested(context: *const c_void) -> c_int {
    // SAFETY: run_with_shutdown lends this atomic for the entire synchronous call.
    let stop = unsafe { &*context.cast::<AtomicBool>() };
    c_int::from(stop.load(Ordering::Acquire))
}

/// Each generation has exactly one entry and shares no runtime ABI with any
/// other generation. Exclusive access prevents swapping during a scheduler run.
pub struct AsyncProjectHost {
    /// Pointer cannot escape the library that owns it.
    entry: Entry,
    /// Keep the code mapped until the application has drained its children.
    _library: Library,
    /// Keep the unique image path resolvable for runtime module pins. Fields
    /// drop in declaration order, so unload precedes directory removal.
    directory: tempfile::TempDir,
    /// Local scheduler state and native handles cannot migrate between runs.
    _local: core::marker::PhantomData<*mut ()>,
}

impl AsyncProjectHost {
    /// Compile and admit an entire project with an async entry point.
    ///
    /// # Safety
    /// The project and native toolchain must be trusted to execute in this
    /// process. This is not a sandbox. No foreign work or native state may
    /// escape the generated application's lifetime.
    ///
    /// # Errors
    /// Returns the original compilation diagnostics or an image loading error.
    pub unsafe fn load(project: &Path) -> Result<Self, CompileError> {
        let directory = tempfile::tempdir().map_err(CompileError::Io)?;
        let image = reload::compile(project, directory.path())?;
        // SAFETY: Only the fresh image built above from the caller's trusted
        // sources can enter here. Keep its private directory with the library.
        let library = unsafe { Library::new(image) }.map_err(load_error)?;
        // SAFETY: The compiler checked the generated C entry ABI in this
        // generation. Keep the handle and private function pointer together.
        let entry = unsafe {
            *library
                .get(b"opal_std_reload_main_v3\0")
                .map_err(load_error)?
        };
        Ok(Self {
            entry,
            _library: library,
            directory,
            _local: core::marker::PhantomData,
        })
    }

    /// Replace the active generation only after its replacement is admitted.
    ///
    /// # Safety
    /// The requirements of [`Self::load`] apply to the replacement project.
    ///
    /// # Errors
    /// A failed compile or load leaves the current generation unchanged.
    pub unsafe fn reload(&mut self, project: &Path) -> Result<(), CompileError> {
        // SAFETY: The caller accepts the same trust contract as initial load.
        let candidate = unsafe { Self::load(project) }?;
        *self = candidate;
        Ok(())
    }

    /// The generation directory is unique even when the source path is unchanged.
    #[cfg(test)]
    pub(super) fn mapping(&self) -> std::path::PathBuf {
        self.directory.path().to_path_buf()
    }

    /// Drive the checked entry with an empty user argument list. As for a
    /// standalone binary, a fatal runtime error can terminate the process.
    pub fn run(&mut self) -> i32 {
        self.run_with_shutdown(&AtomicBool::new(false))
    }

    /// Drive the entry with a host-owned shutdown source. Set the flag to true
    /// to wake `wait_for_shutdown` without installing handlers in unloadable code.
    pub fn run_with_shutdown(&mut self, stop: &AtomicBool) -> i32 {
        debug_assert!(
            self.directory.path().is_dir(),
            "generation directory removed while active"
        );
        let mut name = *b"opal\0";
        let mut argv = [name.as_mut_ptr().cast(), core::ptr::null_mut()];
        // SAFETY: Both argv slots and the mutable program name remain live for
        // the entire run. Exclusive access retains the loaded image.
        unsafe {
            (self.entry)(
                1,
                argv.as_mut_ptr(),
                shutdown_requested,
                core::ptr::from_ref(stop).cast(),
                serialize_backend,
            )
        }
    }
}

/// Preserve native loader diagnostics for the host.
fn load_error(error: libloading::Error) -> CompileError {
    CompileError::Io(std::io::Error::other(error))
}
