#![cfg(feature = "integration")]

#[cfg(test)]
mod tests {
    use std::path::Path;

    #[test]
    fn hot_reload_demo_project_exists() {
        assert!(
            Path::new("test-projects/hot-reload-demo/opal.toml").exists(),
            "hot-reload-demo opal.toml must exist"
        );
        assert!(
            Path::new("test-projects/hot-reload-demo/src/greeting.op").exists(),
            "hot-reload-demo src/greeting.op must exist"
        );
    }

    #[cfg(unix)]
    #[test]
    fn hot_reload_fs_loader_loads_and_unloads_shared_library() {
        use opalescent::hot_reload::loader::{FsModuleLoader, ModuleLoader};
        use std::fs;
        use std::process::{Command, Stdio};
        use std::time::Duration;

        let temp_dir = std::env::temp_dir();
        let lib_path = temp_dir.join(format!(
            "opalescent_hot_reload_integration_{}.so",
            std::process::id()
        ));
        let c_path = lib_path.with_extension("c");

        let c_source = "void module_entry(void) {}\n";
        fs::write(&c_path, c_source).expect("write C source");

        let child = Command::new("cc")
            .arg("-shared")
            .arg("-fPIC")
            .arg("-o")
            .arg(&lib_path)
            .arg(&c_path)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("invoke cc");

        let output = opalescent::bounded_proc::wait_for_child_output_with_timeout(
            child,
            Duration::from_secs(120),
            "hot reload integration external C compiler",
        )
        .expect("invoke cc");

        drop(fs::remove_file(&c_path));

        assert!(
            output.status.success(),
            "cc compilation failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(lib_path.exists(), "compiled shared library must exist");

        let mut loader = FsModuleLoader::new();
        let module_name = lib_path.to_string_lossy().to_string();

        let load_result = loader.load_module(&module_name);
        assert!(
            load_result.is_ok(),
            "FsModuleLoader should load real shared library: {load_result:?}"
        );

        let loaded_module = load_result.unwrap();
        assert_eq!(
            loaded_module.module_name, module_name,
            "loaded module name should match input path"
        );

        let unload_result = loader.unload_module(&module_name);
        assert!(
            unload_result.is_ok(),
            "FsModuleLoader should unload module without error: {unload_result:?}"
        );

        drop(fs::remove_file(&lib_path));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn active_rc_callback_keeps_a_retired_library_mapped() {
        let directory = tempfile::tempdir().expect("create isolated callback test directory");
        let library = directory.path().join("callback.so");
        let host = directory.path().join("host");
        run_callback_fixture_command(
            std::process::Command::new("cc")
                .args([
                    "-std=c11", "-Wall", "-Wextra", "-Werror", "-shared", "-fPIC",
                ])
                .arg("tests/integration_e2e/fixtures/perceus_drop_library.c")
                .arg("-o")
                .arg(&library),
            "compile callback library",
        );
        run_callback_fixture_command(
            std::process::Command::new("cc")
                .args([
                    "-std=c11",
                    "-Wall",
                    "-Wextra",
                    "-Werror",
                    "-I.",
                    "runtime/opal_rc.c",
                ])
                .args([
                    "tests/integration_e2e/fixtures/perceus_drop_host.c",
                    "-Wl,--wrap=dlopen",
                    "-ldl",
                    "-o",
                ])
                .arg(&host),
            "compile callback host",
        );
        run_callback_fixture_command(
            std::process::Command::new(&host).arg(&library),
            "drop object after releasing the host's module handle",
        );
    }

    /// Run a bounded command and report any compiler or runtime diagnostics.
    #[cfg(target_os = "linux")]
    fn run_callback_fixture_command(command: &mut std::process::Command, description: &str) {
        use std::process::Stdio;
        let child = command
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("start native callback fixture command");
        let result = opalescent::bounded_proc::wait_for_child_output_with_timeout(
            child,
            std::time::Duration::from_secs(30),
            description,
        )
        .expect("callback fixture command completed within deadline");
        assert!(
            result.status.success(),
            "{description}: {}",
            String::from_utf8_lossy(&result.stderr)
        );
    }

    #[cfg(unix)]
    #[test]
    fn hot_reload_fs_loader_returns_error_for_missing_library() {
        use opalescent::hot_reload::loader::{FsModuleLoader, HotReloadError, ModuleLoader};

        let mut loader = FsModuleLoader::new();
        let result = loader.load_module("/definitely/missing/opalescent_hot_reload_integration.so");
        assert!(
            matches!(result, Err(HotReloadError::ModuleLoadFailed { .. })),
            "missing library path must return ModuleLoadFailed"
        );
    }
}
