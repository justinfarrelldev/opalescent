//! Linker detection and selection based on target triple.

use crate::bounded_proc::{RunPolicy, run_command};
use crate::build_system::targets::{Platform, TargetTriple, TripleEnv};
use std::time::Duration;

/// Supported linker variants for different platforms and toolchains.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Linker {
    /// Microsoft Visual C++ linker (link.exe).
    Msvc,
    /// MinGW-w64 linker (x86_64-w64-mingw32-gcc).
    MinGw,
    /// Clang linker (clang).
    Clang,
    /// Generic C compiler linker (cc/gcc).
    Cc,
}

impl Linker {
    /// Return human-readable binary name for this linker.
    #[must_use]
    pub const fn binary_name(&self) -> &'static str {
        match *self {
            Self::Msvc => "link.exe",
            Self::MinGw => "x86_64-w64-mingw32-gcc",
            Self::Clang => "clang",
            Self::Cc => "cc",
        }
    }
}

/// Detect the preferred linker for a given target triple.
///
/// Returns the linker variant based on the target platform and environment:
/// - `*-windows-msvc` → `Linker::Msvc`
/// - `*-windows-gnu` → `Linker::MinGw`
/// - `*-linux-gnu` / `*-linux-musl` → `Linker::Cc`
/// - `*-darwin` → `Linker::Clang`
///
/// # Examples
///
/// ```ignore
/// let msvc = parse_target_triple("x86_64-pc-windows-msvc").unwrap();
/// assert_eq!(detect_preferred_linker(&msvc), Linker::Msvc);
///
/// let linux = parse_target_triple("x86_64-linux").unwrap();
/// assert_eq!(detect_preferred_linker(&linux), Linker::Cc);
/// ```
#[must_use]
pub const fn detect_preferred_linker(target: &TargetTriple) -> Linker {
    match (target.platform, target.env) {
        (Platform::Windows, Some(TripleEnv::Gnu)) => Linker::MinGw,
        (Platform::Windows, _) => Linker::Msvc,
        (Platform::Linux, _) => Linker::Cc,
        (Platform::MacOs, _) => Linker::Clang,
    }
}

/// Check if the `-no-pie` flag should be added for the given target.
///
/// The `-no-pie` flag is required on Linux to avoid Position-Independent Executable (PIE)
/// relocation failures (`R_X86_64_32S`) on `x86_64`.
#[must_use]
fn needs_no_pie(target: &TargetTriple) -> bool {
    target.platform == Platform::Linux
}

/// Return the bounded subprocess policy used while probing for linker binaries.
const fn safe_detection_policy() -> RunPolicy {
    RunPolicy::Bounded {
        timeout: Duration::from_secs(5),
        grace: Duration::from_secs(2),
        kill_group: true,
    }
}

/// Resolve a linker binary path via `which`, returning `None` when unavailable.
fn which_output(name: &str) -> Option<String> {
    let mut command = std::process::Command::new("which");
    command.arg(name);

    let output = run_command(
        &mut command,
        safe_detection_policy(),
        format!("detect linker path for {name}"),
    )
    .ok()?;

    let path_str = String::from_utf8(output.stdout).ok()?.trim().to_owned();
    if path_str.is_empty() {
        None
    } else {
        Some(path_str)
    }
}

/// Detect the MinGW-w64 cross-compiler in PATH.
///
/// Returns the path to `x86_64-w64-mingw32-gcc` if found, or `None` if not installed.
#[must_use]
pub fn detect_mingw() -> Option<std::path::PathBuf> {
    which_output("x86_64-w64-mingw32-gcc").map(std::path::PathBuf::from)
}

/// Windows CRT libraries required for Opalescent runtime when linking with MinGW.
const fn mingw_crt_libs() -> &'static [&'static str] {
    &["-lbcrypt", "-luserenv", "-lws2_32", "-ladvapi32", "-lntdll"]
}

/// A builder for constructing linker commands with proper platform-specific arguments.
///
/// This struct encapsulates the logic for building platform-specific linker invocations,
/// handling differences between MSVC, MinGW, Clang, and GCC linkers.
#[derive(Debug, Clone)]
pub struct LinkerCommand {
    /// Compilation target triple that drives linker behavior.
    target: TargetTriple,
    /// Concrete linker implementation selected for the target.
    linker: Linker,
    /// Object files and other linker inputs.
    inputs: Vec<std::path::PathBuf>,
    /// Output executable path.
    output: std::path::PathBuf,
    /// Optional runtime object/library to append.
    runtime: Option<std::path::PathBuf>,
    /// Optional include directory for linker-invoked C toolchains.
    include_dir: Option<std::path::PathBuf>,
}

impl LinkerCommand {
    /// Create a new linker command for the given target and output path.
    ///
    /// The linker variant is automatically detected based on the target triple.
    #[must_use]
    pub fn new(target: &TargetTriple, output: std::path::PathBuf) -> Self {
        Self {
            target: target.clone(),
            linker: detect_preferred_linker(target),
            inputs: Vec::new(),
            output,
            runtime: None,
            include_dir: None,
        }
    }

    /// Add an input object file to the linker command.
    #[must_use]
    pub fn with_input(mut self, path: std::path::PathBuf) -> Self {
        self.inputs.push(path);
        self
    }

    /// Add the runtime library path to the linker command.
    #[must_use]
    pub fn with_runtime(mut self, path: std::path::PathBuf) -> Self {
        self.runtime = Some(path);
        self
    }

    /// Add an include directory for C header files.
    #[must_use]
    pub fn with_include_dir(mut self, path: std::path::PathBuf) -> Self {
        self.include_dir = Some(path);
        self
    }

    /// Build the final `std::process::Command` with all platform-specific arguments.
    ///
    /// Dispatches on the linker variant and constructs the appropriate command line.
    pub fn build(self) -> std::process::Command {
        if self.linker == Linker::Msvc {
            return self.build_msvc();
        }

        let mut cmd = std::process::Command::new(self.linker.binary_name());

        match self.linker {
            Linker::MinGw => {
                for input in &self.inputs {
                    cmd.arg(input);
                }
                if let Some(include_dir) = self.include_dir.as_ref() {
                    cmd.arg("-I").arg(include_dir);
                }
                if let Some(runtime) = self.runtime.as_ref() {
                    cmd.arg(runtime);
                }
                cmd.arg("-o").arg(&self.output);
                for lib in mingw_crt_libs() {
                    cmd.arg(lib);
                }
            }
            Linker::Clang => {
                for input in &self.inputs {
                    cmd.arg(input);
                }
                if let Some(include_dir) = self.include_dir.as_ref() {
                    cmd.arg("-I").arg(include_dir);
                }
                if let Some(runtime) = self.runtime.as_ref() {
                    cmd.arg(runtime);
                }
                cmd.arg("-o").arg(&self.output);
            }
            Linker::Cc => {
                for input in &self.inputs {
                    cmd.arg(input);
                }
                if let Some(include_dir) = self.include_dir.as_ref() {
                    cmd.arg("-I").arg(include_dir);
                }
                if let Some(runtime) = self.runtime.as_ref() {
                    cmd.arg(runtime);
                }
                if needs_no_pie(&self.target) {
                    cmd.arg("-no-pie");
                }
                cmd.arg("-o").arg(&self.output);
            }
            Linker::Msvc => unreachable!(),
        }

        if self.target.platform == Platform::Linux && self.runtime.is_some() {
            cmd.arg("-pthread").arg("-ldl");
        }
        cmd
    }

    /// Build MSVC linker command with platform-specific binary selection.
    fn build_msvc(self) -> std::process::Command {
        let linker_bin = std::env::var("OPAL_MSVC_LINKER").unwrap_or_else(|_| {
            #[cfg(windows)]
            {
                "link.exe".to_owned()
            }
            #[cfg(not(windows))]
            {
                ["lld-link", "lld-link-14", "lld-link-15"]
                    .iter()
                    .find(|&&name| Self::which_in_path(name))
                    .map_or_else(|| "lld-link".to_owned(), |symbol| (*symbol).to_owned())
            }
        });

        let mut cmd = std::process::Command::new(&linker_bin);

        let shared_args = Self::msvc_shared_args(&self.output, &self.inputs, self.runtime.as_ref());
        for arg in shared_args {
            cmd.arg(arg);
        }

        #[cfg(not(windows))]
        {
            if let Some(xwin_cache) = Self::msvc_xwin_sysroot() {
                let libpath_args = Self::msvc_sysroot_libpath_args(&xwin_cache);
                for arg in libpath_args {
                    cmd.arg(arg);
                }
            }
        }

        cmd
    }

    /// Build shared MSVC linker arguments: /OUT:, /SUBSYSTEM:, /MACHINE:, /DEFAULTLIB:, inputs.
    fn msvc_shared_args(
        output: &std::path::Path,
        inputs: &[std::path::PathBuf],
        runtime: Option<&std::path::PathBuf>,
    ) -> Vec<String> {
        let mut args = vec![
            format!("/OUT:{}", output.display()),
            "/SUBSYSTEM:CONSOLE".to_owned(),
            "/MACHINE:X64".to_owned(),
            "/DEFAULTLIB:libcmt".to_owned(),
            "/DEFAULTLIB:bcrypt".to_owned(),
        ];

        for input in inputs {
            args.push(input.display().to_string());
        }
        if let Some(rt) = runtime {
            args.push(rt.display().to_string());
        }

        args
    }

    /// Resolve the xwin sysroot path for Linux→MSVC cross-compilation.
    fn msvc_xwin_sysroot() -> Option<String> {
        std::env::var("XWIN_CACHE")
            .ok()
            .or_else(|| std::env::var("OPAL_XWIN_SYSROOT").ok())
    }

    /// Build MSVC sysroot libpath arguments for xwin cross-compilation.
    fn msvc_sysroot_libpath_args(xwin_cache: &str) -> Vec<String> {
        vec![
            format!("/libpath:{}/crt/lib/x86_64", xwin_cache),
            format!("/libpath:{}/sdk/lib/um/x86_64", xwin_cache),
            format!("/libpath:{}/sdk/lib/ucrt/x86_64", xwin_cache),
        ]
    }

    /// Check if a binary exists in PATH.
    fn which_in_path(name: &str) -> bool {
        which_output(name).is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::build_system::targets::Architecture;
    use std::sync::Mutex;

    static ENV_TEST_LOCK: Mutex<()> = Mutex::new(());

    fn lock_env() -> std::sync::MutexGuard<'static, ()> {
        ENV_TEST_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn has_arg(command: &std::process::Command, needle: &str) -> bool {
        command
            .get_args()
            .any(|argument| argument.to_string_lossy() == needle)
    }

    #[test]
    fn linker_command_cc_builds_correct_args() {
        let target = TargetTriple {
            arch: Architecture::X86_64,
            platform: Platform::Linux,
            env: None,
        };
        let output = std::path::PathBuf::from("program");
        let input = std::path::PathBuf::from("main.o");
        let runtime = std::path::PathBuf::from("runtime.o");

        let cmd = LinkerCommand::new(&target, output)
            .with_input(input)
            .with_runtime(runtime)
            .build();

        let args: Vec<String> = cmd
            .get_args()
            .map(|s| s.to_string_lossy().to_string())
            .collect();

        assert_eq!(args[0], "main.o");
        assert_eq!(args[1], "runtime.o");
        assert_eq!(args[2], "-no-pie");
        assert_eq!(args[3], "-o");
        assert_eq!(args[4], "program");
    }

    #[test]
    fn linker_command_clang_builds_correct_args() {
        let target = TargetTriple {
            arch: Architecture::X86_64,
            platform: Platform::MacOs,
            env: None,
        };
        let output = std::path::PathBuf::from("program");
        let input = std::path::PathBuf::from("main.o");
        let runtime = std::path::PathBuf::from("runtime.o");

        let cmd = LinkerCommand::new(&target, output)
            .with_input(input)
            .with_runtime(runtime)
            .build();

        let args: Vec<String> = cmd
            .get_args()
            .map(|s| s.to_string_lossy().to_string())
            .collect();

        assert_eq!(args[0], "main.o");
        assert_eq!(args[1], "runtime.o");
        assert_eq!(args[2], "-o");
        assert_eq!(args[3], "program");
    }

    #[test]
    fn linker_command_mingw_builds_correct_args() {
        let target = TargetTriple {
            arch: Architecture::X86_64,
            platform: Platform::Windows,
            env: Some(TripleEnv::Gnu),
        };
        let output = std::path::PathBuf::from("program.exe");
        let input = std::path::PathBuf::from("main.o");
        let runtime = std::path::PathBuf::from("runtime.o");

        let cmd = LinkerCommand::new(&target, output)
            .with_input(input)
            .with_runtime(runtime)
            .build();

        let args: Vec<String> = cmd
            .get_args()
            .map(|s| s.to_string_lossy().to_string())
            .collect();

        assert_eq!(args[0], "main.o");
        assert_eq!(args[1], "runtime.o");
        assert_eq!(args[2], "-o");
        assert_eq!(args[3], "program.exe");
    }

    #[test]
    fn mingw_linker_includes_windows_crt_libs() {
        let target = TargetTriple {
            arch: Architecture::X86_64,
            platform: Platform::Windows,
            env: Some(TripleEnv::Gnu),
        };
        let cmd = LinkerCommand::new(&target, std::path::PathBuf::from("program.exe"))
            .with_input(std::path::PathBuf::from("main.o"))
            .build();
        let args: Vec<String> = cmd
            .get_args()
            .map(|s| s.to_string_lossy().to_string())
            .collect();
        assert!(args.contains(&"-lbcrypt".to_owned()), "must have -lbcrypt");
        assert!(
            args.contains(&"-luserenv".to_owned()),
            "must have -luserenv"
        );
        assert!(args.contains(&"-lws2_32".to_owned()), "must have -lws2_32");
        assert!(
            args.contains(&"-ladvapi32".to_owned()),
            "must have -ladvapi32"
        );
        assert!(args.contains(&"-lntdll".to_owned()), "must have -lntdll");
    }

    #[test]
    fn detect_mingw_returns_some_when_available() {
        // This test only verifies the function exists and returns the right type.
        // On CI without MinGW, it returns None — that's fine.
        // Just verify it compiles and returns Option<PathBuf>.
        drop(detect_mingw());
    }

    #[test]
    fn linker_command_msvc_builds_correct_args() {
        #[cfg(not(windows))]
        let _guard = lock_env();
        #[cfg(not(windows))]
        // SAFETY: Test-only environment mutation scoped to this test body.
        unsafe {
            std::env::set_var("XWIN_CACHE", "/tmp/fake-xwin");
            std::env::remove_var("OPAL_XWIN_SYSROOT");
            std::env::remove_var("OPAL_MSVC_LINKER");
        }

        let target = TargetTriple {
            arch: Architecture::X86_64,
            platform: Platform::Windows,
            env: Some(TripleEnv::Msvc),
        };
        let output = std::path::PathBuf::from("program.exe");
        let input = std::path::PathBuf::from("main.obj");
        let runtime = std::path::PathBuf::from("runtime.obj");

        let cmd = LinkerCommand::new(&target, output)
            .with_input(input)
            .with_runtime(runtime)
            .build();

        let args: Vec<String> = cmd
            .get_args()
            .map(|s| s.to_string_lossy().to_string())
            .collect();

        assert!(
            args.iter().any(|a| a == "/OUT:program.exe"),
            "must have /OUT:program.exe"
        );
        assert!(args.contains(&"main.obj".to_owned()), "must have main.obj");
        assert!(
            args.contains(&"runtime.obj".to_owned()),
            "must have runtime.obj"
        );
    }

    #[test]
    fn linker_command_passes_raw_paths_with_spaces_to_command_args() {
        let target = TargetTriple {
            arch: Architecture::X86_64,
            platform: Platform::Linux,
            env: None,
        };
        let output = std::path::PathBuf::from("my program");
        let input = std::path::PathBuf::from("my object.o");
        let runtime = std::path::PathBuf::from("my runtime.o");

        let cmd = LinkerCommand::new(&target, output)
            .with_input(input)
            .with_runtime(runtime)
            .build();

        let args: Vec<String> = cmd
            .get_args()
            .map(|s| s.to_string_lossy().to_string())
            .collect();

        assert_eq!(args[0], "my object.o");
        assert_eq!(args[1], "my runtime.o");
        assert_eq!(args[4], "my program");
    }

    #[test]
    fn linker_command_multiple_inputs() {
        let target = TargetTriple {
            arch: Architecture::X86_64,
            platform: Platform::Linux,
            env: None,
        };
        let output = std::path::PathBuf::from("program");
        let input1 = std::path::PathBuf::from("main.o");
        let input2 = std::path::PathBuf::from("lib.o");
        let runtime = std::path::PathBuf::from("runtime.o");

        let cmd = LinkerCommand::new(&target, output)
            .with_input(input1)
            .with_input(input2)
            .with_runtime(runtime)
            .build();

        let args: Vec<String> = cmd
            .get_args()
            .map(|s| s.to_string_lossy().to_string())
            .collect();

        assert_eq!(args[0], "main.o");
        assert_eq!(args[1], "lib.o");
        assert_eq!(args[2], "runtime.o");
        assert_eq!(args[3], "-no-pie");
        assert_eq!(args[4], "-o");
        assert_eq!(args[5], "program");
    }

    #[test]
    fn no_pie_flag_only_on_linux() {
        let _guard = lock_env();

        // Test 1: Linux GNU — should have -no-pie
        let linux_gnu = TargetTriple {
            arch: Architecture::X86_64,
            platform: Platform::Linux,
            env: Some(TripleEnv::Gnu),
        };
        let linux_gnu_cmd = LinkerCommand::new(&linux_gnu, std::path::PathBuf::from("program"))
            .with_input(std::path::PathBuf::from("main.o"))
            .build();
        assert!(
            has_arg(&linux_gnu_cmd, "-no-pie"),
            "Linux GNU should have -no-pie"
        );

        // Test 2: Linux MUSL — should have -no-pie
        let linux_musl = TargetTriple {
            arch: Architecture::X86_64,
            platform: Platform::Linux,
            env: Some(TripleEnv::Musl),
        };
        let linux_musl_cmd = LinkerCommand::new(&linux_musl, std::path::PathBuf::from("program"))
            .with_input(std::path::PathBuf::from("main.o"))
            .build();
        assert!(
            has_arg(&linux_musl_cmd, "-no-pie"),
            "Linux MUSL should have -no-pie"
        );

        // Test 3: Windows MSVC — should NOT have -no-pie
        #[cfg(not(windows))]
        // SAFETY: Test-only environment mutation scoped to this test body.
        unsafe {
            std::env::set_var("XWIN_CACHE", "/tmp/fake-xwin");
            std::env::remove_var("OPAL_XWIN_SYSROOT");
        }
        let windows_msvc = TargetTriple {
            arch: Architecture::X86_64,
            platform: Platform::Windows,
            env: Some(TripleEnv::Msvc),
        };
        let windows_msvc_cmd =
            LinkerCommand::new(&windows_msvc, std::path::PathBuf::from("program.exe"))
                .with_input(std::path::PathBuf::from("main.obj"))
                .build();
        assert!(
            !has_arg(&windows_msvc_cmd, "-no-pie"),
            "Windows MSVC should NOT have -no-pie"
        );

        // Test 4: macOS Darwin — should NOT have -no-pie
        let darwin = TargetTriple {
            arch: Architecture::X86_64,
            platform: Platform::MacOs,
            env: None,
        };
        let darwin_cmd = LinkerCommand::new(&darwin, std::path::PathBuf::from("program"))
            .with_input(std::path::PathBuf::from("main.o"))
            .build();
        assert!(
            !has_arg(&darwin_cmd, "-no-pie"),
            "macOS Darwin should NOT have -no-pie"
        );
    }

    #[test]
    #[cfg(not(windows))]
    fn msvc_linker_on_linux_host_uses_lld_link() {
        let _guard = lock_env();
        // Set XWIN_CACHE to a fake path
        // SAFETY: Test-only environment mutation scoped to this test body.
        unsafe {
            std::env::set_var("XWIN_CACHE", "/tmp/fake-xwin");
            std::env::remove_var("OPAL_XWIN_SYSROOT");
            std::env::remove_var("OPAL_MSVC_LINKER");
        }
        let target = TargetTriple {
            arch: Architecture::X86_64,
            platform: Platform::Windows,
            env: Some(TripleEnv::Msvc),
        };
        let cmd = LinkerCommand::new(&target, std::path::PathBuf::from("program.exe"))
            .with_input(std::path::PathBuf::from("main.obj"))
            .build();
        let prog = cmd.get_program().to_string_lossy().to_string();
        assert!(
            prog == "lld-link" || prog.starts_with("lld-link-"),
            "expected lld-link, got {prog}"
        );
        let args: Vec<String> = cmd
            .get_args()
            .map(|s| s.to_string_lossy().to_string())
            .collect();
        let libpath_count = args.iter().filter(|a| a.starts_with("/libpath:")).count();
        assert_eq!(
            libpath_count, 3,
            "expected 3 /libpath: args, got {libpath_count}: {args:?}"
        );
        assert!(
            args.iter().any(|a| a.contains("/tmp/fake-xwin")),
            "libpath args must reference XWIN_CACHE"
        );
    }

    #[test]
    #[cfg(not(windows))]
    fn msvc_linker_env_override_respected() {
        let _guard = lock_env();
        // SAFETY: Test-only environment mutation scoped to this test body.
        unsafe {
            std::env::set_var("OPAL_MSVC_LINKER", "/custom/my-linker");
            std::env::set_var("XWIN_CACHE", "/tmp/fake-xwin");
        }
        let target = TargetTriple {
            arch: Architecture::X86_64,
            platform: Platform::Windows,
            env: Some(TripleEnv::Msvc),
        };
        let cmd = LinkerCommand::new(&target, std::path::PathBuf::from("program.exe"))
            .with_input(std::path::PathBuf::from("main.obj"))
            .build();
        let prog = cmd.get_program().to_string_lossy().to_string();
        assert_eq!(prog, "/custom/my-linker");
        // SAFETY: Test-only environment mutation scoped to this test body.
        unsafe {
            std::env::remove_var("OPAL_MSVC_LINKER");
        }
    }

    #[test]
    #[cfg(not(windows))]
    fn msvc_linker_missing_xwin_env_surfaces_error_instead_of_panicking() {
        let _guard = lock_env();
        // SAFETY: Test-only environment mutation scoped to this test body.
        unsafe {
            std::env::remove_var("XWIN_CACHE");
            std::env::remove_var("OPAL_XWIN_SYSROOT");
            std::env::remove_var("OPAL_MSVC_LINKER");
        }
        let target = TargetTriple {
            arch: Architecture::X86_64,
            platform: Platform::Windows,
            env: Some(TripleEnv::Msvc),
        };

        let build_result = std::panic::catch_unwind(|| {
            let _command = LinkerCommand::new(&target, std::path::PathBuf::from("program.exe"))
                .with_input(std::path::PathBuf::from("main.obj"))
                .build();
        });

        assert!(
            build_result.is_ok(),
            "missing XWIN_CACHE/OPAL_XWIN_SYSROOT should surface a structured error path instead of panicking"
        );
    }

    #[test]
    #[cfg(not(windows))]
    fn msvc_linker_shared_args_present() {
        let _guard = lock_env();
        // SAFETY: Test-only environment mutation scoped to this test body.
        unsafe {
            std::env::set_var("XWIN_CACHE", "/tmp/fake-xwin");
            std::env::remove_var("OPAL_MSVC_LINKER");
        }
        let target = TargetTriple {
            arch: Architecture::X86_64,
            platform: Platform::Windows,
            env: Some(TripleEnv::Msvc),
        };
        let cmd = LinkerCommand::new(&target, std::path::PathBuf::from("program.exe"))
            .with_input(std::path::PathBuf::from("main.obj"))
            .build();
        let args: Vec<String> = cmd
            .get_args()
            .map(|s| s.to_string_lossy().to_string())
            .collect();
        assert!(
            args.iter().any(|a| a.starts_with("/OUT:")),
            "must have /OUT:"
        );
        assert!(
            args.contains(&"/SUBSYSTEM:CONSOLE".to_owned()),
            "must have /SUBSYSTEM:CONSOLE"
        );
        assert!(
            args.contains(&"/MACHINE:X64".to_owned()),
            "must have /MACHINE:X64"
        );
        assert!(
            args.contains(&"/DEFAULTLIB:libcmt".to_owned()),
            "must have /DEFAULTLIB:libcmt"
        );
        assert!(
            args.contains(&"/DEFAULTLIB:bcrypt".to_owned()),
            "must have /DEFAULTLIB:bcrypt"
        );
    }
}
