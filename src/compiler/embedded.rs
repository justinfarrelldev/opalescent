//! Materialize the same C sources and private headers for application and
//! native scenario linking. The compiler need not run in the source tree.
use std::io::Result;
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

/// Install the runtime and every private header it includes together.
pub(super) fn write(source_file: &Path, dir: &Path) -> Result<()> {
    std::fs::write(source_file, super::RUNTIME_SOURCE)?;
    for (name, contents) in [
        header!("opal_portability.h"),
        header!("opal_module_pin.h"),
        header!("opal_rc.h"),
        header!("opal_runtime.h"),
        header!("opal_fs_errors.h"),
    ] {
        std::fs::write(dir.join(name), contents)?;
    }
    Ok(())
}
