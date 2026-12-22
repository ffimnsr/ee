//! Staged context-pressure micro-compaction (Band 1).
//!
//! Sits between always-on lossless projection (duplicate read elision and stale
//! multimodal offload) and Band 2 proactive LLM summarization:
//!
//! - **Band 0 (Normal)**: below the micro-compaction threshold — only lossless
//!   projection runs.
//! - **Band 1 (Light deterministic micro-compaction)**: at or above 75% of the
//!   configured LLM compaction threshold, bulky successful read-only tool
//!   results outside the retained recent tail are deterministically shrunk to
//!   a bounded head/tail stub in the request projection. Works for both root
//!   turns (`depth == 0`) and child subagents (`depth > 0`) with zero LLM calls,
//!   zero session-memory mutation, and zero durable transcript loss.
//! - **Band 2 (Proactive LLM compaction)**: runs only if the post-Band-1
//!   projected request still crosses the configured compaction threshold.
//!
//! Protected classes are never shrunk by Band 1: write/execute/delegate/
//! approval results, failed tool results, diagnostics/diff-review evidence,
//! subagent handoffs, rebuildable prompt planes, `Memory facts:`, and the
//! newest retained tool-call/result tail.

use crate::evidence_classification::{is_diagnostics_tool_name, is_diff_review_tool_name};
use crate::model::{
    ModelContent, ModelMessage, ModelRole, TOOL_NAME_METADATA_KEY, TOOL_PATH_METADATA_KEY,
    TOOL_SIDE_EFFECT_METADATA_KEY, compaction_threshold_tokens, estimate_prompt_tokens,
};
use crate::tools::ToolDefinition;

/// Band 1 triggers at 75% (`3/4`) of the configured LLM compaction threshold.
const MICRO_PRESSURE_NUMERATOR: u64 = 3;
const MICRO_PRESSURE_DENOMINATOR: u64 = 4;

/// Minimum `text_output` size before Band 1 shrinks an older read-only result.
pub const MICRO_COMPACT_MIN_RESULT_BYTES: usize = 512;
/// Leading bytes kept when Band 1 stubs a bulky read-only result.
const MICRO_COMPACT_HEAD_BYTES: usize = 200;
/// Trailing bytes kept when Band 1 stubs a bulky read-only result.
const MICRO_COMPACT_TAIL_BYTES: usize = 160;

/// Context-pressure band observed for a projected request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PressureBand {
    /// Below micro-compaction threshold; lossless projection only.
    Normal,
    /// Crossed micro-compaction threshold; deterministic read-output shrinking active.
    LightDeterministic,
    /// Still at or above LLM compaction threshold after deterministic shrinking.
    LlmCompaction,
}

/// Accounting returned by [`apply_staged_pressure_projection`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StagedPressureReport {
    /// Highest pressure band reached after Band 1 deterministic compaction.
    pub band: PressureBand,
    /// Effective prompt tokens before Band 1 deterministic compaction.
    pub tokens_before: u64,
    /// Effective prompt tokens after Band 1 deterministic compaction.
    pub tokens_after: u64,
    /// Number of older bulky read-only tool results shrunk by Band 1.
    pub shrunk_results: usize,
    /// Total text/structured bytes reclaimed by Band 1.
    pub reclaimed_bytes: usize,
}

/// Returns the Band 1 deterministic micro-compaction threshold derived from
/// `context_window_tokens` and `auto_threshold_percent`, or `None` when
/// automatic compaction is disabled.
#[must_use]
pub fn micro_compaction_threshold_tokens(
    context_window_tokens: u64,
    threshold_percent: u8,
) -> Option<u64> {
    let llm_threshold = compaction_threshold_tokens(context_window_tokens, threshold_percent)?;
    Some(
        llm_threshold
            .saturating_mul(MICRO_PRESSURE_NUMERATOR)
            .div_ceil(MICRO_PRESSURE_DENOMINATOR)
            .max(1),
    )
}

/// Applies Band 1 deterministic pressure compaction to already-losslessly-
/// projected `messages`, returning the updated projection and pressure report.
///
/// The caller uses `report.band == PressureBand::LlmCompaction` to decide
/// whether Band 2 proactive LLM summarization is still needed.
#[must_use]
pub fn apply_staged_pressure_projection(
    mut messages: Vec<ModelMessage>,
    tools: &[ToolDefinition],
    measured_prompt_tokens: Option<u64>,
    context_window_tokens: u64,
    threshold_percent: u8,
    retained_tail: usize,
) -> (Vec<ModelMessage>, StagedPressureReport) {
    let byte_est_before = estimate_prompt_tokens(&messages, tools, "");
    let effective_before =
        measured_prompt_tokens.map_or(byte_est_before, |measured| measured.max(byte_est_before));

    let Some(llm_threshold) = compaction_threshold_tokens(context_window_tokens, threshold_percent)
    else {
        return (
            messages,
            StagedPressureReport {
                band: PressureBand::Normal,
                tokens_before: effective_before,
                tokens_after: effective_before,
                shrunk_results: 0,
                reclaimed_bytes: 0,
            },
        );
    };
    let micro_threshold =
        micro_compaction_threshold_tokens(context_window_tokens, threshold_percent)
            .unwrap_or(llm_threshold);

    if effective_before < micro_threshold {
        return (
            messages,
            StagedPressureReport {
                band: PressureBand::Normal,
                tokens_before: effective_before,
                tokens_after: effective_before,
                shrunk_results: 0,
                reclaimed_bytes: 0,
            },
        );
    }

    let keep_from = retained_tail_start_index(&messages, retained_tail);
    let mut shrunk_results = 0usize;
    let mut reclaimed_bytes = 0usize;

    for message in messages.iter_mut().take(keep_from) {
        if let Some(saved) = try_shrink_disposable_read_result(message) {
            shrunk_results += 1;
            reclaimed_bytes += saved;
        }
    }

    let byte_est_after = estimate_prompt_tokens(&messages, tools, "");
    // When Band 1 actually shrank payloads, the old provider measurement from
    // the prior step is stale for the shrunk messages — re-anchor to the fresh
    // post-shrink byte estimate so Band 1 can genuinely prevent unnecessary
    // Band 2 LLM calls.
    let effective_after = if shrunk_results > 0 {
        byte_est_after
    } else {
        measured_prompt_tokens.map_or(byte_est_after, |measured| measured.max(byte_est_after))
    };

    let band = if effective_after >= llm_threshold {
        PressureBand::LlmCompaction
    } else {
        PressureBand::LightDeterministic
    };

    (
        messages,
        StagedPressureReport {
            band,
            tokens_before: effective_before,
            tokens_after: effective_after,
            shrunk_results,
            reclaimed_bytes,
        },
    )
}

/// First message index belonging to the protected recent tail, aligned so a
/// tool-call/result wave is never split.
fn retained_tail_start_index(messages: &[ModelMessage], retained_tail: usize) -> usize {
    let conv_indices: Vec<usize> = messages
        .iter()
        .enumerate()
        .filter(|(_, message)| !is_non_conversation_message(message))
        .map(|(index, _)| index)
        .collect();
    let retained = retained_tail.max(1);
    let mut start = conv_indices.len().saturating_sub(retained);
    while start > 0 && messages[conv_indices[start]].role == ModelRole::Tool {
        start -= 1;
    }
    while start < conv_indices.len() && messages[conv_indices[start]].role == ModelRole::Tool {
        start += 1;
    }
    conv_indices.get(start).copied().unwrap_or(messages.len())
}

fn is_non_conversation_message(message: &ModelMessage) -> bool {
    crate::prompt::context::is_rebuildable_prompt_plane(message)
        || (message.role == ModelRole::System
            && message.text_content().starts_with("Memory facts:\n"))
}

fn is_protected_tool_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    is_diagnostics_tool_name(name)
        || is_diff_review_tool_name(name)
        || lower.contains("delegate")
        || lower.contains("subagent")
}

/// Deterministically stubs one bulky successful read-only tool result in place,
/// returning reclaimed bytes when the message shrank.
fn try_shrink_disposable_read_result(message: &mut ModelMessage) -> Option<usize> {
    if message.role != ModelRole::Tool {
        return None;
    }
    if message.metadata.get(TOOL_SIDE_EFFECT_METADATA_KEY).map(String::as_str) != Some("read") {
        return None;
    }
    let tool_name = message.metadata.get(TOOL_NAME_METADATA_KEY).map(String::as_str).unwrap_or("");
    if is_protected_tool_name(tool_name) {
        return None;
    }
    let path = message.metadata.get(TOOL_PATH_METADATA_KEY).cloned();

    let mut reclaimed = 0usize;
    for block in &mut message.content {
        let ModelContent::ToolResult { result, .. } = block else {
            continue;
        };
        if !result.success {
            continue;
        }
        let structured_bytes = result
            .structured_output
            .as_ref()
            .and_then(|value| serde_json::to_vec(value).ok())
            .map_or(0, |bytes| bytes.len());
        let text_bytes = result.text_output.len();
        if text_bytes <= MICRO_COMPACT_MIN_RESULT_BYTES && structured_bytes == 0 {
            continue;
        }
        let stub = stub_read_output(&result.text_output, tool_name, path.as_deref());
        let saved_text = text_bytes.saturating_sub(stub.len());
        if saved_text == 0 && structured_bytes == 0 {
            continue;
        }
        if saved_text > 0 {
            result.text_output = stub;
        }
        if structured_bytes > 0 {
            result.structured_output = None;
        }
        reclaimed += saved_text + structured_bytes;
    }
    (reclaimed > 0).then_some(reclaimed)
}

fn stub_read_output(text: &str, tool_name: &str, path: Option<&str>) -> String {
    if text.len() <= MICRO_COMPACT_MIN_RESULT_BYTES {
        return text.to_string();
    }
    let head = utf8_prefix(text, MICRO_COMPACT_HEAD_BYTES);
    let tail = utf8_suffix(text, MICRO_COMPACT_TAIL_BYTES);
    let label = match (tool_name.is_empty(), path) {
        (false, Some(path)) => format!("{tool_name} ({path})"),
        (false, None) => tool_name.to_string(),
        (true, Some(path)) => path.to_string(),
        (true, None) => "read".to_string(),
    };
    format!(
        "{head}\n[... compacted read output: {label}, {}B; re-read if full details are needed ...]\n{tail}",
        text.len()
    )
}

fn utf8_prefix(text: &str, max_bytes: usize) -> &str {
    if text.len() <= max_bytes {
        return text;
    }
    let mut end = max_bytes;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

fn utf8_suffix(text: &str, max_bytes: usize) -> &str {
    if text.len() <= max_bytes {
        return text;
    }
    let mut start = text.len().saturating_sub(max_bytes);
    while start < text.len() && !text.is_char_boundary(start) {
        start += 1;
    }
    &text[start..]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tools::ToolResult;

    fn classified_tool_result(
        call_id: &str,
        tool_name: &str,
        side_effect: &str,
        path: Option<&str>,
        result: ToolResult,
    ) -> ModelMessage {
        let mut metadata = vec![
            (TOOL_NAME_METADATA_KEY.to_string(), tool_name.to_string()),
            (TOOL_SIDE_EFFECT_METADATA_KEY.to_string(), side_effect.to_string()),
        ];
        if let Some(path) = path {
            metadata.push((TOOL_PATH_METADATA_KEY.to_string(), path.to_string()));
        }
        ModelMessage::tool_result(call_id, result).with_metadata(metadata)
    }

    #[test]
    fn normal_band_leaves_messages_untouched() {
        let messages = vec![
            ModelMessage::text(ModelRole::User, "read file"),
            ModelMessage::tool_call("tc-1", "read_file", serde_json::json!({ "path": "a.rs" })),
            classified_tool_result(
                "tc-1",
                "read_file",
                "read",
                Some("a.rs"),
                ToolResult::success("x".repeat(2_000)),
            ),
        ];
        let (out, report) =
            apply_staged_pressure_projection(messages.clone(), &[], None, 200_000, 80, 2);
        assert_eq!(report.band, PressureBand::Normal);
        assert_eq!(report.shrunk_results, 0);
        assert_eq!(out, messages);
    }

    #[test]
    fn band_one_shrinks_old_bulky_reads_and_avoids_llm_band() {
        let messages = vec![
            ModelMessage::text(ModelRole::User, "inspect files"),
            ModelMessage::tool_call("tc-1", "read_file", serde_json::json!({ "path": "a.rs" })),
            classified_tool_result(
                "tc-1",
                "read_file",
                "read",
                Some("a.rs"),
                ToolResult::success(format!("HEAD_A_{}_TAIL_A", "a".repeat(3_500))),
            ),
            ModelMessage::tool_call("tc-2", "read_file", serde_json::json!({ "path": "b.rs" })),
            classified_tool_result(
                "tc-2",
                "read_file",
                "read",
                Some("b.rs"),
                ToolResult::success(format!("HEAD_B_{}_TAIL_B", "b".repeat(3_500))),
            ),
        ];
        // llm_threshold(6_000, 50) = 1_500 tokens; micro_threshold = 1_125 tokens.
        // Before Band 1: ~1_850 tokens (>= 1_500). After shrinking tc-1: ~1_050 (< 1_500).
        let (out, report) = apply_staged_pressure_projection(messages, &[], None, 6_000, 50, 2);
        assert_eq!(report.band, PressureBand::LightDeterministic);
        assert_eq!(report.shrunk_results, 1);
        assert!(report.reclaimed_bytes > 2_500);
        let tc1 = serde_json::to_string(&out[2]).expect("serializes");
        let tc2 = serde_json::to_string(&out[4]).expect("serializes");
        assert!(tc1.contains("compacted read output: read_file (a.rs)"), "{tc1}");
        assert!(tc1.contains("HEAD_A_") && tc1.contains("_TAIL_A"), "{tc1}");
        assert!(!tc2.contains("compacted read output"), "recent tail stays intact: {tc2}");
    }

    #[test]
    fn band_one_protects_writes_delegates_diagnostics_and_failures() {
        let big = "z".repeat(2_500);
        let messages = vec![
            ModelMessage::text(ModelRole::User, "work"),
            classified_tool_result(
                "tc-write",
                "write_file",
                "write",
                Some("a.rs"),
                ToolResult::success(big.clone()),
            ),
            classified_tool_result(
                "tc-delegate",
                "delegate_task",
                "read",
                None,
                ToolResult::success(big.clone()),
            ),
            classified_tool_result(
                "tc-diag",
                "ee_diagnostics",
                "read",
                None,
                ToolResult::success(big.clone()),
            ),
            classified_tool_result(
                "tc-fail",
                "read_file",
                "read",
                Some("missing.rs"),
                ToolResult::failure(crate::tools::ToolErrorKind::Backend, big.clone()),
            ),
            ModelMessage::tool_call("tc-last", "read_file", serde_json::json!({ "path": "c.rs" })),
            classified_tool_result(
                "tc-last",
                "read_file",
                "read",
                Some("c.rs"),
                ToolResult::success("recent"),
            ),
        ];
        let (out, report) =
            apply_staged_pressure_projection(messages.clone(), &[], None, 6_000, 50, 2);
        assert_eq!(report.shrunk_results, 0, "protected results must never be shrunk");
        assert_eq!(report.band, PressureBand::LlmCompaction);
        assert_eq!(out, messages);
    }
}
