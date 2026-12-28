//! End-to-end assertions for the pure Opalescent HTTP replay fixtures.
use super::command::execute;
use std::path::Path;

#[test]
fn scripted_http_verifies_and_resets_on_retry() {
    // The existing World retry checks still live in the Linux-only command suite.
    #[cfg(target_os = "linux")]
    super::command_tests::actual_retries_reinitialize_worlds_and_preserve_setup_failures();
    scripted_http_gets_run_on_the_virtual_scheduler();
    scripted_http_failures_and_unscripted_teardown();
    // The Windows worker does not link script_connect.
    #[cfg(not(windows))]
    mixed_transport_failures_survive_retries();
}

/// Run the Opalescent sources in a disposable project, including negative cases.
fn scripted_http_fixture(source: &str, retries: &str) -> (i32, serde_json::Value) {
    let root = tempfile::tempdir().expect("scripted HTTP project");
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("test-projects/async-http-script");
    let source = fixtures.join(source);
    let name = source.file_name().expect("scripted fixture filename");
    let tests = root.path().join("tests");
    std::fs::create_dir_all(&tests).expect("test directory");
    std::fs::copy(&source, tests.join(name)).expect("scripted HTTP cases");
    let output = execute(&[
        "--root".to_owned(),
        root.path().display().to_string(),
        "--retries".to_owned(),
        retries.to_owned(),
        "--reporter".to_owned(),
        "json".to_owned(),
    ])
    .expect("scripted HTTP command");
    let report = serde_json::from_str(&output.text).expect("scripted HTTP report");
    (output.exit_code, report)
}

/// Successful fixtures exercise cancellation before and after dispatch.
fn scripted_http_gets_run_on_the_virtual_scheduler() {
    let (status, report) = scripted_http_fixture("tests/get.test.op", "0");
    assert_eq!(status, 0_i32, "{report}");
    assert_eq!(report["totals"]["passed"], 7_u64);
}

/// The portable negative suite also proves the non-scripted World lifetime.
fn scripted_http_failures_and_unscripted_teardown() {
    let (status, report) = scripted_http_fixture("negative/get.test.op", "1");
    assert_eq!(status, 2_i32, "{report}");
    let all_cases = report["cases"].as_array().expect("verification cases");
    let (unscripted, negative_cases) = all_cases.split_last().expect("unscripted World control");
    assert_eq!(unscripted["execution"]["outcome"], "passed", "{unscripted}");
    let (setup_case, cases) = negative_cases.split_last().expect("failed setup case");
    let messages = [
        "unexpected HTTP request without a script",
        "unexpected HTTP request without a script",
        "unexpected HTTP stream; replay only supports deliberate denial",
        "unexpected scripted HTTP request; payload differs",
        "unexpected scripted HTTP request; method or URI differs",
        "unexpected scripted HTTP request; method or URI differs",
        "extra scripted HTTP request",
        "HTTP script configured after request construction",
        "invalid scripted HTTP expectation",
        "unmet scripted HTTP expectation",
    ];
    assert_eq!(cases.len(), messages.len(), "{report}");
    for (case, message) in cases.iter().zip(messages) {
        for attempt in retries(case) {
            assert_eq!(attempt["outcome"], "infrastructure_failed", "{case}");
            assert_eq!(attempt["infrastructure_message"], message, "{case}");
            if message == "unmet scripted HTTP expectation" {
                let cleanup = &attempt["callbacks"][2];
                assert_eq!(cleanup["phase"], 6_u64, "{case}");
                assert_eq!(cleanup["outcome"], "passed", "{case}");
            }
        }
    }
    assert_setup_retries(setup_case, &["unmet scripted HTTP expectation"]);
}

/// Check both reports only on hosts whose workers contain both scripting transports.
#[cfg(not(windows))]
fn mixed_transport_failures_survive_retries() {
    let (status, report) = scripted_http_fixture("negative/mixed.test.op", "1");
    assert_eq!(status, 2_i32, "{report}");
    let cases = report["cases"]
        .as_array()
        .expect("mixed verification cases");
    assert_eq!(cases.len(), 2, "{report}");
    for attempt in retries(&cases[0]) {
        assert_eq!(attempt["outcome"], "infrastructure_failed", "{attempt}");
        assert_eq!(
            attempt["infrastructure_message"],
            "unmet scripted HTTP expectation; unmet scripted TCP request",
            "{attempt}"
        );
    }
    assert_setup_retries(
        &cases[1],
        &[
            "unmet scripted HTTP expectation",
            "unmet scripted TCP request",
        ],
    );
}

/// Setup retains its original diagnostic and each script failure on every retry.
fn assert_setup_retries(setup_case: &serde_json::Value, expected_secondary: &[&str]) {
    for attempt in retries(setup_case) {
        assert_eq!(attempt["outcome"], "world_setup_failed", "{attempt}");
        let result = &attempt["result"];
        assert_eq!(result["body_started"], false);
        let failures = result["failures"].as_array().expect("retained diagnostics");
        let (original, secondary) = failures.split_first().expect("primary setup diagnostic");
        let original_message = original["message"].as_str().expect("setup message");
        assert!(
            original_message.contains("original setup diagnostic"),
            "{attempt}"
        );
        assert_eq!(result["primary_failure_id"], original["id"]);
        assert_eq!(secondary.len(), expected_secondary.len(), "{attempt}");
        for (failure, message) in secondary.iter().zip(expected_secondary) {
            assert_eq!(failure["message"], *message, "{attempt}");
            assert_eq!(failure["primary_failure_id"], original["id"]);
        }
    }
}

/// Check each case in both fresh processes.
fn retries(case: &serde_json::Value) -> &[serde_json::Value] {
    let attempts = case["execution"]["attempts"].as_array().expect("attempts");
    assert_eq!(attempts.len(), 2, "{case}");
    assert_ne!(attempts[0]["process_id"], attempts[1]["process_id"]);
    attempts
}
