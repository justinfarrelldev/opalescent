//! Transient CLI output. A closed terminal must not interrupt worker cleanup.
use miette::{GraphicalReportHandler, GraphicalTheme};
use std::io::Write;

/// Announce the selection before compilation, without claiming cases have started.
pub(super) fn header(writer: &mut dyn Write, total: usize) {
    let styles = GraphicalTheme::unicode().styles;
    let noun = if total == 1 { "test" } else { "tests" };
    drop(writeln!(
        writer,
        "\n  {}  Opalescent  {}",
        styles.advice.bold().style("RUN"),
        styles.linum.style(format!("· {total} {noun}"))
    ));
}

/// Keep the transient line within the terminal, falling back to just the counter.
pub(super) fn draw(writer: &mut dyn Write, done: usize, total: usize) {
    let width = terminal_size::terminal_size().map_or(80, |(width, _)| usize::from(width.0));
    let counter = format!("{done}/{total}");
    let cells = width
        .saturating_sub(counter.len())
        .saturating_sub(5)
        .min(32);
    let filled = done
        .saturating_mul(cells)
        .checked_div(total)
        .unwrap_or_default();
    let styles = GraphicalTheme::unicode().styles;
    let bar = if cells >= 4 {
        format!(
            "  {}{}  ",
            styles.advice.style("━".repeat(filled)),
            styles.linum.style("─".repeat(cells.saturating_sub(filled)))
        )
    } else {
        String::new()
    };
    drop(write!(writer, "\r\x1b[2K{bar}{counter}"));
    drop(writer.flush());
}

/// Use the same graphical handler as compiler diagnostics for pre-run errors.
pub(super) fn error(error: &super::NativeCommandError) -> String {
    let mut rendered = String::new();
    let diagnostic = miette::MietteDiagnostic::new(error.to_string());
    if GraphicalReportHandler::new_themed(GraphicalTheme::unicode())
        .render_report(&mut rendered, &diagnostic)
        .is_err()
    {
        return format!("error: {error}");
    }
    rendered
}
