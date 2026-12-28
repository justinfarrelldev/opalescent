//! End-to-end assertions for the pure Opalescent HTTP replay fixtures.
use super::{Path, execute};

/// Run the Opalescent sources in a disposable project, including negative cases.
fn scripted_http_fixture(source: &str, retries: &str) -> (i32, serde_json::Value) {
    let root = tempfile::tempdir().expect("scripted HTTP project");
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("test-projects/async-http-script");
    std::fs::create_dir_all(root.path().join("tests")).expect("test directory");
    std::fs::copy(fixtures.join(source), root.path().join("tests/get.test.op"))
        .expect("scripted HTTP cases");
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
pub(super) fn scripted_http_gets_run_on_the_virtual_scheduler() {
    let (status, report) = scripted_http_fixture("tests/get.test.op", "0");
    assert_eq!(status, 0_i32, "{report}");
    assert_eq!(report["totals"]["passed"], 5_u64);
}

/// All verification failures survive caught errors and reset on retry.
pub(super) fn scripted_http_verification_survives_caught_errors_and_resets_on_retry() {
    let (status, report) = scripted_http_fixture("negative/get.test.op", "1");
    assert_eq!(status, 2_i32, "{report}");
    let all_cases = report["cases"].as_array().expect("verification cases");
    let (unscripted, negative_cases) = all_cases.split_last().expect("unscripted World control");
    assert_eq!(unscripted["execution"]["outcome"], "passed", "{unscripted}");
    let (setup_case, cases) = negative_cases.split_last().expect("failed setup case");
    let messages = [
        "unexpected scripted HTTP request; expected the next exact buffered GET URI",
        "unexpected scripted HTTP request; expected the next exact buffered GET URI",
        "extra scripted HTTP request",
        "HTTP script configured after request construction",
        "invalid scripted HTTP expectation",
        "unmet scripted HTTP expectation",
        "unmet scripted HTTP expectation; unmet scripted TCP request",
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
    for attempt in retries(setup_case) {
        assert_eq!(attempt["outcome"], "world_setup_failed", "{attempt}");
        let result = &attempt["result"];
        assert_eq!(result["body_started"], false);
        let failures = result["failures"].as_array().expect("retained diagnostics");
        assert_eq!(failures.len(), 3, "{attempt}");
        let [original, http, tcp] = [&failures[0], &failures[1], &failures[2]];
        let original_message = original["message"].as_str().expect("setup message");
        assert!(
            original_message.contains("original setup diagnostic"),
            "{attempt}"
        );
        assert_eq!(result["primary_failure_id"], original["id"]);
        assert_eq!(http["message"], "unmet scripted HTTP expectation");
        assert_eq!(tcp["message"], "unmet scripted TCP request");
        for secondary in [http, tcp] {
            assert_eq!(secondary["primary_failure_id"], original["id"]);
        }
    }
}

/// Both diagnostics must be checked in each fresh process.
fn retries(case: &serde_json::Value) -> &[serde_json::Value] {
    let attempts = case["execution"]["attempts"].as_array().expect("attempts");
    assert_eq!(attempts.len(), 2, "{case}");
    assert_ne!(attempts[0]["process_id"], attempts[1]["process_id"]);
    attempts
}
