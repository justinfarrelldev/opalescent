//! Corrupt a live lowering environment, not just a synthetic analysis plan.
use super::{CodegenContext, CodegenEnv, CoreType};
use crate::codegen::expressions::VariableBinding;
use inkwell::context::Context;

#[test]
fn perceus_rejects_replaced_or_missing_cleanup_slot() {
    let llvm = Context::create();
    let codegen = CodegenContext::new(&llvm, "cleanup");
    let function =
        codegen
            .module
            .add_function("sample", llvm.void_type().fn_type(&[], false), None);
    codegen
        .builder
        .position_at_end(llvm.append_basic_block(function, "entry"));
    let ty = llvm.i8_type().ptr_type(inkwell::AddressSpace::default());
    let mut env = CodegenEnv::new(false);
    let _depth = env.enter_scope();
    let owner = VariableBinding {
        alloca: codegen.builder.build_alloca(ty, "owner").expect("slot"),
        core_type: CoreType::String,
        length: None,
        capacity: None,
        is_mutable: false,
    };
    env.variables.insert(String::from("name"), owner);
    env.register_scope_binding("name");
    let mut missing = CodegenEnv::new(false);
    missing.scope_stack.clone_from(&env.scope_stack);
    missing.variables.remove("name");
    assert!(missing.exit_scope_cleanup(&codegen, &[]).is_err());
    env.variables.get_mut("name").expect("registered").alloca = codegen
        .builder
        .build_alloca(ty, "stale")
        .expect("different slot");
    assert!(env.exit_scope_cleanup(&codegen, &[]).is_err());
}
