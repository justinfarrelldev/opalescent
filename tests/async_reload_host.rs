//! Exercise checked admission and rollback with the native compiler and loader.
#![cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]

#[cfg(test)]
mod tests {
    use opalescent::bounded_proc::{RunPolicy, run_command};
    use opalescent::compiler::CompileError;
    use opalescent::hot_reload::checked::AsyncProjectHost;
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::process::Command;
    use std::time::Duration;

    /// Keep the generated applications and their C stdout outside the parent test process.
    #[test]
    fn checked_reload_rolls_back_on_the_native_host() {
        let scratch = tempfile::tempdir().expect("isolated reload workspace");
        let images = scratch.path().join("images");
        fs::create_dir_all(&images).expect("private image staging directory");
        let mut child = Command::new(std::env::current_exe().expect("test executable"));
        child
            .args([
                "--exact",
                "tests::drive_checked_reload",
                "--ignored",
                "--nocapture",
            ])
            .current_dir(scratch.path())
            .env("TMPDIR", &images)
            .env("TMP", &images)
            .env("TEMP", &images);
        let output = run_command(
            &mut child,
            RunPolicy::Bounded {
                timeout: Duration::from_secs(480),
                grace: Duration::from_secs(2),
                kill_group: true,
            },
            "run native checked reload transaction",
        );
        assert!(
            output.is_ok(),
            "{}",
            output.as_ref().expect_err("probe failed")
        );
        let stdout = String::from_utf8(output.expect("native reload probe").stdout)
            .expect("reload probe UTF-8 output");
        let replies: Vec<_> = stdout
            .lines()
            .filter_map(|line| line.strip_prefix("checked reload: "))
            .collect();
        assert_eq!(
            replies,
            ["original", "original", "replacement", "replacement"],
            "{stdout}"
        );
    }

    /// Child entry: all executed Opalescent comes from checked-in local fixtures.
    #[test]
    #[ignore = "launched with a private workspace by the native host test"]
    fn drive_checked_reload() {
        assert_eq!(
            fs::canonicalize(std::env::temp_dir()).expect("private staging directory"),
            fs::canonicalize("images")
                .expect("run through checked_reload_rolls_back_on_the_native_host"),
            "run through checked_reload_rolls_back_on_the_native_host"
        );
        let project = Path::new("project");
        let source = project.join("src");
        fs::create_dir_all(&source).expect("source directory");
        fs::write(
            source.join("main.op"),
            include_bytes!("../test-projects/async-reload-rollback/src/main.op"),
        )
        .expect("stage entry");
        let provider = source.join("provider.op");
        let original_source =
            include_bytes!("../test-projects/async-reload-rollback/src/provider.op");
        let blocking_source =
            include_bytes!("../test-projects/async-reload-rollback/variants/blocking_provider.op");
        let replacement_source = include_bytes!(
            "../test-projects/async-reload-rollback/variants/replacement_provider.op"
        );
        fs::write(&provider, original_source).expect("stage initial provider");

        // SAFETY: The local compiler and checked-in sources are trusted. They use
        // only an image-local scheduler, a managed module value and stdout.
        let mut host = unsafe { AsyncProjectHost::load(project) }.expect("admit initial project");
        let [original] = image_directories().try_into().expect("one initial image");
        println!(); // Separate native output from the child's `test name ...` prefix.
        assert_eq!(host.run(), 0_i32);
        fs::write(&provider, blocking_source).expect("stage blocking provider");
        reject_blocking_provider(&mut host, project, &original);

        fs::write(&provider, replacement_source).expect("stage compatible provider");
        // SAFETY: This checked-in replacement changes only the cached reply value.
        unsafe { host.reload(project) }.expect("admit compatible replacement");
        let [replacement] = image_directories()
            .try_into()
            .expect("one replacement image");
        assert_ne!(
            replacement, original,
            "replacement needs a unique staging directory"
        );
        assert!(
            !original.exists(),
            "retired generation still exists: {original:?}"
        );
        assert_eq!(host.run(), 0_i32);
        fs::write(&provider, blocking_source).expect("restage blocking provider");
        reject_blocking_provider(&mut host, project, &replacement);

        drop(host);
        assert!(
            !replacement.exists(),
            "final generation still exists: {replacement:?}"
        );
        assert!(image_directories().is_empty(), "orphaned generation image");
    }

    /// Check the diagnostic and drive the exact generation active before rejection.
    fn reject_blocking_provider(host: &mut AsyncProjectHost, project: &Path, active: &Path) {
        // SAFETY: The candidate is a trusted local fixture, but the importing
        // caller must still be rejected before the blocking body is admitted.
        let result = unsafe { host.reload(project) };
        let error = result.expect_err("reject scheduler-blocking provider");
        let diagnostic = format!("{error:?}");
        assert!(
            matches!(error, CompileError::Report { .. })
                && diagnostic.contains("main -> lookup -> print")
                && diagnostic.contains("print_async"),
            "{diagnostic}"
        );
        assert_eq!(
            image_directories(),
            [active],
            "failed admission changed the active image"
        );
        assert_eq!(
            host.run(),
            0_i32,
            "rejected provider prevented the active generation from running"
        );
    }

    /// Find only checked generation images, not temporary C compiler files.
    fn image_directories() -> Vec<PathBuf> {
        let image = Path::new("program").with_extension(std::env::consts::DLL_EXTENSION);
        fs::read_dir(std::env::temp_dir())
            .expect("list private image directory")
            .map(|entry| entry.expect("image directory entry").path())
            .filter(|path| path.join(&image).is_file())
            .collect()
    }
}
