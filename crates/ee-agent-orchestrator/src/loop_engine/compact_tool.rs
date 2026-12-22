//! Model-callable session compaction.
//!
//! `/compact` is a client slash command, so the model never sees it. This
//! module adds a matching `compact` tool that the loop advertises when the
//! runtime is reachable through a shared handle; the tool runs the same
//! compaction pipeline and stores the continuation summary in session memory.

use std::{fmt, future::Future, pin::Pin, sync::Arc};

use crate::model::{ModelMessage, ModelRole, Transcript};
use crate::tools::{SideEffectClass, ToolDefinition};

/// Tool name advertised to the model for self-initiated compaction.
pub(crate) const COMPACT_TOOL_NAME: &str = "compact";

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
