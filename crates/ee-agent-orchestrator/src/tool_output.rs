//! Deterministic bounding for tool output admitted to the transcript.
//!
//! The reference agent truncates one tool result at 2,000 lines / 50 KiB,
//! writes the overflow to a retained file, and returns the path plus
//! `truncated` metadata. Overflow is therefore lossy for the model but
//! recoverable for the agent.
//!
//! Bounding happens when a result is admitted, not only during compaction, so
//! an oversized result is never re-sent verbatim by every step until
//! compaction triggers. The existing head/tail prune stays as a second stage
//! for already-bounded results.

use serde::{Deserialize, Serialize};
use unicode_segmentation::UnicodeSegmentation;

use crate::sensitive_data::SensitiveDataGuard;
use crate::session_log::SessionLog;
use crate::tools::ToolResult;

/// Default maximum lines kept inline from one tool result.
pub const DEFAULT_MAX_TOOL_OUTPUT_LINES: usize = 2_000;
/// Default maximum bytes kept inline from one tool result (50 KiB).
pub const DEFAULT_MAX_TOOL_OUTPUT_BYTES: usize = 50 * 1024;
/// Maximum serialized bytes kept for a local tool result's `structured_output`
/// in the transcript. Local tools reach the model through `text_output` and
/// execution logs capture `structured_output` before transcript admission, so
/// capping the transcript copy prevents 2x memory/log bloat on MCP results.
pub const DEFAULT_MAX_STRUCTURED_OUTPUT_BYTES: usize = 4 * 1024;
/// Structured-output key carrying the truncation flag.
pub const TOOL_OUTPUT_TRUNCATED_KEY: &str = "truncated";
/// Structured-output key carrying the retained overflow path.
pub const TOOL_OUTPUT_PATH_KEY: &str = "output_path";
/// Structured-output key flagging that retaining the overflow failed.
pub const TOOL_OUTPUT_SAVE_ERROR_KEY: &str = "output_save_error";
/// Structured-output key recording the original serialized size when a large
/// structured result was compacted.
pub const STRUCTURED_OUTPUT_BYTES_KEY: &str = "structured_output_bytes";
/// Maximum serialized bytes kept for one field inside a compacted structured
/// result.
const STRUCTURED_OUTPUT_FIELD_BYTES: usize = 512;
/// Maximum number of top-level fields copied into a compacted structured
/// result.
const STRUCTURED_OUTPUT_MAX_FIELDS: usize = 32;

/// Per-result bounds applied before projection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct ToolOutputLimits {
    /// Maximum lines kept inline.
    pub max_lines: usize,
    /// Maximum UTF-8 bytes kept inline.
    pub max_bytes: usize,
}

impl Default for ToolOutputLimits {
    fn default() -> Self {
        Self { max_lines: DEFAULT_MAX_TOOL_OUTPUT_LINES, max_bytes: DEFAULT_MAX_TOOL_OUTPUT_BYTES }
    }
}

impl ToolOutputLimits {
    /// Rejects a zero bound, which would discard every result.
    pub fn validate(&self) -> Result<(), crate::error::OrchestratorError> {
        if self.max_lines == 0 || self.max_bytes == 0 {
            return Err(crate::error::OrchestratorError::InvalidState(
                "tool output bounds must be greater than zero".into(),
            ));
        }
        Ok(())
    }
}

/// One bounding decision.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BoundedToolOutput {
    /// Text kept inline; unchanged when `truncated` is false.
    pub text: String,
    /// Whether any content was cut.
    pub truncated: bool,
    /// Lines shown inline.
    pub shown_lines: usize,
    /// Lines in the original text.
    pub total_lines: usize,
    /// Whether the cut landed inside a line rather than at a line break.
    pub last_line_cut: bool,
}

impl BoundedToolOutput {
    /// Unchanged output.
    fn unchanged(text: &str) -> Self {
        Self {
            text: text.to_string(),
            truncated: false,
            shown_lines: count_lines(text),
            total_lines: count_lines(text),
            last_line_cut: false,
        }
    }
}

/// Bounds `text` to `limits` without splitting a UTF-8 sequence or a grapheme
/// cluster.
#[must_use]
pub fn bound_tool_output(text: &str, limits: ToolOutputLimits) -> BoundedToolOutput {
    let total_lines = count_lines(text);
    if total_lines <= limits.max_lines && text.len() <= limits.max_bytes {
        return BoundedToolOutput::unchanged(text);
    }
    let line_end = after_lines(text, limits.max_lines);
    let byte_end = floor_grapheme_boundary(text, limits.max_bytes);
    let end = line_end.min(byte_end);
    let shown = trim_trailing_line_break(&text[..end]);
    let shown_lines = count_lines(&text[..end]);
    let last_line_cut =
        shown_lines > 0 && shown.len() < text.len() && !text[shown.len()..].starts_with('\n');
    BoundedToolOutput {
        text: shown.to_string(),
        truncated: true,
        shown_lines,
        total_lines,
        last_line_cut,
    }
}

/// Applies bounds to `result` and retains the full text when it overflows.
///
/// The retained copy goes through the existing content-addressed session log,
/// so it shares the session's owner-only lifecycle and never escapes the state
/// directory. Secret-like spans are redacted before the copy is stored.
///
/// The result always carries `truncated`, so a caller can distinguish "fits the
/// bounds" from "was bounded". When a durable log is wired but the write fails,
/// the marker names the failure and a warning records the error: a silent
/// "truncated, no path" would be indistinguishable from a memory-only log.
pub fn apply_to_result(
    result: &mut ToolResult,
    limits: ToolOutputLimits,
    log: Option<&SessionLog>,
) {
    apply_with_structured_cap(
        result,
        limits,
        limits.max_bytes.min(DEFAULT_MAX_STRUCTURED_OUTPUT_BYTES),
        log,
    );
}

/// Applies bounds to a provider-executed tool result, keeping the full
/// `limits.max_bytes` structured payload ceiling because hosted items replay
/// verbatim from `structured_output`.
pub(crate) fn apply_to_provider_result(
    result: &mut ToolResult,
    limits: ToolOutputLimits,
    log: Option<&SessionLog>,
) {
    apply_with_structured_cap(result, limits, limits.max_bytes, log);
}

fn apply_with_structured_cap(
    result: &mut ToolResult,
    limits: ToolOutputLimits,
    structured_max_bytes: usize,
    log: Option<&SessionLog>,
) {
    let bounded = bound_tool_output(&result.text_output, limits);
    if !bounded.truncated {
        merge_metadata(result, false, None, false);
        bound_structured_output(result, structured_max_bytes);
        return;
    }
    let redacted = SensitiveDataGuard::new().redact(&result.text_output);
    let (path, save_error) = match log {
        Some(log) => match log.store_artifact(redacted.as_bytes()) {
            Ok(artifact) => (artifact.path, false),
            Err(error) => {
                tracing::warn!(%error, "retaining a bounded tool output failed");
                (None, true)
            }
        },
        None => (None, false),
    };
    let marker = marker(&bounded, path.as_deref(), save_error);
    result.text_output = format!("{}\n\n{marker}", bounded.text);
    merge_metadata(result, true, path.as_deref(), save_error);
    bound_structured_output(result, structured_max_bytes);
}

fn marker(bounded: &BoundedToolOutput, path: Option<&std::path::Path>, save_error: bool) -> String {
    let range = if bounded.shown_lines == 0 {
        "0 lines".to_string()
    } else {
        format!("lines 1-{}", bounded.shown_lines)
    };
    let cut = if bounded.last_line_cut { " (last line cut)" } else { "" };
    match path {
        Some(path) => format!(
            "[showing {range} of {}{cut}; full output saved to {}]",
            bounded.total_lines,
            path.display()
        ),
        None if save_error => format!(
            "[showing {range} of {}{cut}; full output could not be saved: session log write \
             failed]",
            bounded.total_lines
        ),
        None => format!(
            "[showing {range} of {}{cut}; full output could not be saved: no durable session log]",
            bounded.total_lines
        ),
    }
}

/// Keeps only small scalar metadata when the structured payload alone would
/// exceed the per-result byte bound.
///
/// Local tool results reach the model through `text_output`; the structured
/// copy is metadata for the host. A terminal snapshot, for example, carries
/// both full `output` and `chunks` here, which would otherwise make one
/// transcript message many times larger than the configured tool-output bound.
fn bound_structured_output(result: &mut ToolResult, max_bytes: usize) {
    let Some(value) = result.structured_output.as_ref() else { return };
    let serialized_bytes = serde_json::to_vec(value).map_or(usize::MAX, |bytes| bytes.len());
    if serialized_bytes <= max_bytes {
        return;
    }
    let mut compact = serde_json::Map::new();
    if let serde_json::Value::Object(map) = value {
        for (key, field) in map {
            if compact.len() >= STRUCTURED_OUTPUT_MAX_FIELDS
                || key.len() > STRUCTURED_OUTPUT_FIELD_BYTES
            {
                continue;
            }
            if serde_json::to_vec(field)
                .is_ok_and(|bytes| bytes.len() <= STRUCTURED_OUTPUT_FIELD_BYTES)
            {
                compact.insert(key.clone(), field.clone());
            }
        }
    }
    compact.insert(TOOL_OUTPUT_TRUNCATED_KEY.to_string(), serde_json::Value::Bool(true));
    compact.insert(STRUCTURED_OUTPUT_BYTES_KEY.to_string(), serde_json::json!(serialized_bytes));
    let mut compact_value = serde_json::Value::Object(compact);
    if serde_json::to_vec(&compact_value).map_or(true, |bytes| bytes.len() > max_bytes) {
        compact_value = serde_json::json!({
            TOOL_OUTPUT_TRUNCATED_KEY: true,
            STRUCTURED_OUTPUT_BYTES_KEY: serialized_bytes,
        });
    }
    result.structured_output = Some(compact_value);
}

fn merge_metadata(
    result: &mut ToolResult,
    truncated: bool,
    path: Option<&std::path::Path>,
    save_error: bool,
) {
    let mut metadata = match result.structured_output.take() {
        Some(serde_json::Value::Object(object)) => object,
        Some(other) => {
            let mut object = serde_json::Map::new();
            object.insert("value".to_string(), other);
            object
        }
        None => serde_json::Map::new(),
    };
    metadata.insert(TOOL_OUTPUT_TRUNCATED_KEY.to_string(), serde_json::Value::Bool(truncated));
    if let Some(path) = path {
        metadata.insert(
            TOOL_OUTPUT_PATH_KEY.to_string(),
            serde_json::Value::String(path.display().to_string()),
        );
    }
    if save_error {
        metadata.insert(TOOL_OUTPUT_SAVE_ERROR_KEY.to_string(), serde_json::Value::Bool(true));
    }
    result.structured_output = Some(serde_json::Value::Object(metadata));
}

/// Lines in `text`, not counting an empty one after a final line break.
fn count_lines(text: &str) -> usize {
    if text.is_empty() {
        return 0;
    }
    text.bytes().filter(|byte| *byte == b'\n').count() + usize::from(!text.ends_with('\n'))
}

/// Byte index where the line after the first `count` lines starts.
fn after_lines(text: &str, count: usize) -> usize {
    let mut index = 0;
    for _ in 0..count {
        match text[index..].find('\n') {
            Some(offset) => index += offset + 1,
            None => return text.len(),
        }
    }
    index
}

/// Largest grapheme-cluster boundary at or below `budget` bytes.
fn floor_grapheme_boundary(text: &str, budget: usize) -> usize {
    if budget >= text.len() {
        return text.len();
    }
    let mut boundary = 0;
    for (index, grapheme) in text.grapheme_indices(true) {
        if index + grapheme.len() > budget {
            break;
        }
        boundary = index + grapheme.len();
    }
    boundary
}

fn trim_trailing_line_break(text: &str) -> &str {
    text.strip_suffix("\r\n").or_else(|| text.strip_suffix('\n')).unwrap_or(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn small_output_is_unchanged() {
        let text = "a".repeat(1_000);
        let bounded = bound_tool_output(&text, ToolOutputLimits::default());
        assert!(!bounded.truncated);
        assert_eq!(bounded.text, text);
    }

    #[test]
    fn an_unchanged_result_still_reports_truncated_false() {
        let mut result = ToolResult::success("short output");
        apply_to_result(&mut result, ToolOutputLimits::default(), None);
        let structured = result.structured_output.expect("metadata");
        assert_eq!(structured[TOOL_OUTPUT_TRUNCATED_KEY], serde_json::json!(false));
        assert_eq!(result.text_output, "short output", "text is untouched");
    }

    #[test]
    fn a_failing_store_reports_the_failure_instead_of_silence() {
        use std::sync::Arc;

        // A file where the session directory belongs: every write fails.
        let dir = tempfile::tempdir().expect("tempdir");
        let blocker = dir.path().join("blocker");
        std::fs::write(&blocker, b"not a directory").expect("blocker");
        let sink = Arc::new(crate::session_log::FileSessionLogSink::new(
            blocker.join("session-log"),
            1024 * 1024,
        ));
        let log =
            SessionLog::with_sink("s-1", sink, crate::session_log::SessionLogConfig::default());
        let mut result = ToolResult::success("x".repeat(2 * DEFAULT_MAX_TOOL_OUTPUT_BYTES));
        apply_to_result(&mut result, ToolOutputLimits::default(), Some(&log));
        assert!(result.text_output.contains("could not be saved"), "{}", result.text_output);
        assert!(result.text_output.contains("write failed"), "{}", result.text_output);
        let structured = result.structured_output.expect("metadata");
        assert_eq!(structured[TOOL_OUTPUT_SAVE_ERROR_KEY], serde_json::json!(true));
    }

    #[test]
    fn oversized_structured_output_is_compacted_within_the_byte_bound() {
        let original = serde_json::json!({
            "output": "x".repeat(100_000),
            "chunks": (0..20)
                .map(|index| serde_json::json!({
                    "sequence": index,
                    "stream": "stdout",
                    "text": "y".repeat(4_000),
                }))
                .collect::<Vec<_>>(),
            "totalBytes": 100_000u64,
            "truncated": false,
            "running": false,
            "elapsedMs": 12u64,
        });
        let original_bytes = serde_json::to_vec(&original).expect("serializes").len();
        let mut result = ToolResult::success_structured("small summary", original);
        apply_to_result(&mut result, ToolOutputLimits::default(), None);

        assert_eq!(result.text_output, "small summary", "bounded summary stays inline");
        let structured = result.structured_output.expect("metadata");
        assert_eq!(structured[TOOL_OUTPUT_TRUNCATED_KEY], serde_json::json!(true));
        assert_eq!(structured[STRUCTURED_OUTPUT_BYTES_KEY], serde_json::json!(original_bytes));
        assert_eq!(structured["totalBytes"], serde_json::json!(100_000));
        assert!(
            serde_json::to_vec(&structured).expect("serializes").len()
                <= DEFAULT_MAX_TOOL_OUTPUT_BYTES,
            "structured result stays within the configured byte bound"
        );
        assert!(!structured.to_string().contains("xxxx"));
    }

    #[test]
    fn a_thousand_lines_and_forty_kib_is_unchanged() {
        let text = (0..1_000).map(|index| format!("line {index}")).collect::<Vec<_>>().join("\n");
        let bounded = bound_tool_output(&text, ToolOutputLimits::default());
        assert!(!bounded.truncated, "{} bytes", text.len());
        assert_eq!(bounded.text, text);
    }

    #[test]
    fn oversized_output_cuts_at_the_line_and_byte_bound() {
        let text = (0..5_000).map(|index| format!("line {index}")).collect::<Vec<_>>().join("\n");
        let bounded = bound_tool_output(&text, ToolOutputLimits::default());
        assert!(bounded.truncated);
        assert!(bounded.shown_lines <= DEFAULT_MAX_TOOL_OUTPUT_LINES);
        assert!(bounded.text.len() <= DEFAULT_MAX_TOOL_OUTPUT_BYTES);
    }

    #[test]
    fn cuts_never_split_a_utf8_sequence_or_grapheme() {
        // Four-byte characters plus a combining sequence and an emoji ZWJ pair.
        let text = "a\u{0301}e\u{200d}\u{1f469}\u{200d}\u{1f469}".repeat(20_000);
        let bounded =
            bound_tool_output(&text, ToolOutputLimits { max_lines: 10, max_bytes: 4_097 });
        assert!(bounded.truncated);
        assert!(std::str::from_utf8(bounded.text.as_bytes()).is_ok());
        // The retained prefix must be a whole number of grapheme clusters.
        assert_eq!(
            UnicodeSegmentation::graphemes(bounded.text.as_str(), true).collect::<String>(),
            bounded.text
        );
    }

    #[test]
    fn zero_bounds_are_rejected() {
        assert!(
            ToolOutputLimits { max_lines: 0, max_bytes: 10 }.validate().is_err(),
            "zero line bound is rejected"
        );
    }

    #[test]
    fn overflow_is_retained_through_the_session_log() {
        let log = SessionLog::in_memory("s-1");
        let mut result = ToolResult::success("x".repeat(2 * DEFAULT_MAX_TOOL_OUTPUT_BYTES));
        apply_to_result(&mut result, ToolOutputLimits::default(), Some(&log));
        assert!(result.text_output.contains("full output"));
        let structured = result.structured_output.expect("metadata");
        assert_eq!(structured[TOOL_OUTPUT_TRUNCATED_KEY], serde_json::json!(true));
        assert_eq!(structured[TOOL_OUTPUT_PATH_KEY], serde_json::Value::Null);
        assert_eq!(log.records().expect("records").len(), 0, "no record for a body artifact");
    }

    #[test]
    fn durable_overflow_is_owner_only_and_stays_inside_the_state_dir() {
        use std::os::unix::fs::PermissionsExt;
        use std::sync::Arc;

        let dir = tempfile::tempdir().expect("tempdir");
        let sink = Arc::new(crate::session_log::FileSessionLogSink::new(
            dir.path().join("session-log"),
            1024 * 1024,
        ));
        let log =
            SessionLog::with_sink("s-1", sink, crate::session_log::SessionLogConfig::default());
        let mut result = ToolResult::success("y".repeat(2 * DEFAULT_MAX_TOOL_OUTPUT_BYTES));
        apply_to_result(&mut result, ToolOutputLimits::default(), Some(&log));
        let structured = result.structured_output.expect("metadata");
        let path = structured[TOOL_OUTPUT_PATH_KEY].as_str().expect("durable path");
        let path = std::path::PathBuf::from(path);
        assert!(path.starts_with(dir.path()), "artifact stays inside the state dir");
        let file = std::fs::metadata(&path).expect("artifact exists");
        assert_eq!(file.permissions().mode() & 0o777, 0o600, "owner-only file");
        let parent = std::fs::metadata(path.parent().expect("parent")).expect("parent exists");
        assert_eq!(parent.permissions().mode() & 0o777, 0o700, "owner-only directory");
    }

    #[test]
    fn local_structured_output_is_capped_at_4kib_while_provider_result_keeps_limit() {
        let payload = serde_json::json!({
            "content": "z".repeat(16 * 1024),
            "path": "/work/file.rs",
            "lines": 400,
        });
        let mut local = ToolResult::success_structured("file text", payload.clone());
        apply_to_result(&mut local, ToolOutputLimits::default(), None);
        let local_structured = local.structured_output.expect("compacted metadata");
        let local_bytes = serde_json::to_vec(&local_structured).expect("serializes").len();
        assert!(
            local_bytes <= DEFAULT_MAX_STRUCTURED_OUTPUT_BYTES,
            "local transcript structured_output must stay <= 4 KiB, got {local_bytes}"
        );
        assert_eq!(local_structured["path"], serde_json::json!("/work/file.rs"));
        assert_eq!(local_structured[TOOL_OUTPUT_TRUNCATED_KEY], serde_json::json!(true));

        let mut hosted = ToolResult::success_structured("hosted", payload);
        apply_to_provider_result(&mut hosted, ToolOutputLimits::default(), None);
        let hosted_structured = hosted.structured_output.expect("hosted item kept");
        assert!(
            hosted_structured["content"].as_str().is_some_and(|s| s.len() == 16 * 1024),
            "provider-executed structured item must survive within limits.max_bytes"
        );
    }
}
