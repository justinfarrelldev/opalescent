//! Exercise the compiler, real image loader and admission rollback together.
use super::checked::AsyncProjectHost;
use crate::compiler::CompileError;
use std::fs;

#[test]
fn checked_reload_rechecks_callers_before_replacing_the_active_image() {
    let project = tempfile::tempdir().expect("project");
    let src = project.path().join("src");
    fs::create_dir_all(&src).expect("source directory");
    let main = "import lookup as read from ./lookup
import timeout, yield_now from standard.async
let fetch = async f(): int64 =>
    await yield_now()
    return read('requested')
##
  Description: Drive a scheduled dependency with a deadline.
##
entry main = async f(): void =>
    guard await timeout(fetch(), 5000) into _reply else _error =>
        return void
    return void
";
    let provider = "##\n  Description: Read the current value.\n##\npublic lookup = f(text: string): int64 =>\n    return text.length\n";
    let entry = src.join("main.op");
    let dependency = src.join("lookup.op");
    fs::write(&entry, main).expect("entry");
    fs::write(&dependency, provider).expect("initial provider");
    // SAFETY: The project and host compiler are trusted; these test entries
    // run synchronously to quiescence and share no storage with the host.
    let mut host = unsafe { AsyncProjectHost::load(project.path()) }.expect("load checked image");
    let original = host.mapping();
    assert_eq!(host.run(), 0_i32, "initial image");
    // This provider remains valid in isolation. Only rechecking the importing
    // scheduler path can reject it.
    let blocking = provider.replace("return text.length", "print(text)\n    return text.length");
    fs::write(&dependency, blocking).expect("replace body without changing ABI");
    // SAFETY: Trusted source as above. The compiler must reject before loading.
    let error = unsafe { host.reload(project.path()) }.expect_err("blocking replacement");
    assert!(
        matches!(error, CompileError::Report { .. })
            && format!("{error:?}").contains("print_async"),
        "{error:?}"
    );
    assert_eq!(host.mapping(), original, "old mapping still active");
    assert_eq!(host.run(), 0_i32, "failed reload preserved the old entry");
    fs::write(
        &dependency,
        provider.replace("return text.length", "return text.length + 1"),
    )
    .expect("compatible replacement");
    // SAFETY: Same trusted application with a changed scalar result.
    unsafe { host.reload(project.path()) }.expect("install rechecked generation");
    // The candidate was loaded while the old mapping was still live.
    let replacement = host.mapping();
    assert_ne!(replacement, original, "changed provider installed");
    assert!(!original.exists(), "old generation retired");
    assert!(
        replacement.join("program.so").is_file(),
        "new image remains available for module pins"
    );
    assert_eq!(host.run(), 0_i32, "new entry");
    fs::write(&entry, "##\n  Description: This entry is not scheduler-checked.\n##\nentry main = f(): void =>\n    return void\n").expect("synchronous replacement");
    // SAFETY: Trusted test project; a compatible C wrapper alone is insufficient.
    let rejected = unsafe { host.reload(project.path()) }.expect_err("synchronous replacement");
    assert!(rejected.to_string().contains("async entry"), "{rejected}");
    assert_eq!(host.mapping(), replacement, "rollback after ABI rejection");
    assert_eq!(
        host.run(),
        0_i32,
        "entry ABI rejection preserved the current generation"
    );
    drop(host);
    assert!(!replacement.exists(), "final generation retired");
}
