//! Check worker isolation against the same import aliases native codegen replaces.
extern crate alloc;
use super::{CheckedNativeModule, NativeCheckError, NativeTestProject, ResolvedDoubleSet};
use alloc::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

/// Any declared edge is instrumented, even if no attempt activates the double.
pub(super) fn check(
    project: &NativeTestProject,
    doubles: &ResolvedDoubleSet,
    modules: &BTreeMap<PathBuf, CheckedNativeModule>,
) -> Result<(), NativeCheckError> {
    if doubles.declarations.is_empty() {
        return Ok(());
    }
    let mut doubled_imports = BTreeMap::<&str, BTreeSet<&str>>::new();
    for double in doubles.declarations.values() {
        doubled_imports
            .entry(&double.edge.importing_module)
            .or_default()
            .extend(double.import_names.iter().map(String::as_str));
    }
    for (path, module) in modules {
        let errors = module
            .checker
            .native_worker_double_diagnostics(|importer, name| {
                project
                    .modules
                    .get(Path::new(importer))
                    .is_some_and(|loaded| {
                        doubled_imports
                            .get(loaded.identity.as_str())
                            .is_some_and(|names| names.contains(name))
                    })
            });
        if !errors.is_empty() {
            return Err(NativeCheckError::Type {
                path: path.clone(),
                errors,
            });
        }
    }
    Ok(())
}
