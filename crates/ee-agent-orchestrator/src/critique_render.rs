//! Deterministic user-surface rendering for verified critique reports.
//!
//! Findings are rendered once, in full, so the same evidence appears in the
//! first-party provider thread and the host-owned external critic path. No
//! field is truncated here: the verifier already proved schema and evidence.

use std::fmt::Write as _;
use std::time::Duration;

use crate::critique::{CritiqueFinding, CritiqueReport, CritiqueSeverity};
use crate::delegation_quality::{FindingConfidence, FindingEvidence};

/// One compact status line for a completed critique.
///
/// `read_only_note` is appended verbatim when present. `stale` adds the visible
/// workspace-drift warning without discarding verified findings.
#[must_use]
pub fn format_critique_status(
    backend: &str,
    report: &CritiqueReport,
    elapsed: Duration,
    stale: bool,
    read_only_note: Option<&str>,
) -> String {
    let counts = severity_counts(report);
    let mut line = format!(
        "rubber-duck [{backend}] · {} blocking, {} non-blocking, {} suggestions · {:.1}s",
        counts[0],
        counts[1],
        counts[2],
        elapsed.as_secs_f64()
    );
    if let Some(note) = read_only_note.filter(|note| !note.trim().is_empty()) {
        line.push_str(" · ");
        line.push_str(note.trim());
    }
    if stale {
        line.push_str(" · [stale: workspace changed during review]");
    }
    line
}

/// Renders every verified finding with severity, issue, impact, recommended
/// change, confidence, and citations.
///
/// Returns an empty string for a clean report so callers can skip the message.
#[must_use]
pub fn format_critique_findings(report: &CritiqueReport) -> String {
    if report.findings.is_empty() {
        return String::new();
    }
    let mut output = String::from("## rubber-duck findings");
    for finding in &report.findings {
        let _ = write!(output, "\n\n### {}\n\n{}", finding_title(finding), render_finding(finding));
    }
    output
}

fn severity_counts(report: &CritiqueReport) -> [usize; 3] {
    let mut counts = [0; 3];
    for finding in &report.findings {
        match finding.severity {
            CritiqueSeverity::Blocking => counts[0] += 1,
            CritiqueSeverity::NonBlocking => counts[1] += 1,
            CritiqueSeverity::Suggestion => counts[2] += 1,
        }
    }
    counts
}

fn finding_title(finding: &CritiqueFinding) -> String {
    format!("[{}] {}", severity_label(finding.severity), finding.key)
}

/// Markdown body: the transcript renderer styles bullet labels and inline code.
fn render_finding(finding: &CritiqueFinding) -> String {
    let mut output = String::new();
    let _ = writeln!(output, "- **issue:** {}", finding.issue);
    let _ = writeln!(output, "- **impact:** {}", finding.impact);
    let _ = writeln!(output, "- **recommended change:** {}", finding.recommended_change);
    let _ = writeln!(output, "- **confidence:** {}", confidence_label(finding.confidence));
    let evidence = finding
        .evidence
        .iter()
        .map(|evidence| format!("`{}`", evidence_label(evidence)))
        .collect::<Vec<_>>()
        .join(", ");
    let _ = write!(output, "- **evidence:** {evidence}");
    output
}

fn severity_label(severity: CritiqueSeverity) -> &'static str {
    match severity {
        CritiqueSeverity::Blocking => "blocking",
        CritiqueSeverity::NonBlocking => "non-blocking",
        CritiqueSeverity::Suggestion => "suggestion",
    }
}

fn confidence_label(confidence: FindingConfidence) -> &'static str {
    match confidence {
        FindingConfidence::Low => "low",
        FindingConfidence::Medium => "medium",
        FindingConfidence::High => "high",
    }
}

fn evidence_label(evidence: &FindingEvidence) -> String {
    match evidence {
        FindingEvidence::File(path) => format!("file:{path}"),
        FindingEvidence::Tool(name) => format!("tool:{name}"),
        FindingEvidence::Context(scope) => format!("context:{scope}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::critique::{CRITIQUE_REPORT_SCHEMA_VERSION, CritiqueTarget};

    fn report() -> CritiqueReport {
        CritiqueReport {
            schema_version: CRITIQUE_REPORT_SCHEMA_VERSION,
            target: CritiqueTarget::Implementation,
            findings: vec![CritiqueFinding {
                key: String::from("auth-order"),
                severity: CritiqueSeverity::Blocking,
                issue: String::from("token verification runs before expiry validation"),
                impact: String::from("expired sessions remain usable"),
                recommended_change: String::from("validate expiry before accepting the token"),
                confidence: FindingConfidence::High,
                evidence: vec![
                    FindingEvidence::File(String::from("src/auth.rs")),
                    FindingEvidence::Tool(String::from("read_file")),
                    FindingEvidence::Context(String::from("diff")),
                ],
            }],
        }
    }

    #[test]
    fn status_line_is_compact_and_marks_stale_and_read_only() {
        let line = format_critique_status(
            "beta",
            &report(),
            Duration::from_millis(12_340),
            true,
            Some("read-only"),
        );
        assert!(line.starts_with("rubber-duck [beta] · 1 blocking, 0 non-blocking, 0 suggestions"));
        assert!(line.contains("12.3s"), "{line}");
        assert!(line.contains("· read-only"), "{line}");
        assert!(line.contains("[stale: workspace changed during review]"), "{line}");
        assert!(!line.contains("cost"), "status line must not add cost chatter: {line}");
    }

    #[test]
    fn findings_render_markdown_fields_and_citations() {
        let output = format_critique_findings(&report());
        for expected in [
            "## rubber-duck findings",
            "### [blocking] auth-order",
            "- **issue:** token verification",
            "- **impact:** expired sessions",
            "- **recommended change:** validate expiry",
            "- **confidence:** high",
            "`file:src/auth.rs`",
            "`tool:read_file`",
            "`context:diff`",
        ] {
            assert!(output.contains(expected), "missing {expected:?} in {output}");
        }
    }

    #[test]
    fn clean_report_renders_no_findings_message() {
        let report = CritiqueReport::clean(CritiqueTarget::Plan);
        assert!(format_critique_findings(&report).is_empty());
    }
}
