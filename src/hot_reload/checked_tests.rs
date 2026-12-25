//! Exercise the compiler, real image loader and admission rollback together.
use super::checked::AsyncProjectHost;
use crate::compiler::CompileError;
use std::fs;

#[test]
fn checked_reload_rechecks_callers_before_replacing_the_active_image() {
    if std::env::var_os("OPAL_CHECK_RELOAD_CHILD").is_some() {
        exercise_generations();
        return;
    }
    let mut command = std::process::Command::new(std::env::current_exe().expect("test executable"));
    command.args(["--exact", "hot_reload::checked_tests::checked_reload_rechecks_callers_before_replacing_the_active_image", "--nocapture"]).env("OPAL_CHECK_RELOAD_CHILD", "1");
    let output = crate::bounded_proc::run_command(
        &mut command,
        crate::compiler::CompileRunPolicy::bounded_for_test_harness().link,
        "checked generation execution",
    )
    .expect("generation worker");
    let stdout = String::from_utf8_lossy(&output.stdout).replace("\r\n", "\n");
    if std::env::var_os("OPAL_TEST_HTTP_RELOAD_PORT").is_some() {
        assert!(stdout.contains("TimeoutError\nTimeoutError\n"), "{stdout}");
    }
    assert!(
        stdout.contains(concat!(
            "[9]\n[9]\n[10]\n[10]\nhost shutdown\nexpired\n",
            "ProcessControlUnavailableError.UnsupportedHost\n",
            "ProcessControlUnavailableError.UnsupportedHost\n"
        )),
        "old and new provider results: {stdout}"
    );
}

#[test]
fn checked_reload_admits_every_unit_spelling() {
    let project = tempfile::tempdir().expect("project");
    let src = project.path().join("src");
    fs::create_dir_all(&src).expect("source directory");
    for annotation in ["", ": unit"] {
        let source = format!(
            "##\n  Description: Complete without a value in the checked image.\n##\nentry main = async f(){annotation} =>\n    return void\n"
        );
        fs::write(src.join("main.op"), source).expect("unit entry");
        // SAFETY: Trusted compiler and local fixture, no external state.
        let mut host = unsafe { AsyncProjectHost::load(project.path()) }.expect("unit entry");
        assert_eq!(host.run(), 0_i32);
    }
}

#[test]
fn checked_reload_rejects_uninterruptible_output_with_unchanged_signature() {
    check_callback_activation("render", "");
    check_callback_activation(
        "pair.second",
        "let pair = new Pair:\n        second: render\n        first: 'tag'\n    ",
    );
    let project = tempfile::tempdir().expect("project");
    let src = project.path().join("src");
    fs::create_dir_all(&src).expect("source directory");
    fs::write(
        src.join("main.op"),
        "import timeout from standard.async
import deliver from ./output
##
  Description: Constrain the imported operation, not its construction.
##
entry main = async f(): void =>
    guard await timeout(deliver(), 100) else _error =>
        return void
    return void
",
    )
    .expect("entry");
    let provider = "import type StdoutWriteErrors from standard.errors
##
  Description: Deliver an update.
##
public deliver = async f(): void errors StdoutWriteErrors =>
    return void
";
    let output = src.join("output.op");
    fs::write(&output, provider).expect("initial provider");
    // SAFETY: Only the trusted local no-op generation is executed.
    let mut host = unsafe { AsyncProjectHost::load(project.path()) }.expect("initial image");
    let original = host.mapping();
    let replacement = format!(
        "import print_text_async from standard.async\n{}",
        provider.replace(
            "return void",
            "propagate await print_text_async('update')\n    return void"
        )
    );
    fs::write(output, replacement).expect("same signature, different cancellation contract");
    // SAFETY: Trusted source; rejection must precede loading the new image.
    let error = unsafe { host.reload(project.path()) }.expect_err("uninterruptible provider");
    let message = format!("{error:?}");
    assert!(
        message.contains("deadline reaches uninterruptible native work")
            && message.contains("deliver -> print_text_async"),
        "{message}"
    );
    assert_eq!(host.mapping(), original);
    assert_eq!(host.run(), 0_i32);
}

/// A provider can become blocking without changing the callback ABI. The
/// consumer transfers the callback before activating its cold operation.
fn check_callback_activation(callback: &str, setup: &str) {
    let project = tempfile::tempdir().expect("project");
    let src = project.path().join("src");
    fs::create_dir_all(&src).expect("source directory");
    fs::write(
        src.join("main.op"),
        format!(
            "import render from ./output
let invoke = async f(callback: f(string): void): void =>
    callback('value')
    return void
##
  Description: Admit the original callback through a moved operation.
##
entry main = async f(): void =>
    {setup}let work = invoke({callback})
    let running = start work
    await running
    return void
"
        ),
    )
    .expect("entry");
    let output = src.join("output.op");
    let provider = "##\n  Description: Accept an update from the scheduled caller.\n##\npublic render = f(text: string): void =>\n    return void\n";
    fs::write(&output, provider).expect("provider");
    // SAFETY: Compiler and no-op callback are trusted local fixtures.
    let mut host = unsafe { AsyncProjectHost::load(project.path()) }.expect("callback image");
    let original = host.mapping();
    fs::write(
        output,
        provider.replace("return void", "print(text)\n    return void"),
    )
    .expect("blocking callback");
    // SAFETY: Only the original image may execute; the candidate must fail admission.
    let error = unsafe { host.reload(project.path()) }.expect_err("blocking callback");
    let message = format!("{error:?}");
    assert!(
        message.contains("main -> invoke -> render -> print"),
        "{message}"
    );
    assert_eq!(host.mapping(), original);
    assert_eq!(host.run(), 0_i32);
}

fn exercise_generations() {
    let project = tempfile::tempdir().expect("project");
    let src = project.path().join("src");
    fs::create_dir_all(&src).expect("source directory");
    let main = "import lookup as read from ./lookup
import timeout, yield_now, print_async from standard.async
import type StdoutWriteErrors from standard.errors
let requests = ['requested']
let fetch = async f(): int64 =>
    await yield_now()
    let text = guard requests.at(0) into found else 'missing'
    return read(text)
##
  Description: Drive a scheduled dependency with a deadline.
##
entry main = async f(): void errors StdoutWriteErrors =>
    guard await timeout(fetch(), 5000) into reply else _error =>
        return void
    propagate await print_async('[{reply}]')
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
        replacement
            .join(format!("program{}", std::env::consts::DLL_SUFFIX))
            .is_file(),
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
    fs::write(&entry, "##\n  Description: Managed results cannot cross this entry ABI.\n##\nentry main = async f(): string[] =>\n    return ['owned']\n").expect("managed entry");
    // SAFETY: Trusted fixture; an unsupported result must fail before invocation.
    let managed = unsafe { host.reload(project.path()) }.expect_err("managed entry");
    assert!(managed.to_string().contains("void"), "{managed:?}");
    assert_eq!(
        host.mapping(),
        replacement,
        "managed result rejected before swap"
    );
    drop(host);
    assert!(!replacement.exists(), "final generation retired");
    let shutdown =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("test-projects/async-shutdown");
    // SAFETY: The fixture uses only a deadline and a bounded output operation.
    let mut listener = unsafe { AsyncProjectHost::load(&shutdown) }.expect("shutdown image");
    let stop = core::sync::atomic::AtomicBool::new(true);
    assert_eq!(listener.run_with_shutdown(&stop), 0_i32);
    assert_eq!(listener.run(), 0_i32);
    check_process_control(&mut listener);
    if let Ok(port) = std::env::var("OPAL_TEST_HTTP_RELOAD_PORT") {
        let port = port.parse::<u16>().expect("private test server port");
        check_http_shutdown(&mut listener, port);
    }
}

/// The separate loopback gate holds the listener and checks both disconnects.
fn check_http_shutdown(host: &mut AsyncProjectHost, port: u16) {
    let project = tempfile::tempdir().expect("HTTP project");
    let src = project.path().join("src");
    fs::create_dir_all(&src).expect("HTTP sources");
    let source = include_str!("../../test-projects/async-http-reload/src/main.op")
        .replace(":0/parked", &format!(":{port}/parked"));
    fs::write(src.join("main.op"), source).expect("HTTP entry");
    // Load serially but run two independent image-local executors together.
    // The host, rather than either image, must serialize backend transitions.
    // SAFETY: Trusted loopback fixture using the runtime's joined HTTP workers.
    unsafe { host.reload(project.path()) }.expect("HTTP generation");
    let (ready, start) = std::sync::mpsc::sync_channel(0);
    std::thread::scope(|scope| {
        let path = project.path();
        scope.spawn(move || {
            // SAFETY: Same trusted sources, independently compiled and owned here.
            let mut other = unsafe { AsyncProjectHost::load(path) }.expect("second host");
            ready.send(()).expect("start together");
            assert_eq!(other.run(), 0_i32);
        });
        start.recv().expect("second image ready");
        assert_eq!(host.run(), 0_i32);
    });
}

/// Replacing a checked image must leave both job-control dispositions alone.
fn check_process_control(host: &mut AsyncProjectHost) {
    let project =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("test-projects/async-reload-control");
    #[cfg(unix)]
    let before = job_handlers();
    for _ in 0_u8..2 {
        // SAFETY: This local project only tries to acquire a lexical source
        // and writes the outcome. The isolated child owns its process state.
        unsafe { host.reload(&project) }.expect("process control image");
        assert_eq!(host.run(), 0_i32);
        #[cfg(unix)]
        assert_eq!(job_handlers(), before);
    }
}

/// Query without changing either handler in the child process.
#[cfg(unix)]
fn job_handlers() -> [libc::sighandler_t; 2] {
    [libc::SIGTSTP, libc::SIGCONT].map(|signal| {
        let mut action = core::mem::MaybeUninit::<libc::sigaction>::uninit();
        // SAFETY: A null input performs a query; the output is initialized on success.
        unsafe {
            assert_eq!(
                libc::sigaction(signal, core::ptr::null(), action.as_mut_ptr()),
                0_i32
            );
            action.assume_init().sa_sigaction
        }
    })
}
