//! A reload generation is one closed project, not a bag of independently
//! replaceable native objects. Re-run discovery, linking of effect summaries,
//! specialization and ownership verification before exposing the image.
use super::object::Image;
use super::{
    CodegenError, Command, CompileError, CompileRunPolicy, Decl, Module, Path, PathBuf, Program,
    RuntimeTempFile, TargetTriple, compile_project_with_linker, run_subprocess_for_phase,
};

/// Check the same syntax tree used for emission, not a second read of main.op.
pub(super) fn validate_entry(program: &Program, module: &Module<'_>) -> Result<(), CompileError> {
    // The host receives process status only. Do not let a successful
    // application result (possibly owning a provider pin) go unobserved.
    let scheduled = program.declarations.iter().any(|decl| {
        matches!(*decl,
            Decl::Function { is_entry: true, ref metadata, ref return_types, .. }
                if metadata.is_async && crate::codegen::functions::declaration_results(return_types.as_deref())
                    .is_ok_and(|results| results == [crate::type_system::types::CoreType::Unit])
        )
    });
    let ctx = module.get_context();
    let argv = ctx
        .i8_type()
        .ptr_type(inkwell::AddressSpace::default())
        .ptr_type(inkwell::AddressSpace::default());
    let abi = ctx
        .i32_type()
        .fn_type(&[ctx.i32_type().into(), argv.into()], false);
    let Some(entry) = module
        .get_function("main")
        .filter(|entry| scheduled && entry.get_type() == abi && entry.count_basic_blocks() != 0)
    else {
        return Err(CompileError::Codegen(CodegenError::new(
            "checked reload requires an async entry returning void with the generated main ABI",
        )));
    };
    // Only a validated wrapper receives this reserved name. Never fall back
    // to a `main` exported by another image or the host executable.
    entry.as_global_value().set_name("opal_std_reload_main");
    Ok(())
}

/// Build in a fresh, private directory supplied by the owning loader.
pub fn compile(project: &Path, directory: &Path) -> Result<PathBuf, CompileError> {
    compile_project_with_linker(
        project,
        directory,
        &TargetTriple::host(),
        Image::CheckedReload,
        |objects, output| {
            let runtime = RuntimeTempFile::create()?;
            let image = output.with_extension("so");
            let exports = directory.join("exports.map");
            std::fs::write(&exports, "{ global: opal_std_reload_main; local: *; };\n")
                .map_err(CompileError::Io)?;
            // No earlier generation may supply a reference from this one. Keep
            // helpers, runtime state, and every managed type inside the image.
            let mut command = Command::new("cc");
            command
                .args([
                    "-shared",
                    "-fPIC",
                    "-Wl,-Bsymbolic,-z,defs",
                    "-Xlinker",
                    "--version-script",
                    "-Xlinker",
                ])
                .arg(exports)
                .args(objects)
                .arg(runtime.path())
                .args(["-pthread", "-ldl", "-lm", "-o"])
                .arg(&image);
            run_subprocess_for_phase(
                &mut command,
                CompileRunPolicy::bounded_for_test_harness().link,
                "link checked reload generation",
            )?;
            Ok(image)
        },
    )
}
