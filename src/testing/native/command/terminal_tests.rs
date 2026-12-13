//! Exercise the real native scheduler with an in-memory terminal sink.
#![cfg(target_os = "linux")]
use super::execute_with_terminal;

#[test]
fn terminal_counts_cases_not_retries_and_labels_the_original_source() {
    let mut frames = Vec::new();
    let output = execute_with_terminal(
        &[
            "--root".into(),
            "test-projects/native-testing-matchers".into(),
            "--filter".into(),
            "evaluate both operands".into(),
            "--retries".into(),
            "1".into(),
        ],
        Some(&mut frames),
    )
    .expect("native run");
    let frames = String::from_utf8(frames).expect("progress");
    assert!(frames.contains("0/1") && frames.contains('━'));
    assert_eq!(frames.matches("1/1").count(), 1);
    assert!(!frames.contains("2/1"));
    assert!(frames.ends_with("1/1\n"), "leave the completed bar visible");
    assert_eq!(output.exit_code, 1_i32);
    for part in [
        "\x1b[",
        "FAIL",
        "1 failed",
        "attempt 2 · test body",
        "tests/capture.test.op",
        "expect observe_actual()",
        "observed expected 42",
    ] {
        assert!(
            output.text.contains(part),
            "missing {part}: {}",
            output.text
        );
    }
}

#[test]
fn terminal_groups_passes_and_keeps_machine_output_clean() {
    let mut frames = Vec::new();
    let mut args = vec!["--root".into(), "test-projects/native-testing-basic".into()];
    let output = execute_with_terminal(&args, Some(&mut frames)).expect("native run");
    assert_eq!(output.text.matches("tests/addition.test.op").count(), 1);
    assert!(output.text.contains("3 passed") && output.text.contains("Duration"));
    assert!(!output.text.contains("callback"));
    assert!(String::from_utf8_lossy(&frames).ends_with("3/3\n"));
    frames.clear();
    args.extend(["--reporter".into(), "json".into()]);
    let json = execute_with_terminal(&args, Some(&mut frames)).expect("json run");
    assert!(frames.is_empty());
    assert!(!json.text.contains('\x1b'));
    assert!(serde_json::from_str::<serde_json::Value>(&json.text).is_ok());
}
