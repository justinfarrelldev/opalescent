//! Compact interactive report, derived from the same ordered records as JSON.
use super::{CaseOutcome, Report};
use crate::testing::native::{
    project::NativeTestProject,
    scheduler::{AttemptExecution, WorkerFailure},
};
use core::fmt::{self, Write};
use miette::{GraphicalTheme, LabeledSpan, MietteDiagnostic};
use std::time::Duration;

/// Keep worker strings from injecting terminal commands.
fn safe(text: &str) -> String {
    text.replace(char::is_control, "�")
}

/// Group by module and scenario, keeping slow cases and retries visible.
pub(super) fn render(
    report: &Report,
    project: &NativeTestProject,
    duration: Duration,
) -> Result<String, fmt::Error> {
    let theme = GraphicalTheme::unicode();
    let styles = &theme.styles;
    let mut output = String::new();
    let mut diagnostics = String::new();
    let mut previous = None;
    for case in report.cases.iter().filter(|case| case.selected) {
        let Some(ref execution) = case.execution else {
            continue;
        };
        let id = &case.identity;
        if previous.is_none_or(|last: &super::CaseIdentity| last.module != id.module) {
            writeln!(
                output,
                "\n  {}",
                styles.advice.bold().style(safe(&id.module))
            )?;
            previous = None;
        }
        if !id.scenarios.is_empty() && previous.is_none_or(|last| last.scenarios != id.scenarios) {
            writeln!(output, "    {}", safe(&id.scenarios.join(" › ")))?;
        }
        previous = Some(id);
        let mark = match execution.outcome {
            CaseOutcome::Passed => styles.advice.green().bold().style("✓"),
            CaseOutcome::FlakyPassed => styles.warning.bold().style("⚠ FLAKY"),
            _ => styles.error.bold().style("× FAIL"),
        };
        let mut name = safe(&id.test);
        if let Some(ref example) = id.example {
            write!(name, " › {}", safe(example))?;
        }
        let elapsed = execution.attempts.iter().fold(0_u64, |sum, attempt| {
            sum.saturating_add(attempt.duration_ms)
        });
        writeln!(
            output,
            "      {mark} {name}  {}",
            styles.linum.style(format!("{elapsed}ms"))
        )?;
        for attempt in &execution.attempts {
            if !attempt.outcome.is_success() {
                writeln!(
                    diagnostics,
                    "\n  {}  {}",
                    styles
                        .error
                        .bold()
                        .style(attempt.outcome.label().replace('_', " ")),
                    safe(&case.display)
                )?;
                attempt_details(&mut diagnostics, project, attempt)?;
            }
            for attachment in &attempt.attachments {
                writeln!(
                    output,
                    "        {} {}: {}",
                    styles.advice.style(format!("attempt {}", attempt.attempt)),
                    attachment.name.escape_debug(),
                    attachment.text.escape_debug()
                )?;
            }
        }
    }
    write!(
        output,
        "{diagnostics}\n     Tests  {}\n  Duration  {}ms\n",
        summary(&report.totals, &theme),
        duration.as_millis()
    )?;
    Ok(output)
}

/// Show only relevant counts, with failures first and excluded cases last.
fn summary(totals: &super::Totals, theme: &GraphicalTheme) -> String {
    let styles = &theme.styles;
    let mut counts = Vec::new();
    for (count, label, style) in [
        (totals.failed, "failed", styles.error),
        (totals.flaky, "flaky", styles.warning),
        (totals.passed, "passed", styles.advice.green()),
    ] {
        if count > 0 {
            counts.push(style.bold().style(format!("{count} {label}")).to_string());
        }
    }
    if counts.is_empty() {
        counts.push("No tests matched".to_owned());
    }
    if totals.skipped > 0 {
        counts.push(
            styles
                .linum
                .style(format!("{} skipped", totals.skipped))
                .to_string(),
        );
    }
    counts.join(" · ")
}

/// Display names for the versioned `OpalTestPhase` values in `opal_testing_runtime.h`.
fn phase_name(phase: u32) -> String {
    match phase {
        1 => "example",
        2 => "World setup",
        3 => "before hook",
        4 => "test body",
        5 => "after hook",
        6 => "World cleanup",
        7 => "worker startup",
        _ => return format!("phase {phase}"),
    }
    .to_owned()
}

/// Preserve lifecycle context even for interrupted workers without a result.
fn attempt_details(
    output: &mut String,
    project: &NativeTestProject,
    attempt: &AttemptExecution,
) -> fmt::Result {
    if let Some(ref result) = attempt.result {
        for failure in &result.failures {
            let label = format!(
                "attempt {} · {}",
                attempt.attempt,
                phase_name(failure.phase)
            );
            if let Some(rendered) = source_diagnostic(project, failure, &label) {
                writeln!(output, "{}", rendered.trim_end())?;
            } else {
                writeln!(
                    output,
                    "    {label} {}:{}: {}",
                    safe(&failure.file),
                    failure.offset,
                    safe(&failure.message)
                )?;
            }
        }
    } else {
        write!(output, "    attempt {}", attempt.attempt)?;
        if let Some(phase) = attempt.last_phase {
            write!(output, " · last known phase: {}", phase_name(phase))?;
        }
        if let Some(ref message) = attempt.infrastructure_message {
            write!(output, ": {}", safe(message))?;
        }
        writeln!(output)?;
    }
    Ok(())
}

/// Only label validated byte ranges in the checked source snapshot, never read worker-supplied paths.
fn source_diagnostic(
    project: &NativeTestProject,
    failure: &WorkerFailure,
    label: &str,
) -> Option<String> {
    let module = project
        .modules
        .values()
        .find(|module| module.identity == failure.file)?;
    let start = usize::try_from(failure.offset).ok()?;
    let length = usize::try_from(failure.length).ok()?;
    module.source.get(start..start.checked_add(length)?)?;
    if module
        .source
        .contains(|c: char| c.is_control() && !matches!(c, '\n' | '\r' | '\t'))
    {
        return None;
    }
    let diagnostic = MietteDiagnostic::new(safe(&failure.message)).with_label(LabeledSpan::new(
        Some(label.to_owned()),
        start,
        length,
    ));
    Some(crate::errors::renderer::render_diagnostic(
        &safe(&module.identity),
        &module.source,
        &diagnostic,
    ))
}
