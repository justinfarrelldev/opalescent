//! Standalone C probes use separate translation units, not the embedded
//! amalgamation. Reuse just their object bytes within one test process. Each
//! probe still compiles its own harness and links and runs a fresh executable.
use crate::run_command_output_with_timeout;
use opalescent::compiler::integration::LinkBudget;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;
use std::time::Duration;
use tempfile::TempDir;

const FILESYSTEM: &[&str] = &["opal_string", "opal_rc", "opal_fs"];
const COUNTERS: &[&str] = &[
    "opal_runtime",
    "opal_error",
    "opal_io",
    "opal_print",
    "opal_rng",
    "opal_parse",
    "opal_string",
    "opal_bytes",
    "opal_rc",
    "opal_fs",
];

/// The flags, sources and cache slot form one profile. In particular, a
/// sanitized link must never receive uninstrumented runtime objects.
struct Profile {
    flags: &'static [&'static str],
    sources: &'static [&'static str],
    cache: Mutex<Option<Vec<Vec<u8>>>>,
}

static FS: Profile = Profile::new(FILESYSTEM, &[]);
static RC: Profile = Profile::new(COUNTERS, &["-DOPAL_ENABLE_INTERNAL_TESTING", "-no-pie"]);
static SANITIZED: Profile = Profile::new(
    COUNTERS,
    &[
        "-fsanitize=address,leak",
        "-fno-omit-frame-pointer",
        "-DOPAL_ENABLE_INTERNAL_TESTING",
        "-no-pie",
    ],
);

impl Profile {
    const fn new(sources: &'static [&'static str], flags: &'static [&'static str]) -> Self {
        Self {
            flags,
            sources,
            cache: Mutex::new(None),
        }
    }

    fn configure(&self, command: &mut Command) {
        command
            .arg("-std=gnu11")
            .args(self.flags)
            .arg("-I")
            .arg(env!("CARGO_MANIFEST_DIR"));
    }

    /// Only publish a complete set after every translation unit compiled and
    /// was read successfully. On errors the next test retries from source.
    fn prepare(&self, timeout: Duration) -> Result<Objects, String> {
        let budget = LinkBudget::start(timeout);
        let directory = tempfile::tempdir().map_err(|e| format!("C runtime workspace: {e}"))?;
        let paths: Vec<_> = self
            .sources
            .iter()
            .map(|name| directory.path().join(format!("{name}.o")))
            .collect();
        let mut cache = budget.lock(&self.cache)?;
        if let Some(bytes) = cache.as_ref() {
            for (path, data) in paths.iter().zip(bytes) {
                std::fs::write(path, data)
                    .map_err(|e| format!("writing {}: {e}", path.display()))?;
            }
        } else {
            self.compile(directory.path(), budget)?;
            let bytes = paths
                .iter()
                .map(|path| {
                    std::fs::read(path).map_err(|e| format!("reading {}: {e}", path.display()))
                })
                .collect::<Result<_, _>>()?;
            *cache = Some(bytes);
        }
        drop(cache);
        Ok(Objects {
            budget,
            _directory: directory,
            paths,
        })
    }

    fn compile(&self, dir: &Path, budget: LinkBudget) -> Result<(), String> {
        let mut cc = Command::new("cc");
        self.configure(&mut cc);
        let runtime = Path::new(env!("CARGO_MANIFEST_DIR")).join("runtime");
        cc.current_dir(dir).arg("-c").args(
            self.sources
                .iter()
                .map(|name| runtime.join(format!("{name}.c"))),
        );
        let output = run_command_output_with_timeout(
            &mut cc,
            budget.remaining()?,
            "compile C probe runtime",
        )?;
        if !output.status.success() {
            return Err(format!("{cc:?} failed: {output:?}"));
        }
        Ok(())
    }
}

/// Retain the private copies until the linker has consumed them.
#[must_use = "keep the runtime workspace alive until the link completes"]
pub(super) struct Objects {
    pub(super) budget: LinkBudget,
    _directory: TempDir,
    paths: Vec<PathBuf>,
}

fn add(profile: &Profile, cc: &mut Command, timeout: Duration) -> Result<Objects, String> {
    let objects = profile.prepare(timeout)?;
    profile.configure(cc);
    cc.args(&objects.paths);
    Ok(objects)
}

pub(super) fn filesystem(cc: &mut Command) -> Result<Objects, String> {
    add(&FS, cc, Duration::from_secs(10))
}

pub(super) fn counters(cc: &mut Command, timeout: Duration) -> Result<Objects, String> {
    add(&RC, cc, timeout)
}

pub(super) fn sanitized(cc: &mut Command, timeout: Duration) -> Result<Objects, String> {
    add(&SANITIZED, cc, timeout)
}
