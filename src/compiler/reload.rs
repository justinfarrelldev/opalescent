//! A reload generation is one closed project, not a bag of independently
//! replaceable native objects. Re-run discovery, linking of effect summaries,
//! specialization and ownership verification before exposing the image.
use super::object::Image;
use super::{
    CodegenError, Command, CompileError, CompileRunPolicy, Decl, Module, Path, PathBuf, Program,
    RuntimeTempFile, TargetTriple, compile_project_with_linker, run_subprocess_for_phase,
};

/// Check the same syntax tree used for emission, not a second read of main.op.
pub(super) fn prepare_module(
    program: &Program,
    module: &Module<'_>,
    target: &TargetTriple,
    is_main: bool,
) -> Result<(), CompileError> {
    // Ordinary DLLs export public functions individually. A closed generation
    // uses those functions only internally, across its own object files.
    if target.is_windows() {
        for function in module.get_functions() {
            // Removing dllexport does not stop a public definition from
            // satisfying the CRT's own link-time initialization references.
            let name = function.get_name().to_string_lossy();
            if function.count_basic_blocks() != 0
                && matches!(
                    name.as_ref(),
                    "DllMain"
                        | "DllEntryPoint"
                        | "DllMainCRTStartup"
                        | "_DllMainCRTStartup"
                        | "_CRT_INIT"
                )
            {
                return Err(CompileError::Codegen(CodegenError::new(format!(
                    "`{name}` is reserved for DLL startup in a checked Windows generation"
                ))));
            }
            function
                .as_global_value()
                .set_dll_storage_class(inkwell::DLLStorageClass::Default);
        }
    }
    if !is_main {
        return Ok(());
    }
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
    if target.is_windows() {
        entry
            .as_global_value()
            .set_dll_storage_class(inkwell::DLLStorageClass::Export);
    }
    Ok(())
}

#[cfg(test)]
mod tests;

/// Compile the host generation.
pub fn compile(project: &Path, directory: &Path) -> Result<PathBuf, CompileError> {
    compile_for(project, directory, &TargetTriple::host())
}

/// Use the compiler's ordinary object emission and host runtime toolchain.
fn compile_for(
    project: &Path,
    directory: &Path,
    target: &TargetTriple,
) -> Result<PathBuf, CompileError> {
    let project = std::path::absolute(project).map_err(CompileError::Io)?;
    compile_project_with_linker(
        &project,
        directory,
        target,
        Image::CheckedReload,
        |objects, output| {
            let runtime = RuntimeTempFile::create()?;
            let ext = crate::build_system::dynamic_lib_extension(target);
            let image = output.with_extension(ext.trim_start_matches('.'));
            let runtime_object = if target.is_windows_msvc() {
                super::compile_runtime_c_to_obj_with_policy(
                    runtime.path(),
                    runtime.include_dir(),
                    CompileRunPolicy::bounded_for_test_harness().runtime_compile,
                )?
            } else {
                runtime.path().to_path_buf()
            };
            let mut command = image_command(target, objects, &runtime_object, directory, &image)?;
            run_subprocess_for_phase(
                &mut command,
                CompileRunPolicy::bounded_for_test_harness().link,
                "link checked reload generation",
            )?;
            Ok(image)
        },
    )
}

/// Keep the single entry ABI private to the generation on each object format.
fn image_command(
    target: &TargetTriple,
    objects: &[PathBuf],
    runtime: &Path,
    directory: &Path,
    image: &Path,
) -> Result<Command, CompileError> {
    use crate::build_system::Platform;
    if target.is_windows() {
        let mut command = super::build_linker_command(
            target,
            objects,
            runtime,
            image,
            runtime.parent().unwrap_or(directory),
        );
        if target.is_windows_msvc() {
            command.arg("/DLL");
        } else {
            // Loading a private image must not depend on a compiler DLL on PATH.
            command.args(["-shared", "-static-libgcc", "-Wl,--exclude-all-symbols"]);
        }
        return Ok(command);
    }
    let mut command = Command::new("cc");
    if target.platform == Platform::MacOs {
        command.args([
            "-dynamiclib",
            "-Wl,-undefined,error",
            "-Wl,-exported_symbol,_opal_std_reload_main",
        ]);
    } else {
        let exports = directory.join("exports.map");
        std::fs::write(&exports, "{ global: opal_std_reload_main; local: *; };\n")
            .map_err(CompileError::Io)?;
        command
            .args([
                "-shared",
                "-Wl,-Bsymbolic,-z,defs",
                "-Xlinker",
                "--version-script",
                "-Xlinker",
            ])
            .arg(exports);
    }
    command
        .arg("-fPIC")
        .args(objects)
        .arg(runtime)
        .args(["-pthread", "-lm"]);
    if target.platform == Platform::Linux {
        command.arg("-ldl");
    }
    command.arg("-o").arg(image);
    Ok(command)
}
