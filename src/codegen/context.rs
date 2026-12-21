//! LLVM code generation context management.

use super::native_functions::NativeFunctionAbi;
use inkwell::OptimizationLevel;
use inkwell::builder::Builder;
use inkwell::context::Context;
use inkwell::module::Module;
use inkwell::targets::{
    CodeModel, InitializationConfig, RelocMode, Target, TargetMachine, TargetTriple,
};
extern crate alloc;
use alloc::collections::{BTreeMap, BTreeSet};
use core::cell::RefCell;

/// Error type for code generation context creation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CodegenError {
    /// LLVM target not supported on this platform.
    UnsupportedTarget(String),
}

/// Shared LLVM handles used by code generation passes.
#[expect(
    clippy::partial_pub_fields,
    reason = "Native ABI metadata changes only through validated declarations, unlike public LLVM handles"
)]
pub struct CodegenContext<'context> {
    /// Owning LLVM context for all IR allocations.
    pub context: &'context Context,
    /// Current compilation unit module.
    pub module: Module<'context>,
    /// IR builder used by lowering routines.
    pub builder: Builder<'context>,
    /// Optional target machine for target-aware code generation.
    pub target_machine: Option<TargetMachine>,
    /// Target triple for cross-compilation support.
    pub target: crate::build_system::targets::TargetTriple,
    /// Explicit test-build declarations; never inferred from LLVM struct shapes.
    pub(super) native_functions: RefCell<BTreeMap<String, NativeFunctionAbi<'context>>>,
    /// Source nominal values whose ABI uses an RC payload, not a C opaque pointer.
    managed_nominals: RefCell<BTreeSet<String>>,
    /// Only closed applications with no weak constructor may retire shared owners.
    pub(crate) weak_free: bool,
    /// Synchronous bodies reached through the project's async call graph.
    pub(crate) scheduler_helpers: BTreeSet<String>,
    /// Module accessors cannot reuse a cache across entry invocations.
    pub(crate) repeatable_entry: bool,
    /// Generic cold bodies have no unspecialized application ABI. Keep
    /// their syntax next to the canonical specialization table, not in a frame.
    pub(super) cold_templates: BTreeMap<String, crate::ast::Stmt>,
    /// Canonical providers of generic async imports by visible name.
    pub(super) cold_origins: super::cold_templates::Origins,
    /// Shared project demand list for externally visible specializations.
    pub(crate) cold_requests: super::cold_templates::Requests,
    /// Declared concrete generic bodies awaiting emission in their source modules.
    pub(super) native_specializations:
        RefCell<BTreeMap<String, super::native_generics::Specialization>>,
}

impl<'context> CodegenContext<'context> {
    /// Create a new codegen context with an explicit target triple.
    ///
    /// # Arguments
    ///
    /// * `context` - The LLVM context for IR allocations
    /// * `module_name` - Name of the compilation unit module
    /// * `target` - The target triple to compile for
    ///
    /// # Errors
    ///
    /// Returns `CodegenError::UnsupportedTarget` if LLVM does not support the target.
    pub fn for_triple(
        context: &'context Context,
        module_name: &str,
        target: &crate::build_system::targets::TargetTriple,
    ) -> Result<Self, CodegenError> {
        let module = context.create_module(module_name);
        let builder = context.create_builder();
        let llvm_triple_str = target.to_llvm_string();
        let inkwell_triple = TargetTriple::create(&llvm_triple_str);
        module.set_triple(&inkwell_triple);

        let target_machine = Self::create_target_machine_for_triple(&inkwell_triple)
            .ok_or(CodegenError::UnsupportedTarget(llvm_triple_str))?;
        module.set_data_layout(&target_machine.get_target_data().get_data_layout());

        Ok(Self {
            context,
            module,
            builder,
            target_machine: Some(target_machine),
            target: target.clone(),
            native_functions: RefCell::new(BTreeMap::new()),
            managed_nominals: RefCell::new(BTreeSet::new()),
            weak_free: false,
            scheduler_helpers: BTreeSet::new(),
            repeatable_entry: false,
            cold_templates: BTreeMap::new(),
            cold_origins: BTreeMap::new(),
            cold_requests: super::cold_templates::Requests::default(),
            native_specializations: RefCell::new(BTreeMap::new()),
        })
    }

    /// Register source nominal ABI names before lowering any function bodies.
    pub(crate) fn set_managed_nominals(&self, products: BTreeSet<String>) {
        self.managed_nominals.replace(products);
    }

    /// Whether an otherwise nominal pointer has a compiler-owned RC header.
    pub(crate) fn is_managed_nominal(&self, name: &str) -> bool {
        let nominal_types = self.managed_nominals.borrow();
        nominal_types.contains(name)
            || name
                .rsplit_once('.')
                .is_some_and(|(family, _)| nominal_types.contains(family))
    }

    /// Create a new codegen context with host target triple.
    ///
    /// # Panics
    ///
    /// Panics if the host target cannot be materialized into an LLVM target machine.
    #[must_use]
    pub fn new(context: &'context Context, module_name: &str) -> Self {
        let host_triple = crate::build_system::targets::TargetTriple {
            arch: if cfg!(target_arch = "aarch64") {
                crate::build_system::targets::Architecture::Aarch64
            } else {
                crate::build_system::targets::Architecture::X86_64
            },
            platform: if cfg!(target_os = "windows") {
                crate::build_system::targets::Platform::Windows
            } else if cfg!(target_os = "macos") {
                crate::build_system::targets::Platform::MacOs
            } else {
                crate::build_system::targets::Platform::Linux
            },
            env: if cfg!(target_env = "msvc") {
                Some(crate::build_system::targets::TripleEnv::Msvc)
            } else if cfg!(target_env = "musl") {
                Some(crate::build_system::targets::TripleEnv::Musl)
            } else {
                Some(crate::build_system::targets::TripleEnv::Gnu)
            },
        };
        Self::for_triple(context, module_name, &host_triple)
            .expect("host target should always be supported")
    }

    /// Return the active target triple configured on the module.
    #[must_use]
    pub fn target_triple(&self) -> TargetTriple {
        self.module.get_triple()
    }

    /// Try constructing a target machine for a given triple.
    fn create_target_machine_for_triple(triple: &TargetTriple) -> Option<TargetMachine> {
        Target::initialize_all(&InitializationConfig::default());

        let target = Target::from_triple(triple).ok()?;
        target.create_target_machine(
            triple,
            "generic",
            "",
            OptimizationLevel::None,
            RelocMode::Default,
            CodeModel::Default,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::build_system::targets::parse_target_triple;

    #[test]
    fn for_triple_windows_msvc() {
        let ctx = Context::create();
        let target = parse_target_triple("x86_64-pc-windows-msvc").expect("valid triple");
        let result = CodegenContext::for_triple(&ctx, "test_module", &target);
        assert!(result.is_ok(), "should construct context for Windows MSVC");
        let codegen_ctx = result.unwrap();
        let triple_str = codegen_ctx.target_triple().to_string();
        assert!(
            triple_str.contains("windows"),
            "LLVM triple should contain 'windows', got: {triple_str}"
        );
    }

    #[test]
    fn for_triple_linux_gnu() {
        let ctx = Context::create();
        let target = parse_target_triple("x86_64-unknown-linux-gnu").expect("valid triple");
        let result = CodegenContext::for_triple(&ctx, "test_module", &target);
        assert!(result.is_ok(), "should construct context for Linux GNU");
        let codegen_ctx = result.unwrap();
        let triple_str = codegen_ctx.target_triple().to_string();
        assert!(
            triple_str.contains("linux"),
            "LLVM triple should contain 'linux', got: {triple_str}"
        );
    }

    #[test]
    fn for_triple_error_type_exists() {
        let err = CodegenError::UnsupportedTarget("test-triple".to_owned());
        match err {
            CodegenError::UnsupportedTarget(triple) => {
                assert_eq!(triple, "test-triple");
            }
        }
    }
}
