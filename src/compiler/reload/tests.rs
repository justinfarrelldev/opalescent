//! Cross-link a checked image when a MinGW toolchain is installed.
use super::*;
use crate::build_system::parse_target_triple;
use std::fs;

#[test]
fn checked_reload_windows_reserves_dll_initialization_in_every_module() {
    for triple in ["x86_64-pc-windows-gnu", "x86_64-pc-windows-msvc"] {
        let target = parse_target_triple(triple).expect("target");
        for name in ["DllMain", "DllEntryPoint", "DllMainCRTStartup"] {
            let directory = tempfile::tempdir().expect("staging");
            let src = directory.path().join("src");
            fs::create_dir_all(&src).expect("source directory");
            let provider = format!(
                "##\n  Description: Ordinary helper used by the checked entry.\n##\npublic lookup = f(): int64 => 42\n\n##\n  Description: An unused declaration must not replace a startup hook.\n##\npublic {name} = f(): int32 => 0\n"
            );
            fs::write(src.join("lookup.op"), provider).expect("provider");
            fs::write(src.join("main.op"), "import lookup from ./lookup\n##\n  Description: Only call the ordinary lookup in this generation.\n##\nentry main = async f(): void =>\n    let _n = lookup()\n    return void\n").expect("entry");
            let result = compile_project_with_linker(
                directory.path(),
                &directory.path().join("build"),
                &target,
                Image::CheckedReload,
                |_, path| Ok(path.to_path_buf()),
            );
            let diagnostic = result.expect_err("reserved CRT entry").to_string();
            assert!(
                diagnostic.contains(name) && diagnostic.contains("DLL startup"),
                "{diagnostic}"
            );
        }
    }
}

#[test]
fn checked_reload_link_policy_is_platform_specific() {
    for (triple, required, forbidden) in [
        ("x86_64-darwin", "-dynamiclib", "-ldl"),
        ("x86_64-pc-windows-msvc", "/DLL", "-pthread"),
        ("x86_64-pc-windows-gnu", "-shared", "-ldl"),
        (
            "x86_64-unknown-linux-gnu",
            "-Wl,-Bsymbolic,-z,defs",
            "-no-pie",
        ),
    ] {
        let target = parse_target_triple(triple).expect("target");
        let directory = tempfile::tempdir().expect("staging");
        let command = image_command(
            &target,
            &[],
            Path::new("runtime.obj"),
            directory.path(),
            &directory.path().join("image"),
        )
        .expect("image command");
        assert!(command.get_args().any(|arg| arg == required), "{command:?}");
        assert!(
            !command.get_args().any(|arg| arg == forbidden),
            "{command:?}"
        );
        assert!(!command.get_args().any(|arg| arg == "-no-pie"));
    }
}

#[cfg(target_os = "linux")]
#[test]
fn checked_reload_mingw_image_exports_only_the_validated_wrapper() {
    if crate::build_system::detect_mingw().is_none() {
        return;
    }
    let target = parse_target_triple("x86_64-pc-windows-gnu").expect("target");
    let directory = tempfile::tempdir().expect("staging");
    let src = directory.path().join("src");
    fs::create_dir_all(&src).expect("source directory");
    fs::write(src.join("lookup.op"), "##\n  Description: Read the checked dependency value.\n##\npublic lookup = f(): int64 =>\n    return 42\n").expect("provider");
    fs::write(src.join("main.op"), "import lookup from ./lookup\nimport print_async from standard.async\nimport type StdoutWriteErrors from standard.errors\n##\n  Description: Drive the checked provider in the DLL.\n##\nentry main = async f(): void errors StdoutWriteErrors =>\n    let n = lookup()\n    propagate await print_async('[{n}]')\n    return void\n").expect("entry");
    let image = compile_for(directory.path(), &directory.path().join("build"), &target)
        .expect("cross-link generation");
    assert!(image.ends_with("program.dll"));
    eprintln!(
        "linked {} byte PE generation",
        fs::metadata(&image).expect("image").len()
    );
    if std::env::var_os("OPAL_TEST_WINE_RELOAD").is_some() {
        let provider = src.join("lookup.op");
        let original = fs::read_to_string(&provider).expect("original");
        let replacement = directory.path().join("replacement");
        fs::write(
            &provider,
            original.replace("return 42", "print('wait')\n    return 42"),
        )
        .expect("incompatible replacement");
        let failure = compile_for(directory.path(), &replacement, &target).expect_err("blocked");
        assert!(
            format!("{failure:?}").contains("print_async"),
            "{failure:?}"
        );
        assert!(!replacement.join("program.dll").exists());
        fs::write(&provider, original.replace("return 42", "return 43")).expect("replacement");
        compile_for(directory.path(), &replacement, &target).expect("rechecked replacement");
        compile_for(
            Path::new("test-projects/async-fallible"),
            &directory.path().join("fallible"),
            &target,
        )
        .expect("fallible async image");
        exercise_dll(&image);
    }
    let mut inspect = Command::new("x86_64-w64-mingw32-objdump");
    inspect.arg("-p").arg(&image);
    let output = crate::bounded_proc::run_command(
        &mut inspect,
        CompileRunPolicy::bounded_for_test_harness().link,
        "inspect checked DLL",
    )
    .expect("export table");
    let table = String::from_utf8_lossy(&output.stdout);
    let names = table
        .split_once("[Ordinal/Name Pointer] Table")
        .expect("PE exports")
        .1;
    let exports: Vec<_> = names
        .lines()
        .map(str::trim)
        .skip_while(|line| line.is_empty())
        .take_while(|line| line.starts_with('['))
        .map(|line| line.split_once(']').expect("ordinal").1.trim())
        .collect();
    assert_eq!(exports, ["opal_std_reload_main_v2"]);
    for heading in ["Export Address Table", "[Name Pointer/Ordinal] Table"] {
        let count = table
            .lines()
            .find_map(|line| line.trim().strip_prefix(heading))
            .expect("export count");
        assert_eq!(usize::from_str_radix(count.trim(), 16), Ok(1));
    }
}

/// The optional Wine smoke test uses a disposable prefix supplied by the caller.
#[cfg(target_os = "linux")]
fn exercise_dll(image: &Path) {
    let dir = image.parent().expect("staging");
    let prefix = std::env::var_os("WINEPREFIX").expect("provide a disposable WINEPREFIX");
    let policy = CompileRunPolicy::bounded_for_test_harness();
    let mut cc = Command::new("x86_64-w64-mingw32-gcc");
    cc.arg("tests/async_reload_windows.c")
        .arg("-o")
        .arg(dir.join("probe.exe"));
    crate::bounded_proc::run_command(&mut cc, policy.link, "compile DLL host").expect("host");
    let mut wine = Command::new("wine");
    wine.current_dir(dir)
        .env("WINEPREFIX", prefix)
        .arg("probe.exe");
    let output = crate::bounded_proc::run_command(&mut wine, policy.link, "drive checked DLL")
        .expect("probe");
    let stdout = String::from_utf8_lossy(&output.stdout).replace("\r\n", "\n");
    assert_eq!(stdout, "[42]\n[42]\n[43]\n[43]\n");
}
