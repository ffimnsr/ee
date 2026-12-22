//! Automatic conversation-compaction trigger for orchestrator sessions.
//!
//! The provider owns the cross-turn conversation tail; the orchestrator owns
//! the durable summary in memory. Estimation is deliberately conservative and
//! byte-based because the provider does not receive token usage until after a
//! model call. `auto_threshold_percent == 0` disables the trigger.

use std::sync::{Arc, Mutex};

use crate::model::{ModelContent, ModelMessage, ModelRole};
use crate::prompt::PromptBundle;
use crate::runtime::OrchestratorRuntime;
use crate::session_log::SessionLogRecord;
use crate::tools::ToolDefinition;

use super::ConversationMessage;

/// Rough token estimate for a conversation tail. Uses four bytes per token,
/// counting text, tool calls, tool results, references, resources, and
/// reasoning summaries.
#[must_use]
pub(super) fn estimated_tokens(messages: &[ModelMessage]) -> usize {
    let bytes: usize = messages.iter().map(estimated_message_bytes).sum();
    bytes.div_ceil(4)
}

/// Full-request token estimate used for automatic compaction: includes session
/// memory, prompt planes (stable, global, workspace/catalogs/mentions, runtime,
/// MCP), advertised tool schemas, conversation history, and current prompt
/// blocks so large static planes and attachments never trigger compaction late.
#[must_use]
pub(super) fn estimated_turn_request_tokens(
    runtime: &OrchestratorRuntime,
    bundle: &PromptBundle,
    tools: &[ToolDefinition],
    history: &[ModelMessage],
    current_prompt: &[ModelMessage],
) -> usize {
    let mut bytes = 0usize;
    if let Some(memory) = runtime.memory().compact_context() {
        bytes = bytes.saturating_add(memory.len());
    }
    bytes = bytes.saturating_add(bundle.stable.len());
    for item in &bundle.global {
        bytes = bytes.saturating_add(estimated_message_bytes(&item.message));
    }
    for item in &bundle.workspace {
        bytes = bytes.saturating_add(estimated_message_bytes(&item.message));
    }
    for item in &bundle.prompt_instructions {
        bytes = bytes.saturating_add(estimated_message_bytes(&item.message));
    }
    if let Some(snapshot) = &bundle.runtime {
        bytes = bytes.saturating_add(snapshot.text.len());
    }
    for item in &bundle.mcp {
        bytes = bytes.saturating_add(estimated_message_bytes(&item.message));
    }
    for tool in tools {
        bytes = bytes.saturating_add(tool.name.len() + tool.description.len());
        if let Ok(schema) = serde_json::to_string(&tool.input_schema) {
            bytes = bytes.saturating_add(schema.len());
        }
    }
    for message in history {
        bytes = bytes.saturating_add(estimated_message_bytes(message));
    }
    for message in current_prompt {
        bytes = bytes.saturating_add(estimated_message_bytes(message));
    }
    bytes.div_ceil(4)
}

fn estimated_message_bytes(message: &ModelMessage) -> usize {
    let content_bytes: usize = message
        .content
        .iter()
        .map(|block| match block {
            ModelContent::Text(text) => text.len(),
            ModelContent::ToolCall { name, arguments, .. } => {
                name.len() + serde_json::to_string(arguments).map_or(0, |s| s.len())
            }
            ModelContent::ToolResult { result, .. } => result.summary_text().len(),
            ModelContent::FileReference { path } => path.len(),
            ModelContent::TerminalReference { terminal_id } => terminal_id.len(),
            ModelContent::Image { mime_type, uri, .. } => {
                mime_type.len() + uri.as_deref().map_or(0, str::len) + 64
            }
            ModelContent::Audio { mime_type, .. } => mime_type.len() + 64,
            ModelContent::EmbeddedResource { uri, text, blob, .. } => {
                // Count decoded binary payload bytes (e.g. PDFs) alongside text
                // resources so large document attachments trigger compaction on time.
                let blob_bytes = blob.as_deref().map_or(0, |encoded| (encoded.len() * 3) / 4);
                uri.len() + text.as_deref().map_or(0, str::len) + blob_bytes
            }
            _ => 0,
        })
        .sum();
    content_bytes + message.reasoning_summary.as_deref().map_or(0, str::len)
}

/// Whether the estimated context use crosses the configured threshold.
///
/// The threshold leaves room for the summary the compaction call itself must
/// produce, so compacting never leaves the next request with too little output
/// headroom. `0` disables the trigger.
#[must_use]
pub(super) fn should_compact(
    estimated_tokens: usize,
    context_window_tokens: u64,
    threshold_percent: u8,
) -> bool {
    let Some(threshold) =
        crate::model::compaction_threshold_tokens(context_window_tokens, threshold_percent)
    else {
        return false;
    };
    estimated_tokens as u64 >= threshold
}

/// Keeps only the newest `retained` conversation messages.
pub(super) fn trim_conversation(conversation: &Mutex<Vec<ConversationMessage>>, retained: usize) {
    let retained = retained.max(1);
    let mut conversation = conversation.lock().expect("conversation poisoned");
    let excess = conversation.len().saturating_sub(retained);
    if excess > 0 {
        conversation.drain(..excess);
    }
}

/// Post-compaction state extracted from `session_log`.
pub(super) struct PostCompactionLogState {
    pub(super) summary: Option<String>,
    pub(super) records: Vec<(String, ModelMessage)>,
}

/// Replays logged messages appended *after* the most recent compaction marker,
/// so prior turns already folded into `summary:session` are never re-measured
/// or re-summarized on later turns. Returns an empty vector when logging is
/// disabled or no messages exist after the last compaction.
pub(super) fn post_compaction_logged_messages(
    runtime: &OrchestratorRuntime,
    session_id: &str,
) -> Vec<ModelMessage> {
    match post_compaction_log_state(runtime, session_id) {
        Some(state) => state.records.into_iter().map(|(_, message)| message).collect(),
        None => runtime
            .replay_session_messages(session_id)
            .map(|records| records.into_iter().map(|(_, message)| message).collect())
            .unwrap_or_default(),
    }
}

/// Inspects `session_log` for a compaction boundary. Returns `Some` when at
/// least one `SessionLogRecord::Compaction` exists.
pub(super) fn post_compaction_log_state(
    runtime: &OrchestratorRuntime,
    session_id: &str,
) -> Option<PostCompactionLogState> {
    let log = runtime.session_log(session_id)?;
    let records = log.records().ok()?;
    let compaction_pos =
        records.iter().rposition(|record| matches!(record, SessionLogRecord::Compaction { .. }))?;
    let pre_compaction_messages = records[..=compaction_pos]
        .iter()
        .filter(|record| matches!(record, SessionLogRecord::Message(_)))
        .count();
    let mut messages = log.replay_messages().ok()?;
    if pre_compaction_messages > 0 {
        messages.drain(..pre_compaction_messages.min(messages.len()));
    }
    let summary = messages
        .iter()
        .rev()
        .find(|(_, message)| message.metadata.contains_key("ee_compaction_summary"))
        .map(|(_, message)| message.text_content())
        .filter(|text| !text.trim().is_empty());
    Some(PostCompactionLogState { summary, records: messages })
}

/// Estimates current session context tokens from session memory (including any
/// stored compaction summary) plus the retained model transcript.
#[must_use]
pub(super) fn estimated_session_context_tokens(
    runtime: &OrchestratorRuntime,
    model_transcript: &Arc<Mutex<Vec<ModelMessage>>>,
) -> u64 {
    let memory_tokens = runtime.memory().compact_context().map_or(0, |text| text.len().div_ceil(4));
    let messages = model_transcript.lock().expect("model transcript poisoned");
    (memory_tokens + estimated_tokens(&messages)) as u64
}

/// Clears the normalized model transcript and aligned session-log ids after a
/// manual `/compact` has folded the entire conversation into session memory.
pub(super) fn clear_model_transcript_with_ids(
    transcript: &Mutex<Vec<ModelMessage>>,
    transcript_ids: &Mutex<Vec<Option<String>>>,
) {
    transcript.lock().expect("model transcript poisoned").clear();
    transcript_ids.lock().expect("model transcript ids poisoned").clear();
}

/// Keeps only the newest `retained` normalized model messages, advancing past
/// any leading tool results so a tool call/result pair is never split across
/// the compaction boundary, while keeping aligned session-log ids in lockstep.
pub(super) fn trim_model_transcript_with_ids(
    transcript: &Mutex<Vec<ModelMessage>>,
    transcript_ids: &Mutex<Vec<Option<String>>>,
    retained: usize,
) {
    let retained = retained.max(1);
    let mut transcript = transcript.lock().expect("model transcript poisoned");
    let mut ids = transcript_ids.lock().expect("model transcript ids poisoned");
    ids.resize(transcript.len(), None);
    ids.truncate(transcript.len());
    let excess = transcript.len().saturating_sub(retained);
    if excess > 0 {
        transcript.drain(..excess);
        ids.drain(..excess);
    }
    let leading_orphan_tools =
        transcript.iter().take_while(|message| message.role == ModelRole::Tool).count();
    if leading_orphan_tools > 0 {
        transcript.drain(..leading_orphan_tools);
        ids.drain(..leading_orphan_tools);
    }
}

#[cfg(test)]
pub(super) fn clear_model_transcript(transcript: &Mutex<Vec<ModelMessage>>) {
    transcript.lock().expect("model transcript poisoned").clear();
}

#[cfg(test)]
pub(super) fn trim_model_transcript(transcript: &Mutex<Vec<ModelMessage>>, retained: usize) {
    let ids = Mutex::new(Vec::new());
    trim_model_transcript_with_ids(transcript, &ids, retained);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::ModelRole;

    fn message(text: &str) -> ModelMessage {
        ModelMessage::text(ModelRole::User, text)
    }

    #[test]
    fn threshold_is_percentage_of_window_minus_summary_reserve() {
        // 80% of 100k is 80k, minus a 10k summary reserve.
        assert!(!should_compact(69_999, 100_000, 80));
        assert!(should_compact(70_000, 100_000, 80));
        assert!(!should_compact(100_000, 100_000, 0), "zero disables");
    }

    #[test]
    fn tiny_window_reserves_at_most_half_the_threshold() {
        // The floor (4k) would exceed an 8k window's 80% threshold, so the
        // reserve is clamped to half the threshold instead of disabling it.
        assert_eq!(crate::model::compaction_threshold_tokens(8_000, 80), Some(3_200));
    }

    #[test]
    fn estimate_uses_text_bytes() {
        assert_eq!(estimated_tokens(&[message("1234")]), 1);
        assert_eq!(estimated_tokens(&[message("12345")]), 2);
    }

    #[test]
    fn estimate_counts_tool_calls_and_tool_results() {
        use crate::tools::ToolResult;

        let tool_result = ModelMessage::tool_result("call_1", ToolResult::success("a".repeat(400)));
        assert!(estimated_tokens(&[tool_result]) >= 100);
    }

    #[test]
    fn trim_model_transcript_drops_leading_orphan_tool_results() {
        use crate::tools::ToolResult;

        let transcript = Mutex::new(vec![
            message("u1"),
            ModelMessage::tool_result("c1", ToolResult::success("out1")),
            ModelMessage::tool_result("c2", ToolResult::success("out2")),
            message("u2"),
            ModelMessage::text(ModelRole::Assistant, "a2"),
        ]);
        trim_model_transcript(&transcript, 4);
        let kept = transcript.lock().unwrap();
        assert_eq!(kept.len(), 2);
        assert_eq!(kept[0].role, ModelRole::User);
        assert_eq!(kept[0].text_content(), "u2");
    }

    #[test]
    fn clear_model_transcript_empties_history() {
        let transcript = Mutex::new(vec![message("u1"), message("u2")]);
        clear_model_transcript(&transcript);
        assert!(transcript.lock().unwrap().is_empty());
    }

    #[test]
    fn post_compaction_logged_messages_excludes_pre_compaction_turns() {
        use crate::config::OrchestratorConfig;
        use crate::test_support::FakeModel;

        let runtime = OrchestratorRuntime::new(
            OrchestratorConfig::default(),
            Arc::new(FakeModel::new(vec![])),
        );
        let log = runtime.session_log("s-compact").expect("session log enabled");
        log.begin_turn();
        log.record_message(&message("old-turn"), None).expect("record old");
        log.record_compaction(0, 0, 1).expect("record compaction");
        log.begin_turn();
        log.record_message(&message("new-turn"), None).expect("record new");

        let post = post_compaction_logged_messages(&runtime, "s-compact");
        assert_eq!(post.len(), 1);
        assert_eq!(post[0].text_content(), "new-turn");
        assert_eq!(log.replay_messages().expect("full audit log").len(), 2);
    }
}
