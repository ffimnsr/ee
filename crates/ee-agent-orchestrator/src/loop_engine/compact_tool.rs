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

/// Whether there is at least one conversation message before the retained tail
/// that proactive mid-turn compaction can fold into session memory.
fn has_pre_tail_conversation(transcript: &Transcript, retained_tail: usize) -> bool {
    let conv_indices: Vec<usize> = transcript
        .messages
        .iter()
        .enumerate()
        .filter(|(_, message)| !is_non_conversation_message(message))
        .map(|(index, _)| index)
        .collect();
    retained_conversation_start(&transcript.messages, &conv_indices, retained_tail) > 0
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

/// Inputs for staged per-step context-pressure compaction and projection.
pub(crate) struct StagedRequestProjection<'a> {
    pub hook: Option<&'a CompactToolHook>,
    pub transcript: &'a mut Transcript,
    pub tools: &'a [ToolDefinition],
    pub sink: &'a UpdateSink,
    pub measured_prompt_tokens: &'a mut Option<u64>,
    pub continuation: &'a mut Option<crate::model::Continuation>,
    pub memory_limit_bytes: usize,
    pub keep_recent_multimodal_turns: usize,
    pub context_window_tokens: u64,
    pub threshold_percent: u8,
    pub retained_tail: usize,
    pub compacts_used: &'a mut usize,
    pub last_compact_step: &'a mut Option<usize>,
    pub step_count: usize,
}

/// Builds the outgoing request projection through ordered pressure stages:
///
/// 1. Enforce the transcript byte ceiling.
/// 2. Always-on lossless projection: elide duplicate/superseded read-only tool
///    outputs and offload stale binary multimodal payloads.
/// 3. Band 1 deterministic micro-compaction (both root turns and subagents):
///    when projected tokens cross 75% of the compaction threshold, shrink old
///    bulky disposable read-only tool outputs outside the retained tail.
/// 4. Band 2 proactive mid-turn LLM compaction (root turns with a compact hook):
///    only when post-Band-1 tokens still cross the compaction threshold and
///    pre-tail conversation history exists to fold into session memory.
pub(crate) async fn prepare_staged_request_messages(
    input: StagedRequestProjection<'_>,
) -> Vec<ModelMessage> {
    input.transcript.enforce_memory_limit(input.memory_limit_bytes);
    if input.transcript.truncation().is_some() {
        *input.continuation = None;
    }

    let lossless =
        lossless_request_projection(input.transcript, input.keep_recent_multimodal_turns);
    let (projected, report) = crate::compaction::apply_staged_pressure_projection(
        lossless,
        input.tools,
        *input.measured_prompt_tokens,
        input.context_window_tokens,
        input.threshold_percent,
        input.retained_tail,
    );
    if report.shrunk_results > 0 {
        *input.continuation = None;
        *input.measured_prompt_tokens = None;
    }

    if report.band != crate::compaction::PressureBand::LlmCompaction
        || input.step_count == 0
        || *input.compacts_used >= MAX_MID_TURN_AUTO_COMPACTS
        || *input.last_compact_step == Some(input.step_count)
        || !has_pre_tail_conversation(input.transcript, input.retained_tail)
    {
        return projected;
    }
    let Some(hook) = input.hook else {
        return projected;
    };

    *input.last_compact_step = Some(input.step_count);
    match hook.invoke(input.transcript.messages().to_vec(), None).await {
        Ok(outcome) => {
            compact_active_transcript_preserving_tail(
                input.transcript,
                input.retained_tail,
                outcome.memory_context,
            );
            *input.continuation = None;
            *input.measured_prompt_tokens = None;
            *input.compacts_used += 1;
            let compacted =
                lossless_request_projection(input.transcript, input.keep_recent_multimodal_turns);
            let used = crate::model::estimate_prompt_tokens(&compacted, input.tools, "");
            let _ = input.sink.raw_update(SessionUpdate::UsageUpdate(UsageUpdate::new(
                used,
                input.context_window_tokens,
            )));
            compacted
        }
        Err(error) => {
            tracing::warn!(%error, "mid-turn automatic compaction failed; continuing");
            projected
        }
    }
}

fn lossless_request_projection(
    transcript: &Transcript,
    keep_recent_multimodal_turns: usize,
) -> Vec<ModelMessage> {
    crate::compaction::offload_stale_multimodal(
        crate::compaction::prune_redundant_readonly_tool_outputs(transcript.request_messages()),
        keep_recent_multimodal_turns,
    )
    .0
}
