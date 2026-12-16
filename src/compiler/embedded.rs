//! Materialize the same C sources and private headers for application and
//! native scenario linking. The compiler need not run in the source tree.
use std::io::{Result, Write};
use std::path::Path;

/// Keep the installed filename and embedded path in one place.
macro_rules! header {
    ($name:literal) => {
        (
            $name,
            include_bytes!(concat!("../../runtime/", $name)).as_slice(),
        )
    };
}

/// Include long-turn diagnostics by default only in debug compiler builds.
pub(super) fn write(source_file: &Path, dir: &Path) -> Result<()> {
    let mut source = std::fs::File::create(source_file)?;
    if cfg!(debug_assertions) {
        source.write_all(b"#define OPAL_ASYNC_DEBUG\n")?;
    }
    source.write_all(super::RUNTIME_SOURCE.as_bytes())?;
    for (name, contents) in [
        header!("opal_portability.h"),
        header!("opal_async_worker.h"),
        header!("opal_async_scope.h"),
        header!("opal_async_deadline.h"),
        header!("opal_module_pin.h"),
        header!("opal_rc.h"),
        header!("opal_runtime.h"),
        header!("opal_fs_errors.h"),
    ] {
        std::fs::write(dir.join(name), contents)?;
    }
    Ok(())
}
