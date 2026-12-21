//! Standard runtime functions use the platform C ABI. Source functions and
//! async packets keep their own ABI and never pass through this adapter.
use super::{CodegenContext, FunctionValue, declare_fs_result_function};
use inkwell::{module::Linkage, types::FunctionType};

/// Central declaration boundary for scalar and aggregate C bindings.
pub(super) struct Runtime<'cg, 'ctx>(pub(super) &'cg CodegenContext<'ctx>);

impl<'ctx> Runtime<'_, 'ctx> {
    /// Reuse an existing runtime declaration, including any hidden parameter.
    pub(super) fn get_function(&self, name: &str) -> Option<FunctionValue<'ctx>> {
        self.0.module.get_function(name)
    }

    /// On Win64 both MSVC and GNU return two-word application packets via
    /// caller storage. Do not rely on LLVM's non-C aggregate calling rules.
    pub(super) fn add_function(
        &self,
        name: &str,
        signature: FunctionType<'ctx>,
        linkage: Option<Linkage>,
    ) -> FunctionValue<'ctx> {
        if self.0.target.is_windows() {
            if let Some(inkwell::types::BasicTypeEnum::StructType(packet)) =
                signature.get_return_type()
            {
                let params = signature.get_param_types();
                return declare_fs_result_function(self.0, name, packet, &params);
            }
        }
        self.0.module.add_function(name, signature, linkage)
    }
}
