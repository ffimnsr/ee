//! LLM-assisted session compaction (Phase 12).
//!
//! `/compact` turns (agent-advertised slash commands arriving as ordinary
//! `session/prompt` text) run a single model call over a provenance-rich,
//! byte-bounded context and store the result as model-derived session
//! memory.  Deterministic `compact_memory` runs first and stays the only
//! mechanism that removes structured memory; the LLM summary is purely
//! additive and can never delete decisions, constraints, or validation
//! results.  The compaction model call is made without tools and is bounded
//! by the configured input bytes and the per-turn timeout, with
//! cancellation observed before and after the call.

use serde::{Deserialize, Serialize};

use crate::budget::BudgetSnapshot;
use crate::error::OrchestratorError;
use crate::events::OrchestratorEvent;
use crate::memory::MemoryStore;
use crate::memory_compaction::{MemoryCompactionConfig, is_protected_key};
use crate::model::{ModelContent, ModelMessage, TOOL_NAME_METADATA_KEY};
use crate::sensitive_data::SensitiveDataGuard;
use crate::tasks::{TaskGraph, TaskStatus};

pub mod overflow;
pub mod pipeline;
pub mod pressure;

pub use overflow::{OverflowCompaction, compact_transcript_for_overflow};
pub use pipeline::{
    CompactPlan, CompactionInput, CompactionStageCounts, CompactionStrategy,
    DEFAULT_KEEP_RECENT_MULTIMODAL_TURNS, DUPLICATE_TOOL_RESULT_MARKER, DefaultCompactionStrategy,
    offload_stale_multimodal, prune_redundant_readonly_tool_outputs,
};
pub use pressure::{
    MICRO_COMPACT_MIN_RESULT_BYTES, PressureBand, StagedPressureReport,
    apply_staged_pressure_projection, micro_compaction_threshold_tokens,
};

static DEFAULT_STRATEGY: DefaultCompactionStrategy = DefaultCompactionStrategy;

/// Default bound on the serialized compaction context sent to the model.
pub const DEFAULT_COMPACT_MAX_INPUT_BYTES: usize = 64 * 1024;
/// Upper bound when scaling the default compaction context with the active
/// model's context window (512 KiB ≈ 128k tokens).
const SCALED_COMPACT_MAX_INPUT_BYTES_CAP: usize = 512 * 1024;
/// Maximum serialized bytes kept for one tool-call argument payload in the
/// compaction context.
const COMPACT_TOOL_ARGS_MAX_BYTES: usize = 2 * 1024;
/// Maximum serialized bytes kept for one tool-result body in the compaction
/// context.
const COMPACT_TOOL_RESULT_MAX_BYTES: usize = 4 * 1024;

/// Effective byte cap for the compaction evidence context.
///
/// When `configured` stays at [`DEFAULT_COMPACT_MAX_INPUT_BYTES`], the cap
/// scales to ~50% of the active model's context window (at 4 bytes/token,
/// clamped between [`DEFAULT_COMPACT_MAX_INPUT_BYTES`] and 512 KiB) so large
/// context windows summarize real session history instead of dropping most of
/// it. Explicit overrides (smaller or larger) are honored verbatim.
#[must_use]
pub(crate) fn effective_compact_max_input_bytes(
    configured: usize,
    context_window_tokens: u64,
) -> usize {
    if configured != DEFAULT_COMPACT_MAX_INPUT_BYTES {
        return configured;
    }
    let scaled = usize::try_from(context_window_tokens).unwrap_or(usize::MAX).saturating_mul(2);
    scaled.clamp(DEFAULT_COMPACT_MAX_INPUT_BYTES, SCALED_COMPACT_MAX_INPUT_BYTES_CAP)
}

fn truncate_utf8_with_ellipsis(text: &str, max_bytes: usize) -> String {
    if text.len() <= max_bytes {
        return text.to_string();
    }
    let mut end = max_bytes;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}...[truncated]", &text[..end])
}

/// Renders one normalized model message — including text, tool calls, tool
/// results, file/terminal references, and resources — into redacted text for
/// the compaction prompt.
#[must_use]
pub(crate) fn format_message_for_compaction(
    message: &ModelMessage,
    guard: &SensitiveDataGuard,
) -> String {
    let tool_name_hint = message.metadata.get(TOOL_NAME_METADATA_KEY).map(String::as_str);
    let mut parts = Vec::new();
    for block in &message.content {
        match block {
            ModelContent::Text(text) if !text.trim().is_empty() => {
                parts.push(guard.redact(text));
            }
            ModelContent::ToolCall { name, arguments, .. } => {
                let raw = serde_json::to_string(arguments).unwrap_or_default();
                let redacted = guard.redact(&raw);
                let bounded = truncate_utf8_with_ellipsis(&redacted, COMPACT_TOOL_ARGS_MAX_BYTES);
                parts.push(format!("[tool_call {name}: {bounded}]"));
            }
            ModelContent::ToolResult { tool_call_id, result } => {
                let label = tool_name_hint.unwrap_or(tool_call_id.as_str());
                let status = if result.success { "ok" } else { "error" };
                let redacted = guard.redact(&result.summary_text());
                let bounded = truncate_utf8_with_ellipsis(&redacted, COMPACT_TOOL_RESULT_MAX_BYTES);
                parts.push(format!("[tool_result {label} ({status}): {bounded}]"));
            }
            ModelContent::FileReference { path } => {
                parts.push(format!("[file: {}]", guard.redact(path)));
            }
            ModelContent::TerminalReference { terminal_id } => {
                parts.push(format!("[terminal: {}]", guard.redact(terminal_id)));
            }
            ModelContent::Image { mime_type, uri, .. } => match uri {
                Some(uri) => parts.push(format!("[image {mime_type}: {}]", guard.redact(uri))),
                None => parts.push(format!("[image: {mime_type}]")),
            },
            ModelContent::Audio { mime_type, .. } => {
                parts.push(format!("[audio: {mime_type}]"));
            }
            ModelContent::EmbeddedResource { uri, text, .. } => match text {
                Some(body) if !body.trim().is_empty() => {
                    let redacted = guard.redact(body);
                    let bounded =
                        truncate_utf8_with_ellipsis(&redacted, COMPACT_TOOL_RESULT_MAX_BYTES);
                    parts.push(format!("[resource {}: {bounded}]", guard.redact(uri)));
                }
                _ => parts.push(format!("[resource: {}]", guard.redact(uri))),
            },
            _ => {}
        }
    }
    parts.join("\n")
}

/// The memory key under which the model-derived summary is stored.
pub const SESSION_SUMMARY_KEY: &str = "summary:session";
/// Maximum recent conversation messages retained before byte bounding.
const MAX_RECENT_MESSAGES: usize = 20;
/// Maximum recent runtime events retained before byte bounding.
const MAX_RECENT_EVENTS: usize = 50;

/// How `/compact` produces the continuation summary.
///
/// Provider-native compaction sends the conversation to the provider's
/// `/compact` endpoint and stores the returned encrypted checkpoint. The local
/// path is the default because it works on every route and never depends on a
/// provider capability.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CompactionMode {
    /// Always summarize locally (default).
    #[default]
    Local,
    /// Always use provider-native compaction; an unsupported route fails.
    Native,
    /// Use provider-native compaction where the catalog advertises it, else
    /// fall back to local summarization.
    Auto,
}

impl CompactionMode {
    /// Parses the configuration spelling.
    ///
    /// # Errors
    ///
    /// Returns guidance naming the accepted values.
    pub fn parse(value: &str) -> Result<Self, String> {
        match value.trim().to_ascii_lowercase().as_str() {
            "local" | "summary" => Ok(Self::Local),
            "native" | "provider" => Ok(Self::Native),
            "auto" => Ok(Self::Auto),
            other => Err(format!(
                "unsupported compaction mode {other:?}: expected \"local\", \"native\", or \"auto\""
            )),
        }
    }

    /// Whether this mode may call provider-native compaction.
    #[must_use]
    pub const fn uses_provider(self) -> bool {
        matches!(self, Self::Native | Self::Auto)
    }
}

/// Compaction knobs for `/compact` turns.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CompactionConfig {
    /// Deterministic memory compaction settings (duplicate merging and
    /// pressure decay; protected keys are never touched).
    pub memory: MemoryCompactionConfig,
    /// How the continuation summary is produced.
    #[serde(default)]
    pub mode: CompactionMode,
    /// Maximum serialized bytes of compaction context (task graph, memory,
    /// recent conversation/events, validation facts, budget) sent to model.
    pub max_input_bytes: usize,
    /// Host-approved compaction strategy name. Only built-in strategies load.
    #[serde(default = "default_compaction_strategy")]
    pub strategy: String,
    /// Estimated context-window use at which a turn compacts before it starts.
    /// `0` disables automatic compaction; values above 100 fail validation.
    #[serde(default = "default_auto_compact_threshold_percent")]
    pub auto_threshold_percent: u8,
    /// Conversation messages kept verbatim after automatic compaction. The
    /// summary retains older context in the session memory store.
    #[serde(default = "default_auto_compact_retained_messages")]
    pub auto_retained_messages: usize,
    /// Most recent user turns whose multimodal blocks stay intact during
    /// compaction; older binary payloads are replaced with text placeholders.
    #[serde(default = "default_keep_recent_multimodal_turns")]
    pub keep_recent_multimodal_turns: usize,
}

/// Default strategy name for configuration and serde defaults.
pub const DEFAULT_COMPACTION_STRATEGY: &str = "default";
/// Default estimated context-window use that triggers automatic compaction.
pub const DEFAULT_AUTO_COMPACT_THRESHOLD_PERCENT: u8 = 80;
/// Default conversation tail retained after automatic compaction.
pub const DEFAULT_AUTO_COMPACT_RETAINED_MESSAGES: usize = 8;

fn default_compaction_strategy() -> String {
    DEFAULT_COMPACTION_STRATEGY.to_string()
}

fn default_auto_compact_threshold_percent() -> u8 {
    DEFAULT_AUTO_COMPACT_THRESHOLD_PERCENT
}

fn default_auto_compact_retained_messages() -> usize {
    DEFAULT_AUTO_COMPACT_RETAINED_MESSAGES
}

fn default_keep_recent_multimodal_turns() -> usize {
    DEFAULT_KEEP_RECENT_MULTIMODAL_TURNS
}

impl Default for CompactionConfig {
    fn default() -> Self {
        Self {
            memory: MemoryCompactionConfig::default(),
            mode: CompactionMode::Local,
            max_input_bytes: DEFAULT_COMPACT_MAX_INPUT_BYTES,
            strategy: default_compaction_strategy(),
            auto_threshold_percent: DEFAULT_AUTO_COMPACT_THRESHOLD_PERCENT,
            auto_retained_messages: DEFAULT_AUTO_COMPACT_RETAINED_MESSAGES,
            keep_recent_multimodal_turns: DEFAULT_KEEP_RECENT_MULTIMODAL_TURNS,
        }
    }
}

impl CompactionConfig {
    /// Rejects unknown strategy names and invalid automatic compaction knobs
    /// before a turn starts.
    pub fn validate(&self) -> Result<(), OrchestratorError> {
        self.select()?;
        if self.auto_threshold_percent > 100 {
            return Err(OrchestratorError::InvalidState(
                "compaction.auto_threshold_percent must be between 0 and 100".into(),
            ));
        }
        if self.auto_retained_messages == 0 {
            return Err(OrchestratorError::InvalidState(
                "compaction.auto_retained_messages must be positive".into(),
            ));
        }
        Ok(())
    }

    /// Resolves the configured host-approved strategy.
    pub fn select(&self) -> Result<&'static dyn CompactionStrategy, OrchestratorError> {
        match self.strategy.as_str() {
            DEFAULT_COMPACTION_STRATEGY => Ok(&DEFAULT_STRATEGY),
            other => Err(OrchestratorError::InvalidState(format!(
                "unknown compaction strategy {other:?}; supported: {DEFAULT_COMPACTION_STRATEGY}"
            ))),
        }
    }
}

/// What one `/compact` turn did, surfaced as a redacted status message.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct CompactTurnReport {
    /// Duplicate facts merged away by the deterministic pass.
    pub merged_duplicates: usize,
    /// Low-value observations decayed by the deterministic pass.
    pub decayed_observations: usize,
    /// Protected items present before compaction (all preserved).
    pub preserved_protected: usize,
    /// Bytes of the stored model-derived summary item.
    pub summary_bytes: usize,
    /// Bytes of the compaction context retained in the model request.
    pub retained_context_bytes: usize,
    /// Read-only tool results rewritten by lossless pruning.
    pub pruned_tool_results: usize,
    /// Rewrites caused by byte-identical duplicate read results.
    pub deduped_messages: usize,
    /// Binary multimodal blocks replaced by deterministic text placeholders.
    pub offloaded_multimodal: usize,
    /// Oldest messages dropped by the compaction window.
    pub dropped_messages: usize,
}

impl CompactTurnReport {
    /// Redacted user-visible status text for the completion message.
    #[must_use]
    pub fn to_status_text(&self) -> String {
        SensitiveDataGuard::new().redact(&format!(
            "Session compacted: merged {} duplicate facts, decayed {} low-value observations, preserved {} protected items; pruned {} read-only results ({} exact duplicates); offloaded {} multimodal blocks; dropped {} old messages; stored {} summary bytes; retained {} context bytes",
            self.merged_duplicates,
            self.decayed_observations,
            self.preserved_protected,
            self.pruned_tool_results,
            self.deduped_messages,
            self.offloaded_multimodal,
            self.dropped_messages,
            self.summary_bytes,
            self.retained_context_bytes,
        ))
    }
}

/// Builds the compaction checkpoint instruction.
///
/// Section order follows DeepSeek Harness's compaction engine so a continuation
/// summary has the same shape. `ee` keeps its own evidence fields as context
/// (task graph, memory facts, validation facts, budget) and drops the DSH
/// `Pending Jobs` section because `ee` advertises no job tools. Optional user
/// instructions are appended verbatim.
#[must_use]
pub fn build_compaction_prompt(instructions: Option<&str>) -> String {
    let mut prompt = String::from(
        "You are acting as a compaction engine for this coding agent session. Condense the \
         conversation ABOVE into a structured checkpoint that lets another model resume the \
         work with no loss of essential context.\n\n\
         Output EXACTLY the Markdown structure below. Keep every section, in order. Use terse \
         bullets, not prose paragraphs. Write \"(none)\" for an empty section; never drop a \
         section.\n\n\
         ## Primary Request and Intent\n\
         - [the user's original and evolving goals; quote verbatim where the exact wording matters]\n\n\
         ## Key Technical Concepts\n\
         - [technologies, frameworks, patterns, and conventions in play]\n\n\
         ## Files and Code\n\
         - [exact path: why it matters, key changes or snippets]\n\n\
         ## Errors and Fixes\n\
         - [error: how it was resolved, plus any related user feedback]\n\n\
         ## Current Work\n\
         - [precisely what was in progress at this checkpoint]\n\n\
         ## Next Step\n\
         - [the single next action, in line with the most recent request, or \"(none)\"]\n\n\
         ## Critical Context\n\
         - [decisions and rationale, constraints, user preferences, open questions, \
         validation status, and data needed to continue]\n\n\
         Rules:\n\
         - Preserve exact file paths, commands, error strings, identifiers, numeric values, \
         function signatures, and syntax fragments.\n\
         - Capture user feedback and explicit instructions faithfully, especially corrections.\n\
         - Record validation evidence exactly as observed; never claim a check passed without \
         evidence, and say when validation could not run.\n\
         - Preserve live interactive terminal ids; their output is never validation evidence.\n\
         - Do not mention this summarization request or that the context was compacted.\n\
         - Output only the checkpoint text. Do not call any tool or take any other action.",
    );
    if let Some(instructions) = instructions.filter(|text| !text.trim().is_empty()) {
        prompt.push_str("\nAdditional instructions: ");
        prompt.push_str(instructions.trim());
        prompt.push('\n');
    }
    prompt
}

/// Builds the provenance-rich compaction context: task graph, memory facts,
/// recent conversation, recent runtime events, explicit validation facts,
/// and budget snapshot. Output is bounded to `max_bytes` deterministically:
/// oldest memory, event, and conversation lines drop first, then validation
/// lines, then whole text truncates at a char boundary.
#[must_use]
pub fn build_compaction_context(
    tasks: &TaskGraph,
    memory: &MemoryStore,
    recent_messages: &[ModelMessage],
    recent_events: &[OrchestratorEvent],
    budget: &BudgetSnapshot,
    max_bytes: usize,
) -> String {
    let task_section = {
        let mut lines = Vec::new();
        for task in tasks.list() {
            let status = match task.status {
                TaskStatus::Pending => "pending",
                TaskStatus::Running => "running",
                TaskStatus::Completed => "completed",
                TaskStatus::Failed => "failed",
                TaskStatus::Blocked => "blocked",
                TaskStatus::Cancelled => "cancelled",
            };
            lines.push(format!("- {}: \"{}\" [{}]", task.id.as_str(), task.title, status));
        }
        if lines.is_empty() {
            lines.push(String::from("- (no tasks yet)"));
        }
        format!("Task graph:\n{}", lines.join("\n"))
    };
    let budget_section = format!("Budget:\n{budget}");

    let mut memory_lines = Vec::new();
    let mut validation_lines = Vec::new();
    for item in memory.items() {
        // Protected `validation:*` items render in the dedicated Validation
        // facts section below rather than being duplicated in Memory facts.
        if item.key.starts_with("validation:") && is_protected_key(&item.key) {
            validation_lines.push(format!("- {}: {}", item.key, item.value));
            continue;
        }
        let source = item
            .source_task
            .as_ref()
            .map_or_else(|| "session".to_string(), |task| task.as_str().to_string());
        memory_lines.push(format!(
            "- {}: {} (source: {}, trust: {})",
            item.key,
            item.value,
            source,
            item.trust.label()
        ));
    }
    if memory_lines.is_empty() {
        memory_lines.push(String::from("- (no memory facts)"));
    }
    if validation_lines.is_empty() {
        validation_lines.push(String::from("- (none)"));
    }

    let guard = SensitiveDataGuard::new();
    let mut message_lines = recent_messages
        .iter()
        .filter_map(|message| {
            let rendered = format_message_for_compaction(message, &guard);
            (!rendered.trim().is_empty()).then(|| format!("- {:?}: {rendered}", message.role))
        })
        .collect::<Vec<_>>();
    if message_lines.is_empty() {
        message_lines.push(String::from("- (none)"));
    }

    let mut event_lines = recent_events
        .iter()
        .rev()
        .take(MAX_RECENT_EVENTS)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .map(|event| format!("- {}", guard.redact(&format!("{event:?}"))))
        .collect::<Vec<_>>();
    if event_lines.is_empty() {
        event_lines.push(String::from("- (none)"));
    }

    let assemble = |memory_lines: &[String],
                    message_lines: &[String],
                    event_lines: &[String],
                    validation_lines: &[String]| {
        let sections = [
            task_section.clone(),
            format!("Memory facts:\n{}", memory_lines.join("\n")),
            format!("Recent conversation:\n{}", message_lines.join("\n")),
            format!("Recent runtime events:\n{}", event_lines.join("\n")),
            format!("Validation facts:\n{}", validation_lines.join("\n")),
            budget_section.clone(),
        ];
        sections.join("\n\n")
    };

    let mut text = assemble(&memory_lines, &message_lines, &event_lines, &validation_lines);
    while text.len() > max_bytes && memory_lines.len() > 1 {
        memory_lines.remove(0);
        text = assemble(&memory_lines, &message_lines, &event_lines, &validation_lines);
    }
    while text.len() > max_bytes && event_lines.len() > 1 {
        event_lines.remove(0);
        text = assemble(&memory_lines, &message_lines, &event_lines, &validation_lines);
    }
    while text.len() > max_bytes && message_lines.len() > 1 {
        message_lines.remove(0);
        text = assemble(&memory_lines, &message_lines, &event_lines, &validation_lines);
    }
    while text.len() > max_bytes && validation_lines.len() > 1 {
        validation_lines.remove(0);
        text = assemble(&memory_lines, &message_lines, &event_lines, &validation_lines);
    }
    if text.len() > max_bytes {
        let mut end = max_bytes;
        while end > 0 && !text.is_char_boundary(end) {
            end -= 1;
        }
        text.truncate(end);
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::memory::MemoryItem;
    use crate::memory_compaction::{PROTECTED_MEMORY_PREFIXES, compact_memory};
    use crate::tasks::TaskId;
    use crate::trust::TrustLevel;

    fn store_with_items() -> MemoryStore {
        let mut store = MemoryStore::new(4_096);
        store.insert(MemoryItem::new("decision:api", "use v2")).expect("inserts");
        store
            .insert(MemoryItem::from_task("obs:file", "read a.rs", TaskId::new("task-1")))
            .expect("inserts");
        store.insert(MemoryItem::new("constraint:no-network", "offline")).expect("inserts");
        store.insert(MemoryItem::new("validation:tests", "all pass")).expect("inserts");
        store
            .insert(MemoryItem::new("cwd", "/work").with_trust(TrustLevel::UserPrompt))
            .expect("inserts");
        store
    }

    fn budget_snapshot() -> BudgetSnapshot {
        BudgetSnapshot {
            iterations_used: 3,
            iterations_max: Some(16),
            model_calls_used: 3,
            model_calls_max: Some(16),
            tool_calls_used: 1,
            tool_calls_max: Some(32),
            subagents_used: 0,
            subagents_max: 8,
            output_bytes_used: 42,
            output_bytes_max: Some(1024),
            input_tokens_used: None,
            input_tokens_max: None,
            output_tokens_used: None,
            output_tokens_max: None,
        }
    }

    #[test]
    fn compaction_prompt_covers_required_sections() {
        let prompt = build_compaction_prompt(None);
        for section in [
            "## Primary Request and Intent",
            "## Key Technical Concepts",
            "## Files and Code",
            "## Errors and Fixes",
            "## Current Work",
            "## Next Step",
            "## Critical Context",
        ] {
            assert!(prompt.contains(section), "prompt must cover {section:?}");
        }
        assert!(!prompt.contains("## Pending Jobs"), "no job tools exist: {prompt}");
        let mut order = Vec::new();
        for section in [
            "## Primary Request and Intent",
            "## Key Technical Concepts",
            "## Files and Code",
            "## Errors and Fixes",
            "## Current Work",
            "## Next Step",
            "## Critical Context",
        ] {
            order.push(prompt.find(section).expect("section present"));
        }
        assert!(order.windows(2).all(|pair| pair[0] < pair[1]), "{prompt}");
        assert!(prompt.contains("never claim a check passed"), "{prompt}");
        assert!(prompt.contains("Preserve live interactive terminal ids"), "{prompt}");
        assert!(prompt.contains("never validation evidence"), "{prompt}");
    }

    #[test]
    fn compaction_prompt_appends_instructions_verbatim() {
        let prompt = build_compaction_prompt(Some("  keep API v2  "));
        assert!(prompt.contains("keep API v2"), "{prompt}");
        assert!(prompt.contains("Additional instructions"), "{prompt}");
        assert!(!build_compaction_prompt(None).contains("Additional instructions"));
    }

    #[test]
    fn compaction_prompt_ports_no_foreign_product_or_tool_names() {
        let prompt = build_compaction_prompt(None);
        for forbidden in [
            "DeepSeek",
            "deepseek",
            "Harness",
            "dsh",
            "apply_patch",
            "run_code",
            "job_output",
            "@path",
            "Pending Jobs",
        ] {
            assert!(!prompt.contains(forbidden), "compaction prompt leaks {forbidden:?}");
        }
    }

    #[test]
    fn context_includes_provenance_validation_and_budget() {
        let mut tasks = TaskGraph::new();
        tasks.create_root("fix parser", "make the parser correct");
        let store = store_with_items();
        let context = build_compaction_context(&tasks, &store, &[], &[], &budget_snapshot(), 4_096);

        assert!(context.contains("Task graph:"), "{context}");
        assert!(context.contains("fix parser"), "{context}");
        assert!(context.contains("Memory facts:"), "{context}");
        assert!(
            context.contains("obs:file: read a.rs (source: task-1, trust: tool_output"),
            "{context}"
        );
        assert!(context.contains("decision:api"), "{context}");
        assert!(context.contains("Validation facts:"), "{context}");
        assert!(context.contains("validation:tests: all pass"), "{context}");
        assert_eq!(
            context.matches("validation:tests").count(),
            1,
            "validation facts must not duplicate across Memory facts and Validation facts: {context}"
        );
        assert!(context.contains("Budget:"), "{context}");
        assert!(context.contains("iterations 3/16"), "{context}");
    }

    #[test]
    fn context_includes_bounded_recent_conversation_and_events() {
        let tasks = TaskGraph::new();
        let store = store_with_items();
        let messages = vec![
            crate::model::ModelMessage::text(crate::model::ModelRole::User, "earlier request"),
            crate::model::ModelMessage::text(
                crate::model::ModelRole::Assistant,
                "recent answer token=secret-value",
            ),
        ];
        let events = vec![OrchestratorEvent::ToolFinished {
            tool_call_id: "tc-1".into(),
            tool_name: "read_file".into(),
            success: true,
        }];

        let context =
            build_compaction_context(&tasks, &store, &messages, &events, &budget_snapshot(), 4_096);

        assert!(context.contains("Recent conversation:"), "{context}");
        assert!(context.contains("earlier request"), "{context}");
        assert!(context.contains("recent answer"), "{context}");
        assert!(!context.contains("secret-value"), "sensitive tail redacted: {context}");
        assert!(context.contains("Recent runtime events:"), "{context}");
        assert!(context.contains("ToolFinished"), "{context}");
        assert!(context.contains("read_file"), "{context}");
    }

    #[test]
    fn context_is_bounded_by_dropping_oldest_lines_first() {
        let mut store = MemoryStore::new(4_096);
        for index in 0..50 {
            store.insert(MemoryItem::new(format!("obs:{index}"), "v".repeat(20))).expect("inserts");
        }
        store.insert(MemoryItem::new("decision:keep", "yes")).expect("inserts");
        let tasks = TaskGraph::new();
        let context = build_compaction_context(&tasks, &store, &[], &[], &budget_snapshot(), 700);
        assert!(context.len() <= 700, "bounded: {} bytes", context.len());
        // The newest memory line survives; the oldest dropped first.
        assert!(context.contains("obs:49"), "{context}");
        assert!(!context.contains("obs:0"), "{context}");
        assert!(context.contains("decision:keep"), "protected items survive bounding");
        assert!(context.contains("Task graph:"), "task section never dropped");
    }

    #[test]
    fn report_status_is_redacted_and_covers_all_fields() {
        let report = CompactTurnReport {
            merged_duplicates: 2,
            decayed_observations: 1,
            preserved_protected: 3,
            summary_bytes: 120,
            retained_context_bytes: 4_000,
            pruned_tool_results: 2,
            deduped_messages: 1,
            offloaded_multimodal: 3,
            dropped_messages: 4,
        };
        let text = report.to_status_text();
        assert!(text.contains("merged 2 duplicate facts"), "{text}");
        assert!(text.contains("decayed 1 low-value observations"), "{text}");
        assert!(text.contains("preserved 3 protected items"), "{text}");
        assert!(text.contains("pruned 2 read-only results (1 exact duplicates)"), "{text}");
        assert!(text.contains("offloaded 3 multimodal blocks"), "{text}");
        assert!(text.contains("dropped 4 old messages"), "{text}");
        assert!(text.contains("stored 120 summary bytes"), "{text}");
        assert!(text.contains("retained 4000 context bytes"), "{text}");
        assert_eq!(SensitiveDataGuard::new().redact(&text), text, "already redacted");
    }

    #[test]
    fn unknown_strategy_fails_validation() {
        let config =
            CompactionConfig { strategy: "plugin-unknown".into(), ..CompactionConfig::default() };
        assert!(config.validate().is_err());
        assert!(config.select().is_err());
        CompactionConfig::default().validate().expect("default strategy is valid");
    }

    #[test]
    fn summary_key_is_never_protected() {
        assert!(
            !PROTECTED_MEMORY_PREFIXES.iter().any(|prefix| SESSION_SUMMARY_KEY.starts_with(prefix)),
            "summary key must not collide with protected prefixes"
        );
        let item = MemoryItem::new(SESSION_SUMMARY_KEY, "summary text");
        assert_eq!(item.key, SESSION_SUMMARY_KEY);
    }

    #[test]
    fn deterministic_compaction_preserves_protected_keys() {
        let mut store = store_with_items();
        // Duplicate the observation so the deterministic pass merges it.
        store
            .insert(MemoryItem::from_task("obs:file", "read b.rs", TaskId::new("task-1")))
            .expect("inserts");
        let report = compact_memory(&mut store, &MemoryCompactionConfig::default());
        assert_eq!(report.merged_duplicates, 1);
        assert!(store.query("decision:api").is_some(), "decision preserved");
        assert!(store.query("constraint:no-network").is_some(), "constraint preserved");
        assert!(store.query("validation:tests").is_some(), "validation preserved");
        assert!(store.query("obs:file").is_some(), "newest observation kept");
    }

    #[test]
    fn compaction_context_preserves_tool_calls_and_tool_results() {
        use crate::model::ModelRole;
        use crate::tools::ToolResult;

        let mut assistant_call = ModelMessage::new(ModelRole::Assistant);
        assistant_call.content.push(ModelContent::ToolCall {
            tool_call_id: "call_1".into(),
            name: "read_file".into(),
            arguments: serde_json::json!({ "path": "src/main.rs" }),
        });
        let mut tool_result = ModelMessage::tool_result(
            "call_1",
            ToolResult::success("fn main() { println!(\"hi\"); }"),
        );
        tool_result.metadata.insert(TOOL_NAME_METADATA_KEY.into(), "read_file".into());

        let context = build_compaction_context(
            &TaskGraph::new(),
            &MemoryStore::new(4_096),
            &[assistant_call, tool_result],
            &[],
            &budget_snapshot(),
            DEFAULT_COMPACT_MAX_INPUT_BYTES,
        );
        assert!(context.contains("[tool_call read_file:"), "{context}");
        assert!(context.contains("src/main.rs"), "{context}");
        assert!(context.contains("[tool_result read_file (ok):"), "{context}");
        assert!(context.contains("fn main()"), "{context}");
    }

    #[test]
    fn effective_compact_max_input_bytes_scales_default_and_honors_overrides() {
        assert_eq!(
            effective_compact_max_input_bytes(DEFAULT_COMPACT_MAX_INPUT_BYTES, 200_000),
            400_000
        );
        assert_eq!(
            effective_compact_max_input_bytes(DEFAULT_COMPACT_MAX_INPUT_BYTES, 1_000_000),
            512 * 1024
        );
        assert_eq!(
            effective_compact_max_input_bytes(DEFAULT_COMPACT_MAX_INPUT_BYTES, 16_000),
            DEFAULT_COMPACT_MAX_INPUT_BYTES
        );
        assert_eq!(effective_compact_max_input_bytes(300, 200_000), 300);
        assert_eq!(effective_compact_max_input_bytes(128 * 1024, 200_000), 128 * 1024);
    }
}
