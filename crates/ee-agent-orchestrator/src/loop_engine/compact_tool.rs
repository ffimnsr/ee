//! Model-callable session compaction.
//!
//! `/compact` is a client slash command, so the model never sees it. This
//! module adds a matching `compact` tool that the loop advertises when the
//! runtime is reachable through a shared handle; the tool runs the same
//! compaction pipeline and stores the continuation summary in session memory.

use std::{fmt, future::Future, pin::Pin, sync::Arc};

use ee_agent_acp_server::UpdateSink;
use ee_agent_protocol::{SessionUpdate, UsageUpdate};

use crate::model::{ModelMessage, ModelRole, Transcript};
use crate::tools::{SideEffectClass, ToolDefinition};

/// Tool name advertised to the model for self-initiated compaction.
pub(crate) const COMPACT_TOOL_NAME: &str = "compact";
/// Hard cap on proactive mid-turn automatic compactions per turn so a single
/// oversized request can never thrash the compaction engine.
pub(crate) const MAX_MID_TURN_AUTO_COMPACTS: usize = 3;

/// Bounded result returned to the model after a compaction run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CompactToolOutcome {
    /// Human-readable status text for the tool result.
    pub report: String,
    /// Fresh compact session-memory view after compaction committed.
    pub memory_context: Option<String>,
}

/// Boxed compaction future produced by the runtime-owned hook.
pub(crate) type CompactToolFuture =
    Pin<Box<dyn Future<Output = Result<CompactToolOutcome, String>> + Send>>;

type CompactToolFn = dyn Fn(Vec<ModelMessage>, Option<String>) -> CompactToolFuture + Send + Sync;

/// Runtime-owned hook that executes one compaction request.
#[derive(Clone)]
pub(crate) struct CompactToolHook {
    run: Arc<CompactToolFn>,
}

impl fmt::Debug for CompactToolHook {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.debug_struct("CompactToolHook").finish_non_exhaustive()
    }
}

impl CompactToolHook {
    /// Creates a hook from a closure that receives the transcript snapshot and
    /// optional instructions.
    pub(crate) fn new<F>(run: F) -> Self
    where
        F: Fn(Vec<ModelMessage>, Option<String>) -> CompactToolFuture + Send + Sync + 'static,
    {
        Self { run: Arc::new(run) }
    }

    /// Runs the compaction hook.
    pub(crate) async fn invoke(
        &self,
        history: Vec<ModelMessage>,
        instructions: Option<String>,
    ) -> Result<CompactToolOutcome, String> {
        (self.run)(history, instructions).await
    }
}

/// Definition of the model-callable `compact` tool.
pub(crate) fn compact_tool_definition() -> ToolDefinition {
    ToolDefinition::new(
        COMPACT_TOOL_NAME,
        "Compacts the session into a continuation summary stored in session memory. \
         Use when the user asks to compact, or when the conversation is growing too long. \
         Optional instructions say what the summary must preserve.",
    )
    .input_schema(serde_json::json!({
        "type": "object",
        "properties": {
            "instructions": { "type": "string" }
        }
    }))
    // Compaction mutates session memory, not the workspace; keep it out of the
    // write class so read-only modes can still compact.
    .side_effect_class(SideEffectClass::Read)
}

/// Replaces pre-compaction conversation history in the active `transcript`
/// with the freshly compacted `Memory facts:` system message while keeping
/// rebuildable prompt planes and the active assistant message carrying the
/// `compact` tool call (so its matching tool result is never orphaned).
pub(crate) fn compact_active_transcript_in_place(
    transcript: &mut Transcript,
    keep_last_assistant_call: bool,
    memory_context: Option<String>,
) {
    let total = transcript.messages.len();
    let keep_tail_index = keep_last_assistant_call.then(|| total.saturating_sub(1));
    let mut old_ids = std::mem::take(&mut transcript.log_ids);
    old_ids.resize(total, None);
    let old_messages = std::mem::take(&mut transcript.messages);

    let mut kept_messages = Vec::new();
    let mut kept_ids = Vec::new();
    let mut memory_inserted = false;
    let fresh_memory = memory_context
        .filter(|text| !text.trim().is_empty())
        .map(|facts| ModelMessage::text(ModelRole::System, format!("Memory facts:\n{facts}")));

    for (index, (message, id)) in old_messages.into_iter().zip(old_ids).enumerate() {
        if keep_tail_index == Some(index) {
            if !memory_inserted && let Some(memory) = fresh_memory.clone() {
                kept_messages.push(memory);
                kept_ids.push(None);
                memory_inserted = true;
            }
            kept_messages.push(message);
            kept_ids.push(id);
            continue;
        }
        if message.role == ModelRole::System
            && message.text_content().starts_with("Memory facts:\n")
        {
            if let Some(memory) = fresh_memory.clone() {
                kept_messages.push(memory);
                kept_ids.push(None);
                memory_inserted = true;
            }
            continue;
        }
        if crate::prompt::context::is_rebuildable_prompt_plane(&message) {
            kept_messages.push(message);
            kept_ids.push(id);
        }
    }
    if !memory_inserted && let Some(memory) = fresh_memory {
        let insert_at = if keep_tail_index.is_some() && !kept_messages.is_empty() {
            kept_messages.len() - 1
        } else {
            kept_messages.len()
        };
        kept_messages.insert(insert_at, memory);
        kept_ids.insert(insert_at, None);
    }
    transcript.replace_messages_with_ids(kept_messages, kept_ids);
}

/// Returns the index into `conversation_indices` where the preserved tail
/// starts, stepping backward across trailing `ModelRole::Tool` observations so
/// the most recent tool-call/result wave stays paired and intact.
fn retained_conversation_start(
    messages: &[ModelMessage],
    conv_indices: &[usize],
    retained_tail: usize,
) -> usize {
    let retained = retained_tail.max(1);
    let mut start = conv_indices.len().saturating_sub(retained);
    while start > 0 && messages[conv_indices[start]].role == ModelRole::Tool {
        start -= 1;
    }
    while start < conv_indices.len() && messages[conv_indices[start]].role == ModelRole::Tool {
        start += 1;
    }
    start
}

fn is_non_conversation_message(message: &ModelMessage) -> bool {
    crate::prompt::context::is_rebuildable_prompt_plane(message)
        || (message.role == ModelRole::System
            && message.text_content().starts_with("Memory facts:\n"))
}

/// Whether proactive mid-turn automatic compaction should run before the next
/// model step: estimated or provider-measured prompt tokens cross the
/// configured threshold and there is pre-tail conversation history to fold.
#[must_use]
pub(crate) fn should_auto_compact_mid_turn(
    transcript: &Transcript,
    tools: &[ToolDefinition],
    measured_prompt_tokens: Option<u64>,
    context_window_tokens: u64,
    threshold_percent: u8,
    retained_tail: usize,
) -> bool {
    let Some(threshold) =
        crate::model::compaction_threshold_tokens(context_window_tokens, threshold_percent)
    else {
        return false;
    };
    let conv_indices: Vec<usize> = transcript
        .messages
        .iter()
        .enumerate()
        .filter(|(_, message)| !is_non_conversation_message(message))
        .map(|(index, _)| index)
        .collect();
    if retained_conversation_start(&transcript.messages, &conv_indices, retained_tail) == 0 {
        return false;
    }
    let byte_est = crate::model::estimate_prompt_tokens(&transcript.messages, tools, "");
    let effective = measured_prompt_tokens.map_or(byte_est, |measured| measured.max(byte_est));
    effective >= threshold
}

/// Compacts an active mid-turn `transcript` in place for proactive
/// auto-compaction: keeps rebuildable prompt planes, updates `Memory facts:`
/// with the freshly committed summary, and retains the newest `retained_tail`
/// conversation messages without splitting the latest tool-call/result wave.
pub(crate) fn compact_active_transcript_preserving_tail(
    transcript: &mut Transcript,
    retained_tail: usize,
    memory_context: Option<String>,
) {
    let total = transcript.messages.len();
    let conv_indices: Vec<usize> = transcript
        .messages
        .iter()
        .enumerate()
        .filter(|(_, message)| !is_non_conversation_message(message))
        .map(|(index, _)| index)
        .collect();
    let start = retained_conversation_start(&transcript.messages, &conv_indices, retained_tail);
    let keep_from = conv_indices.get(start).copied().unwrap_or(total);

    let mut old_ids = std::mem::take(&mut transcript.log_ids);
    old_ids.resize(total, None);
    let old_messages = std::mem::take(&mut transcript.messages);

    let mut kept_messages = Vec::new();
    let mut kept_ids = Vec::new();
    let mut memory_inserted = false;
    let fresh_memory = memory_context
        .filter(|text| !text.trim().is_empty())
        .map(|facts| ModelMessage::text(ModelRole::System, format!("Memory facts:\n{facts}")));

    for (index, (message, id)) in old_messages.into_iter().zip(old_ids).enumerate() {
        if message.role == ModelRole::System
            && message.text_content().starts_with("Memory facts:\n")
        {
            if let Some(memory) = fresh_memory.clone() {
                kept_messages.push(memory);
                kept_ids.push(None);
                memory_inserted = true;
            }
            continue;
        }
        if crate::prompt::context::is_rebuildable_prompt_plane(&message) {
            kept_messages.push(message);
            kept_ids.push(id);
            continue;
        }
        if index >= keep_from {
            if !memory_inserted && let Some(memory) = fresh_memory.clone() {
                kept_messages.push(memory);
                kept_ids.push(None);
                memory_inserted = true;
            }
            kept_messages.push(message);
            kept_ids.push(id);
        }
    }
    if !memory_inserted && let Some(memory) = fresh_memory {
        kept_messages.push(memory);
        kept_ids.push(None);
    }
    transcript.replace_messages_with_ids(kept_messages, kept_ids);
}

/// Inputs for one proactive mid-turn auto-compaction check.
pub(crate) struct MidTurnAutoCompact<'a> {
    pub hook: &'a CompactToolHook,
    pub transcript: &'a mut Transcript,
    pub tools: &'a [ToolDefinition],
    pub sink: &'a UpdateSink,
    pub measured_prompt_tokens: &'a mut Option<u64>,
    pub continuation: &'a mut Option<crate::model::Continuation>,
    pub context_window_tokens: u64,
    pub threshold_percent: u8,
    pub retained_tail: usize,
    pub compacts_used: &'a mut usize,
    pub last_compact_step: &'a mut Option<usize>,
    pub step_count: usize,
}

/// Runs proactive mid-turn automatic compaction when prompt size crosses the
/// configured threshold and older conversation turns can be folded into
/// session memory before hitting a hard provider overflow.
pub(crate) async fn maybe_auto_compact_mid_turn(input: MidTurnAutoCompact<'_>) {
    if input.step_count == 0
        || *input.compacts_used >= MAX_MID_TURN_AUTO_COMPACTS
        || *input.last_compact_step == Some(input.step_count)
    {
        return;
    }
    if !should_auto_compact_mid_turn(
        input.transcript,
        input.tools,
        *input.measured_prompt_tokens,
        input.context_window_tokens,
        input.threshold_percent,
        input.retained_tail,
    ) {
        return;
    }
    *input.last_compact_step = Some(input.step_count);
    match input.hook.invoke(input.transcript.messages().to_vec(), None).await {
        Ok(outcome) => {
            compact_active_transcript_preserving_tail(
                input.transcript,
                input.retained_tail,
                outcome.memory_context,
            );
            *input.continuation = None;
            *input.measured_prompt_tokens = None;
            *input.compacts_used += 1;
            let used =
                crate::model::estimate_prompt_tokens(input.transcript.messages(), input.tools, "");
            let _ = input.sink.raw_update(SessionUpdate::UsageUpdate(UsageUpdate::new(
                used,
                input.context_window_tokens,
            )));
        }
        Err(error) => {
            tracing::warn!(%error, "mid-turn automatic compaction failed; continuing");
        }
    }
}
