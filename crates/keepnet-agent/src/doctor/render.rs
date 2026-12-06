//! The text report.

use super::{Report, Status};
use std::fmt::Write;

/// One line per check (`[ ok ] Title  detail`), indented `Fix:` lines under
/// the ones that have a fix, and a summary. ANSI colors only when `color`.
pub fn render_text(report: &Report, color: bool) -> String {
    let width = report
        .checks
        .iter()
        .map(|c| c.title.chars().count())
        .max()
        .unwrap_or(0);
    let paint = |code: &str, text: &str| {
        if color {
            format!("\x1b[{code}m{text}\x1b[0m")
        } else {
            text.to_string()
        }
    };
    let mut out = String::new();
    for c in &report.checks {
        let tag = match c.status {
            Status::Ok => paint("32", "[ ok ]"),
            Status::Warn => paint("33", "[warn]"),
            Status::Fail => paint("1;31", "[FAIL]"),
            Status::Skip => paint("2", "[skip]"),
        };
        let title = format!("{:<width$}", c.title);
        let detail = if c.status == Status::Skip {
            paint("2", &c.detail)
        } else {
            c.detail.clone()
        };
        let _ = writeln!(out, "{tag} {title}  {detail}");
        if let Some(fix) = &c.fix {
            let mut lines = fix.lines();
            if let Some(first) = lines.next() {
                let _ = writeln!(out, "       {} {first}", paint("1", "Fix:"));
            }
            for line in lines {
                let _ = writeln!(out, "            {line}");
            }
        }
    }
    let failed = report
        .checks
        .iter()
        .filter(|c| c.status == Status::Fail)
        .count();
    let warned = report
        .checks
        .iter()
        .filter(|c| c.status == Status::Warn)
        .count();
    out.push('\n');
    let problems = failed + warned;
    if problems == 0 {
        let _ = writeln!(out, "{}", paint("32", "Everything looks good"));
    } else {
        let plural = if problems == 1 { "" } else { "s" };
        let detail = match (failed, warned) {
            (f, 0) => format!("{f} failed"),
            (0, w) => format!("{w} to look at"),
            (f, w) => format!("{f} failed, {w} to look at"),
        };
        let line = format!("{problems} problem{plural} found ({detail})");
        let _ = writeln!(
            out,
            "{}",
            paint(if failed > 0 { "1;31" } else { "33" }, &line)
        );
    }
    out
}
