//! Shared object emission for executables and reloadable project generations.
use super::{CodegenError, Module, Path, TargetTriple};
use inkwell::targets::{InitializationConfig, RelocMode, Target};

/// Admission policy is explicit, not inferred from a target relocation flag.
#[derive(Clone, Copy)]
pub(super) enum Image {
    /// Ordinary application or integration binary.
    Executable,
    /// Rechecked whole-project library with a private entry ABI.
    #[cfg(target_os = "linux")]
    CheckedReload,
}

impl Image {
    /// Select position-independent code only for dynamic generations.
    pub(super) const fn relocation(self) -> RelocMode {
        match self {
            Self::Executable => RelocMode::Default,
            #[cfg(target_os = "linux")]
            Self::CheckedReload => RelocMode::PIC,
        }
    }
}

/// Place frame slots and verify the lowered module with either relocation ABI.
pub(super) fn emit(
    module: &Module<'_>,
    path: &Path,
    target: &TargetTriple,
    relocation: RelocMode,
) -> Result<(), CodegenError> {
    Target::initialize_all(&InitializationConfig::default());
    let llvm_triple = target.to_llvm_string();
    let triple = inkwell::targets::TargetTriple::create(&llvm_triple);
    let target_machine = Target::from_triple(&triple)
        .map_err(|error| CodegenError::new(format!("failed to resolve LLVM target: {error}")))?
        .create_target_machine(
            &triple,
            "generic",
            "",
            inkwell::OptimizationLevel::Default,
            relocation,
            inkwell::targets::CodeModel::Default,
        )
        .ok_or_else(|| {
            CodegenError::new("failed to create LLVM target machine for object emission")
        })?;
    crate::codegen::stack_slots::place_fixed_slots(module);
    crate::codegen::suspension::lower(module, None)?;
    module.verify().map_err(|error| {
        CodegenError::new(format!(
            "LLVM module verification failed before object emission: {error}"
        ))
    })?;
    target_machine
        .write_to_file(module, inkwell::targets::FileType::Object, path)
        .map_err(|error| CodegenError::new(format!("failed to emit object file: {error}")))
}
