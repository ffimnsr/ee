//! Orchestrator checkpoints: serializable snapshots and validated restore.
//!
//! An [`OrchestratorCheckpoint`] captures the bounded, secret-conscious state
//! of one session — config, task graph, redacted memory, opaque transcript
//! accounting, budget snapshot, finished subagent outcomes, deterministic id
//! generator counter, and (for recovery checkpoints) a bounded [`ResumeState`]
//! without transcript/tool payloads — so turns can resume safely. Restore is
//! fail-closed: [`OrchestratorCheckpoint::validate`] rejects unsupported
//! schema versions, dangling task references, over-limit or sensitive memory,
//! budget snapshots that do not match the checkpoint config, and resume state
//! that references unknown tasks.  Every restored item is attributed to the
//! checkpoint's provenance through a [`RestoreReport`].

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::budget::BudgetSnapshot;
use crate::config::OrchestratorConfig;
use crate::error::OrchestratorError;
use crate::memory::MemoryStore;
use crate::model::{ModelAdapter, ModelMessage};
use crate::observability::RedactedEvidenceRef;
use crate::policy::PolicyEngine;
use crate::runtime::OrchestratorRuntime;
use crate::sensitive_data::is_secret_like;
use crate::subagent_handoff::SubagentStatus;
use crate::subagents::{SubagentId, SubagentResult};
use crate::tasks::{TaskGraph, TaskId, TaskStatus};
use crate::tools::SideEffectClass;

/// Current checkpoint schema version; restore rejects everything else.
///
/// v5 stores structured generic-subagent handoffs and excludes transcripts,
/// tool arguments, and tool summaries from durable payloads. Earlier checkpoint
/// schemas fail closed and are never migrated silently.
pub const CHECKPOINT_SCHEMA_VERSION: u32 = 6;
/// Maximum opaque context-source labels retained with one checkpoint.
pub const MAX_CHECKPOINT_CONTEXT_SOURCES: usize = 16;
/// Maximum opaque host evidence references retained with one checkpoint.
pub const MAX_CHECKPOINT_EVIDENCE_REFS: usize = 32;
/// Maximum length of opaque checkpoint provenance labels.
pub const MAX_CHECKPOINT_PROVENANCE_LABEL_CHARS: usize = 128;
/// Legacy compatibility cap. Durable summaries retain zero transcript
/// messages regardless of this value.
pub const MAX_TRANSCRIPT_TAIL_MESSAGES: usize = 0;
/// Default provenance label for checkpoints built without an explicit one.
pub const DEFAULT_CHECKPOINT_PROVENANCE: &str = "checkpoint";

/// Deterministic id generator state captured in a checkpoint.
///
/// Restoring a checkpoint replays the generator from the same counter, so two
/// restores of one checkpoint produce identical ids.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct IdGeneratorState {
    next: u64,
}

impl IdGeneratorState {
    /// Creates a fresh generator whose first id is `<prefix>-1`.
    #[must_use]
    pub fn new() -> Self {
        Self { next: 1 }
    }

    /// Allocates the next monotonic id for `prefix`.
    #[must_use]
    pub fn next(&mut self, prefix: &str) -> String {
        let id = format!("{prefix}-{}", self.next);
        self.next += 1;
        id
    }

    /// The next counter value; must be at least 1 in a valid checkpoint.
    #[must_use]
    pub fn next_value(&self) -> u64 {
        self.next
    }

    /// Validates the counter invariant (`next >= 1`).
    pub fn validate(&self) -> Result<(), OrchestratorError> {
        if self.next == 0 {
            return Err(OrchestratorError::InvalidState("id generator counter is zero".into()));
        }
        Ok(())
    }
}

impl Default for IdGeneratorState {
    fn default() -> Self {
        Self::new()
    }
}

/// Opaque accounting for a turn's transcript. Durable checkpoints deliberately
/// retain no user or model message content.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct TranscriptSummary {
    /// Total messages in the source transcript.
    pub message_count: usize,
    /// Total serialized bytes of the source transcript.
    pub total_bytes: usize,
    /// Whether the source transcript contained content omitted from durable state.
    pub truncated: bool,
    /// Compatibility field. Durable checkpoints always persist this as empty.
    #[serde(default)]
    pub tail: Vec<ModelMessage>,
}

impl TranscriptSummary {
    /// Builds a bounded summary from a transcript.
    #[must_use]
    pub fn from_transcript(transcript: &[ModelMessage]) -> Self {
        let total_bytes: usize = transcript
            .iter()
            .map(|message| serde_json::to_string(message).map_or(0, |json| json.len()))
            .sum();
        Self {
            message_count: transcript.len(),
            total_bytes,
            truncated: !transcript.is_empty(),
            tail: Vec::new(),
        }
    }

    /// Total messages in the source transcript.
    #[must_use]
    pub fn message_count(&self) -> usize {
        self.message_count
    }

    /// Total serialized bytes of the source transcript.
    #[must_use]
    pub fn total_bytes(&self) -> usize {
        self.total_bytes
    }

    /// Whether older messages were dropped from `tail`.
    #[must_use]
    pub fn truncated(&self) -> bool {
        self.truncated
    }

    /// Compatibility accessor. Durable checkpoints never retain transcript messages.
    #[must_use]
    pub fn tail(&self) -> &[ModelMessage] {
        &self.tail
    }
}

/// Finished subagent outcomes, keyed by subagent id (the child task id).
///
/// The manager keeps no persistent state, so the checkpoint carries the
/// terminal outcomes; restore validates each id against the task graph.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubagentTreeState {
    subagents: BTreeMap<String, SubagentResult>,
}

impl SubagentTreeState {
    /// Creates an empty tree.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Records a finished subagent outcome; `false` when the id already
    /// exists (duplicate ids are rejected).
    pub fn insert(&mut self, result: SubagentResult) -> bool {
        self.subagents.insert(result.subagent_id.as_str().to_string(), result).is_none()
    }

    /// The recorded outcome for `subagent_id`, if any.
    #[must_use]
    pub fn get(&self, subagent_id: &SubagentId) -> Option<&SubagentResult> {
        self.subagents.get(subagent_id.as_str())
    }

    /// All recorded outcomes in stable id order.
    #[must_use]
    pub fn list(&self) -> Vec<SubagentResult> {
        self.subagents.values().cloned().collect()
    }

    /// Whether the tree is empty.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.subagents.is_empty()
    }

    /// Validates every recorded outcome against the task graph: the id must
    /// match a child task node (present, with a parent) whose status is
    /// terminal, and the result's own id must agree with its key.
    pub fn validate(&self, tasks: &TaskGraph) -> Result<(), OrchestratorError> {
        for (key, result) in &self.subagents {
            if result.subagent_id.as_str() != key {
                return Err(OrchestratorError::InvalidState(format!(
                    "subagent tree key {key} does not match result id {}",
                    result.subagent_id
                )));
            }
            let Some(node) = tasks.get(&TaskId::new(key.clone())) else {
                return Err(OrchestratorError::InvalidState(format!(
                    "subagent tree references unknown child task {key}"
                )));
            };
            if node.parent.is_none() {
                return Err(OrchestratorError::InvalidState(format!(
                    "subagent tree references root task {key}, which is not a child"
                )));
            }
            let expected_status = match node.status {
                TaskStatus::Completed => SubagentStatus::Completed,
                TaskStatus::Failed => SubagentStatus::Failed,
                TaskStatus::Cancelled => SubagentStatus::Cancelled,
                _ => {
                    return Err(OrchestratorError::InvalidState(format!(
                        "subagent tree references non-terminal task {key}"
                    )));
                }
            };
            result.validate_against(key, None, Some(expected_status))?;
        }
        Ok(())
    }
}

/// One completed tool call with its durable result summary, kept for
/// idempotent resume: replaying an identical call after an interruption
/// would re-run a side effect, so resumed turns reuse these results instead.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct CompletedToolCall {
    /// Model-supplied tool-call id.
    pub tool_call_id: String,
    /// Tool name.
    pub tool_name: String,
    /// Exact arguments retained only in volatile state. Durable persistence
    /// replaces this with `null`.
    pub arguments: serde_json::Value,
    /// Opaque SHA-256 fingerprint of tool name and arguments. This survives
    /// persistence to block duplicate side effects without retaining arguments.
    #[serde(default)]
    pub arguments_fingerprint: String,
    /// Whether the call succeeded.
    pub success: bool,
    /// Volatile result summary. Durable persistence clears this field.
    pub summary: String,
    /// Side-effect class, so replays of write/execute calls are blocked.
    pub side_effect_class: SideEffectClass,
}

/// A tool that was in flight when the turn stopped.  Its completion is
/// unknown, so automatic replay is blocked (ambiguous side effect).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct InFlightOperation {
    /// Model-supplied tool-call id.
    pub tool_call_id: String,
    /// Tool name.
    pub tool_name: String,
    /// Opaque SHA-256 fingerprint of tool name and arguments. It identifies an
    /// ambiguous side effect without retaining its arguments.
    #[serde(default)]
    pub arguments_fingerprint: String,
    /// Wall-clock millis when execution started.
    pub started_at_millis: u64,
}

/// Why a recovery checkpoint was persisted. This is lifecycle provenance,
/// not a completion or validation claim.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckpointCaptureOrigin {
    /// Debounced state snapshot after a turn milestone.
    Milestone,
    /// Unconditional snapshot while a turn was interrupted.
    Interruption,
}

/// Bounded, opaque context revisions and source classes associated with one
/// recovery capture. No prompts, excerpts, paths, terminal output, or repo
/// instructions may enter this type.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct CheckpointContextProvenance {
    pub workspace_revision: Option<String>,
    pub buffer_revision: Option<String>,
    pub diagnostics_revision: Option<String>,
    pub checkout_revision: Option<String>,
    pub source_labels: Vec<String>,
}

/// Immutable metadata captured with a recovery checkpoint. Evidence references
/// are opaque host-redacted IDs only; they never turn a restored turn into a
/// verified completion state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct CheckpointCaptureMetadata {
    pub origin: CheckpointCaptureOrigin,
    pub context: CheckpointContextProvenance,
    pub evidence_refs: Vec<RedactedEvidenceRef>,
}

impl Default for CheckpointCaptureMetadata {
    fn default() -> Self {
        Self {
            origin: CheckpointCaptureOrigin::Milestone,
            context: CheckpointContextProvenance::default(),
            evidence_refs: Vec::new(),
        }
    }
}

/// Exact resumable turn state carried by recovery checkpoints.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct ResumeState {
    /// Volatile transcript retained only while the process is alive. Durable
    /// persistence always clears it; a crash resume requires a fresh prompt.
    #[serde(default)]
    pub transcript: Vec<ModelMessage>,
    /// Id of the active root task the resumed turn continues.
    pub active_task_id: String,
    /// Completed tool calls (bounded), reused instead of replayed.
    pub completed_tools: Vec<CompletedToolCall>,
    /// The in-flight operation, when one was interrupted.
    pub in_flight: Option<InFlightOperation>,
    /// How many times this turn has already been resumed.
    pub resumed_count: u32,
    /// Wall-clock millis when the turn first started, for the cumulative
    /// session-timeout cap.
    pub first_started_at_millis: u64,
}

/// Serializable snapshot of one orchestrated session's state.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct OrchestratorCheckpoint {
    /// Checkpoint schema version; must equal [`CHECKPOINT_SCHEMA_VERSION`].
    pub schema_version: u32,
    /// Where this snapshot came from (e.g. `checkpoint`, `session/load`).
    pub provenance: String,
    /// Provider identity that produced the checkpoint (workspace+provider
    /// provenance for crash restore); e.g. `ee-agent-openrouter`.
    pub provider: String,
    /// Wall-clock millis when the checkpoint was captured.
    pub created_at_millis: u64,
    /// Config snapshot; restore rebuilds budget limits from it.
    pub config: OrchestratorConfig,
    /// Active ACP session id.
    pub session_id: String,
    /// Task graph, including its deterministic id counter.
    pub tasks: TaskGraph,
    /// Bounded memory store.
    pub memory: MemoryStore,
    /// Bounded transcript summary.
    pub transcript_summary: TranscriptSummary,
    /// Budget counters at capture time.
    pub budget: BudgetSnapshot,
    /// Finished subagent outcomes.
    pub subagents: SubagentTreeState,
    /// Deterministic id generator state.
    pub id_generator: IdGeneratorState,
    /// Exact resumable turn state; `None` for plain snapshots without
    /// pending work.
    pub resume: Option<ResumeState>,
    /// Bounded lifecycle, context, and evidence provenance for this capture.
    pub capture: CheckpointCaptureMetadata,
}

/// Core snapshot parts shared by every checkpoint constructor.
pub struct CheckpointParts {
    /// Where this snapshot came from.
    pub provenance: String,
    /// Config snapshot.
    pub config: OrchestratorConfig,
    /// Active ACP session id.
    pub session_id: String,
    /// Task graph, including its deterministic id counter.
    pub tasks: TaskGraph,
    /// Bounded memory store.
    pub memory: MemoryStore,
    /// Bounded transcript summary.
    pub transcript_summary: TranscriptSummary,
    /// Budget counters at capture time.
    pub budget: BudgetSnapshot,
    /// Finished subagent outcomes.
    pub subagents: SubagentTreeState,
    /// Deterministic id generator state.
    pub id_generator: IdGeneratorState,
}

/// Recovery-specific parts of a checkpoint.
pub struct CheckpointRecovery {
    /// Provider identity that produced the checkpoint.
    pub provider: String,
    /// Wall-clock millis when the checkpoint was captured.
    pub created_at_millis: u64,
    /// Exact resumable turn state, when present.
    pub resume: Option<ResumeState>,
}

impl OrchestratorCheckpoint {
    /// Builds a checkpoint from its parts, validating everything up front so
    /// invalid state cannot be captured.
    pub fn new(parts: CheckpointParts) -> Result<Self, OrchestratorError> {
        Self::with_recovery(
            parts,
            CheckpointRecovery {
                provider: "unknown".to_string(),
                created_at_millis: current_unix_millis(),
                resume: None,
            },
        )
    }

    /// Builds a checkpoint including recovery state (provider identity,
    /// capture time, and the exact resumable [`ResumeState`]).
    pub fn with_recovery(
        parts: CheckpointParts,
        recovery: CheckpointRecovery,
    ) -> Result<Self, OrchestratorError> {
        Self::with_recovery_metadata(parts, recovery, CheckpointCaptureMetadata::default())
    }

    /// Builds a recovery checkpoint with bounded host-derived provenance.
    /// Callers must provide only opaque revision labels and redacted evidence
    /// IDs; raw prompts, paths, outputs, and repository instructions are not
    /// accepted by this metadata surface.
    pub fn with_recovery_metadata(
        parts: CheckpointParts,
        recovery: CheckpointRecovery,
        capture: CheckpointCaptureMetadata,
    ) -> Result<Self, OrchestratorError> {
        let CheckpointParts {
            provenance,
            config,
            session_id,
            tasks,
            memory,
            transcript_summary,
            budget,
            subagents,
            id_generator,
        } = parts;
        let CheckpointRecovery { provider, created_at_millis, resume } = recovery;
        let checkpoint = Self {
            schema_version: CHECKPOINT_SCHEMA_VERSION,
            provenance,
            provider,
            created_at_millis,
            config,
            session_id,
            tasks,
            memory,
            transcript_summary,
            budget,
            subagents,
            id_generator,
            resume,
            capture,
        };
        checkpoint.validate()?;
        Ok(checkpoint)
    }

    /// The checkpoint schema version.
    #[must_use]
    pub fn schema_version(&self) -> u32 {
        self.schema_version
    }

    /// Fail-closed validation of every stored part: schema version, task
    /// references, id generator, memory limits and sensitivity, budget caps,
    /// and subagent references.
    pub fn validate(&self) -> Result<(), OrchestratorError> {
        if self.schema_version != CHECKPOINT_SCHEMA_VERSION {
            return Err(OrchestratorError::Serialization(format!(
                "unsupported checkpoint schema version {} (expected {CHECKPOINT_SCHEMA_VERSION})",
                self.schema_version
            )));
        }
        self.tasks.validate_references()?;
        self.id_generator.validate()?;
        crate::checkpoint_budget::validate_budget(&self.budget, &self.config)?;
        if self.memory.limit_bytes() != self.config.memory_limit_bytes {
            return Err(OrchestratorError::InvalidState(format!(
                "checkpoint memory limit {} differs from config limit {}",
                self.memory.limit_bytes(),
                self.config.memory_limit_bytes
            )));
        }
        if self.memory.total_bytes() > self.memory.limit_bytes() {
            return Err(OrchestratorError::InvalidState(format!(
                "checkpoint memory holds {} bytes over the {} byte limit",
                self.memory.total_bytes(),
                self.memory.limit_bytes()
            )));
        }
        if self.memory.items().iter().any(|item| item.sensitive) {
            return Err(OrchestratorError::PolicyDenied(
                "checkpoint contains sensitive memory items; refusing restore".into(),
            ));
        }
        self.subagents.validate(&self.tasks)?;
        validate_capture_metadata(&self.capture)?;
        if let Some(resume) = &self.resume {
            if self.tasks.get(&TaskId::new(resume.active_task_id.clone())).is_none() {
                return Err(OrchestratorError::InvalidState(format!(
                    "resume state references unknown active task {}",
                    resume.active_task_id
                )));
            }
            for completed in &resume.completed_tools {
                if completed.tool_call_id.is_empty() {
                    return Err(OrchestratorError::InvalidState(
                        "resume state holds a completed tool call with an empty id".into(),
                    ));
                }
            }
            if let Some(in_flight) = &resume.in_flight
                && in_flight.tool_call_id.is_empty()
            {
                return Err(OrchestratorError::InvalidState(
                    "resume state holds an in-flight operation with an empty id".into(),
                ));
            }
        }
        Ok(())
    }

    /// Produces the bounded redacted form accepted by durable stores. Volatile
    /// transcript/tool data is removed; side-effect fingerprints remain.
    pub(crate) fn persistence_safe_copy(&self) -> Result<Self, OrchestratorError> {
        self.validate()?;
        let mut checkpoint = self.clone();
        checkpoint.transcript_summary.tail.clear();
        if let Some(resume) = &mut checkpoint.resume {
            resume.transcript.clear();
            for completed in &mut resume.completed_tools {
                completed.arguments_fingerprint =
                    tool_call_fingerprint(&completed.tool_name, &completed.arguments)?;
                completed.arguments = serde_json::Value::Null;
                completed.summary.clear();
            }
            if let Some(in_flight) = &resume.in_flight
                && in_flight.arguments_fingerprint.is_empty()
            {
                return Err(OrchestratorError::InvalidState(
                    "in-flight operation has no side-effect fingerprint; refusing durable persistence"
                        .into(),
                ));
            }
        }
        redact_persisted_strings(&mut checkpoint)?;
        checkpoint.validate()?;
        Ok(checkpoint)
    }

    /// Restores the runtime and reports every restored item with its
    /// provenance.  The runtime rebuilds its stores from this checkpoint;
    /// `model` and `policy` come from the caller (never persisted).
    pub fn restore_runtime(
        &self,
        model: std::sync::Arc<dyn ModelAdapter>,
        policy: PolicyEngine,
    ) -> Result<(OrchestratorRuntime, RestoreReport), OrchestratorError> {
        self.validate()?;
        let runtime = OrchestratorRuntime::from_validated_checkpoint(
            self,
            std::sync::Arc::new(crate::model_registry::ModelRegistry::single(model)),
            policy,
        )?;
        let report = RestoreReport {
            provenance: self.provenance.clone(),
            capture: self.capture.clone(),
            restored_tasks: self.tasks.list().into_iter().map(|task| task.id).collect(),
            restored_memory_items: self.memory.items().to_vec(),
        };
        Ok((runtime, report))
    }
}

/// Opaque stable identity for a side-effect request. The hash covers both
/// tool name and canonical JSON arguments and never exposes their contents.
pub(crate) fn tool_call_fingerprint(
    tool_name: &str,
    arguments: &serde_json::Value,
) -> Result<String, OrchestratorError> {
    let arguments = serde_json::to_vec(arguments).map_err(|error| {
        OrchestratorError::Serialization(format!("tool arguments cannot be fingerprinted: {error}"))
    })?;
    let mut hasher = Sha256::new();
    hasher.update(tool_name.as_bytes());
    hasher.update([0]);
    hasher.update(arguments);
    Ok(hasher.finalize().iter().map(|byte| format!("{byte:02x}")).collect())
}

fn redact_persisted_strings(
    checkpoint: &mut OrchestratorCheckpoint,
) -> Result<(), OrchestratorError> {
    let mut value = serde_json::to_value(&*checkpoint).map_err(|error| {
        OrchestratorError::Serialization(format!(
            "checkpoint persistence redaction failed: {error}"
        ))
    })?;
    redact_value_strings(&mut value, None);
    *checkpoint = serde_json::from_value(value).map_err(|error| {
        OrchestratorError::Serialization(format!(
            "checkpoint persistence redaction failed: {error}"
        ))
    })?;
    Ok(())
}

fn redact_value_strings(value: &mut serde_json::Value, field: Option<&str>) {
    const IDENTITY_FIELDS: &[&str] = &[
        "active_task_id",
        "arguments_fingerprint",
        "dependencies",
        "id",
        "parent",
        "provider",
        "session_id",
        "tool_call_id",
        "tool_name",
    ];
    match value {
        serde_json::Value::String(text)
            if !field.is_some_and(|name| IDENTITY_FIELDS.contains(&name)) =>
        {
            *text = crate::sensitive_data::redact(text);
        }
        serde_json::Value::Array(items) => {
            for item in items {
                redact_value_strings(item, field);
            }
        }
        serde_json::Value::Object(fields) => {
            for (name, item) in fields {
                redact_value_strings(item, Some(name));
            }
        }
        _ => {}
    }
}

fn validate_capture_metadata(
    metadata: &CheckpointCaptureMetadata,
) -> Result<(), OrchestratorError> {
    if metadata.context.source_labels.len() > MAX_CHECKPOINT_CONTEXT_SOURCES {
        return Err(OrchestratorError::Serialization(format!(
            "checkpoint has more than {MAX_CHECKPOINT_CONTEXT_SOURCES} context source labels"
        )));
    }
    if metadata.evidence_refs.len() > MAX_CHECKPOINT_EVIDENCE_REFS {
        return Err(OrchestratorError::Serialization(format!(
            "checkpoint has more than {MAX_CHECKPOINT_EVIDENCE_REFS} evidence references"
        )));
    }
    let revisions = [
        metadata.context.workspace_revision.as_deref(),
        metadata.context.buffer_revision.as_deref(),
        metadata.context.diagnostics_revision.as_deref(),
        metadata.context.checkout_revision.as_deref(),
    ];
    for label in
        revisions.into_iter().flatten().chain(
            metadata.context.source_labels.iter().map(String::as_str).chain(
                metadata.evidence_refs.iter().map(|reference| reference.artifact_id.as_str()),
            ),
        )
    {
        if !is_opaque_checkpoint_label(label) {
            return Err(OrchestratorError::PolicyDenied(
                "checkpoint capture metadata contains a non-opaque or secret-like label".into(),
            ));
        }
    }
    Ok(())
}

fn is_opaque_checkpoint_label(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= MAX_CHECKPOINT_PROVENANCE_LABEL_CHARS
        && !is_secret_like(value)
        && value.chars().all(|character| {
            character.is_ascii_alphanumeric() || matches!(character, '-' | '_' | '.')
        })
}

/// Current wall-clock time in Unix milliseconds (checkpoint timestamps).
#[must_use]
pub fn current_unix_millis() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |duration| duration.as_millis() as u64)
}

/// Provenance-attributed summary of what a restore rebuilt.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct RestoreReport {
    /// Where the restored items came from.
    pub provenance: String,
    /// Bounded capture lifecycle/context/evidence provenance. This remains
    /// insufficient to claim verified completion after restore.
    pub capture: CheckpointCaptureMetadata,
    /// Task ids restored from the checkpoint, in stable order.
    pub restored_tasks: Vec<TaskId>,
    /// Memory items restored from the checkpoint (all non-sensitive).
    pub restored_memory_items: Vec<crate::memory::MemoryItem>,
}

#[cfg(test)]
mod tests;
