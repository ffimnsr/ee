//! ACP provider adapter: wraps [`OrchestratorRuntime`] behind the framework's
//! [`AgentProvider`] trait.
//!
//! Agent binaries can serve ACP either framework-only (provider implements
//! [`AgentProvider`] directly) or orchestration-backed: build an
//! [`OrchestratorProvider`] with a [`ModelAdapter`] and the framework owns
//! JSON-RPC dispatch while the orchestrator owns the model–tool loop.  The
//! adapter is provider-neutral — no OpenRouter or other backend code lives
//! here.
//!
//! Session lifecycle:
//! - `session/new` creates a fresh [`OrchestratorRuntime`] per session, so
//!   task graph, memory, and budget state are isolated per session.  MCP
//!   server entries are validated into redacted descriptors and retained per
//!   session (Phase 12).
//! - `session/load` restores a previously persisted (serialized) task graph
//!   and memory store when the adapter still holds them.
//! - `session/prompt` registers the session's MCP tools from the one
//!   long-lived `McpSessionManager` (connect once, refresh tools per turn,
//!   keep server state, close on `session/close` — see [`crate::mcp`]), then
//!   delegates to [`OrchestratorRuntime::run_turn`]; the framework's
//!   cancellation watch is passed through unchanged, so `session/cancel` and
//!   `session/close` stop the active turn.
//! - `session/close` serializes the session's task/memory state (for a later
//!   `session/load`) and drops the runtime.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

mod agent_command;
mod auto_compact;
mod bootstrap;
mod command_template;
mod mcp_cargo_check;
mod reasoning_config;
mod session_fork;
mod session_identity;
mod session_mcp;
mod session_transfer_command;
mod transcript_plane;
mod turn_diff_query;

pub use reasoning_config::ReasoningEffortControl;

use ee_agent_acp_server::{
    AgentProvider, ClientBridge, ForkSessionContext, LoadSessionContext, NewSessionContext,
    PromptContext, PromptResult, ProviderError, ProviderFuture, SessionInit,
    SetConfigOptionContext, SetModeContext, SetModelContext, UpdateSink,
};
use ee_agent_protocol::{
    ADOPT_COMMAND_NAME, AgentCapabilities, AvailableCommand, BRANCH_COMMAND_NAME,
    COMPACT_COMMAND_NAME, ContentBlock, ContentChunk, DIFF_COMMAND_NAME, DISCARD_COMMAND_NAME,
    EXPORT_SESSION_COMMAND_NAME, FINAL_RESPONSE_MESSAGE_ID_PREFIX, HARNESS_COMMAND_NAME,
    IMPORT_SESSION_COMMAND_NAME, Implementation, MessageId, PRIMARY_AGENT_COMMAND_NAME,
    RALPH_COMMAND_NAME, REFLECT_COMMAND_NAME, REVERT_COMMAND_NAME, SessionConfigOption,
    SessionConfigOptionCategory, SessionConfigSelectOption, SessionId, SessionMode, SessionModeId,
    SessionModeState, SessionUpdate, StopReason, TextContent, UsageUpdate, adopt_available_command,
    branch_available_command, compact_available_command, diff_available_command,
    discard_available_command, export_session_available_command, harness_available_command,
    import_session_available_command, is_resume_command, parse_slash_command,
    primary_agent_available_command, ralph_available_command, reflect_available_command,
    resume_available_command, revert_available_command,
};
use serde::{Deserialize, Serialize};
use tokio::sync::watch;

use crate::checkpoint_store::CheckpointStore;
use crate::config::OrchestratorConfig;
use crate::final_response::FinalResponse;
use crate::mcp::{McpBackedTool, McpDiscoveryDiagnostic, McpServerDescriptor, McpSessionManager};
#[cfg(test)]
use crate::memory::MemoryStore;
use crate::model::{ModelAdapter, ModelMessage, ModelRole};
use crate::observability::{
    TelemetryAttribution, TelemetryConfig, TelemetryRecorder, TelemetrySummary, TelemetryTransport,
    TelemetryTurnOutcome, TelemetryVersionLabels, ToolFailureReason, WaterfallFinish,
    WaterfallOutcome, WaterfallStage,
};
use crate::policy::{PolicyEngine, ToolPolicy};
use crate::prompt::{
    AgentIdentity, HostApprovalCapability, PromptBundle, PromptInputs, PromptPreset,
    RemoteInstructionFetcher, SandboxMode, WorkspaceMessage,
};
use crate::runtime::{
    OrchestratorRuntime, StrategicRecoveryContext, StrategicRecoveryTurn, StrategicTurnOutcome,
};
use crate::session_store::SessionStateStore;
use crate::strategy::StrategicInput;
#[cfg(test)]
use crate::tasks::TaskGraph;
use crate::validation::WorkspaceValidationConfig;

/// Default implementation name advertised in `initialize` responses.
pub const DEFAULT_IMPLEMENTATION_NAME: &str = "ee-agent-orchestrator";
/// Title used when the implementation metadata is left at its default.
pub const DEFAULT_IMPLEMENTATION_TITLE: &str = "Agent Orchestrator";
/// Prefix of provider-generated session ids (`session-1`, `session-2`, ...).
pub const SESSION_ID_PREFIX: &str = "session";

/// Adapter configuration: the orchestrator knobs plus the ACP implementation
/// metadata advertised in `initialize` responses.
#[derive(Debug, Clone)]
pub struct OrchestratorProviderConfig {
    /// Orchestrator loop, tool, subagent, budget, and timeout knobs.
    pub orchestrator: OrchestratorConfig,
    /// ACP implementation metadata returned by [`AgentProvider::info`].
    pub implementation: Implementation,
    /// Optional root for durable normal-session snapshots. This is separate
    /// from recovery checkpoints, which represent interrupted turns only.
    pub session_state_dir: Option<std::path::PathBuf>,
    /// Optional durable root for the append-only session log. When set, model
    /// request records and content-addressed message bodies are written under
    /// `<dir>/session-log`; `None` keeps the log in memory for this process.
    /// This is opt-in because message bodies contain full local content.
    pub session_log_dir: Option<std::path::PathBuf>,
    /// Maximum serialized bytes retained for one normal-session snapshot.
    pub max_session_state_bytes: usize,
    /// Trusted validation declarations supplied by server configuration. Repository
    /// instructions and ACP prompts cannot introduce executable commands here.
    pub validation_workspace: WorkspaceValidationConfig,
    /// Privacy-safe local telemetry retention. Disabled by default; this never
    /// enables network delivery or automatic persistence.
    pub telemetry: TelemetryConfig,
    /// Opaque version labels attached to locally retained telemetry records.
    pub telemetry_attribution: TelemetryAttribution,
    /// Provider-declared reasoning-effort choices advertised as an ACP
    /// `effort` session config option. `None` advertises nothing, so agents
    /// without a reasoning field never show a dead selector.
    pub reasoning_effort: Option<ReasoningEffortControl>,
    /// Extra slash commands advertised by the provider instance that owns this
    /// wrapper. The orchestrator keeps their advertisement stable across
    /// session creation and command-list refreshes; prompt execution stays in
    /// the provider crate.
    pub additional_commands: Vec<AvailableCommand>,
    /// Network client for configured remote instruction URLs.
    ///
    /// The orchestrator holds no HTTP client; a provider binary injects one.
    /// `None` keeps remote instructions disabled even when URLs are configured.
    pub remote_instruction_fetcher: Option<RemoteInstructionFetcher>,
}

impl Default for OrchestratorProviderConfig {
    fn default() -> Self {
        Self {
            orchestrator: OrchestratorConfig::default(),
            implementation: Implementation::new(
                DEFAULT_IMPLEMENTATION_NAME,
                env!("CARGO_PKG_VERSION"),
            )
            .title(DEFAULT_IMPLEMENTATION_TITLE),
            session_state_dir: None,
            session_log_dir: None,
            max_session_state_bytes: crate::config::DEFAULT_MAX_CHECKPOINT_BYTES,
            validation_workspace: WorkspaceValidationConfig::default(),
            telemetry: TelemetryConfig::default(),
            telemetry_attribution: default_telemetry_attribution(),
            reasoning_effort: None,
            additional_commands: Vec::new(),
            remote_instruction_fetcher: None,
        }
    }
}

/// One live session's orchestrator runtime and immutable session facts.
struct SessionRuntime {
    runtime: Arc<OrchestratorRuntime>,
    /// Workspace used to scope durable state and avoid cross-workspace loads.
    workspace: std::path::PathBuf,
    /// Sorted, deduplicated workspace roots reported in the runtime context.
    workspace_roots: Vec<std::path::PathBuf>,
    /// Provider label used by the deployment persona prefix.
    provider_label: String,
    /// Model label used by the deployment persona prefix.
    model_label: String,
    /// Current ACP mode, kept in provider state so its policy and prompt
    /// instructions remain aligned with framework session state.
    mode: SessionModeId,
    /// Validated, secret-redacted MCP server descriptors from `session/new`.
    mcp_servers: Vec<McpServerDescriptor>,
    /// Bumped whenever `mcp_servers` is replaced so the long-lived MCP
    /// manager is rebuilt only when the session's server set changes.
    mcp_generation: u64,
    /// The session's long-lived MCP manager (shared across prompt turns).
    mcp_state: Arc<tokio::sync::Mutex<Option<session_mcp::SessionMcp>>>,
    /// Memory-bounded conversation log (user prompts + agent text chunks as
    /// the client saw them), persisted on close and replayed by
    /// `session/load` (ACP v1 conversation replay).
    conversation: Arc<Mutex<Vec<ConversationMessage>>>,
    /// Bounded normalized model-visible transcript (user/assistant text, tool
    /// calls, and tool results) retained across prompts so compaction and the
    /// next turn see real provenance instead of a text-only tail.
    model_transcript: Arc<Mutex<Vec<ModelMessage>>>,
    /// Durable session-log message ids aligned with `model_transcript`, passed
    /// back into `TurnSystemContext::history_ids` so prior history is never
    /// re-logged on subsequent turns.
    model_transcript_ids: Arc<Mutex<Vec<Option<String>>>>,
    /// Configured remote instruction messages, fetched once per session on the
    /// first turn. `None` means "not fetched yet"; an empty vector is a
    /// completed fetch that produced nothing.
    remote_instructions: Arc<Mutex<Option<Vec<WorkspaceMessage>>>>,
}

impl SessionRuntime {
    /// Builds one session entry with empty conversation and transcript planes.
    ///
    /// Session construction repeats at four sites; grouping the empty planes
    /// here keeps each site to its own facts and leaves no field unset.
    pub(super) fn new(
        runtime: Arc<OrchestratorRuntime>,
        workspace: std::path::PathBuf,
        workspace_roots: Vec<std::path::PathBuf>,
        labels: (String, String),
        mode: SessionModeId,
        mcp_servers: Vec<McpServerDescriptor>,
    ) -> Self {
        let (provider_label, model_label) = labels;
        Self {
            runtime,
            workspace,
            workspace_roots,
            provider_label,
            model_label,
            mode,
            mcp_servers,
            mcp_generation: 0,
            mcp_state: Arc::new(tokio::sync::Mutex::new(None)),
            conversation: Arc::new(Mutex::new(Vec::new())),
            model_transcript: Arc::new(Mutex::new(Vec::new())),
            model_transcript_ids: Arc::new(Mutex::new(Vec::new())),
            remote_instructions: Arc::new(Mutex::new(None)),
        }
    }

    /// Replaces the session's MCP server set and invalidates the long-lived
    /// manager so the next prompt reconnects with the new configuration.
    pub(super) fn set_mcp_servers(&mut self, mcp_servers: Vec<McpServerDescriptor>) {
        self.mcp_servers = mcp_servers;
        self.mcp_generation = self.mcp_generation.wrapping_add(1);
    }

    /// The current MCP descriptor generation.
    pub(super) fn mcp_generation(&self) -> u64 {
        self.mcp_generation
    }

    /// The session-scoped MCP manager slot.
    pub(super) fn mcp_state(&self) -> Arc<tokio::sync::Mutex<Option<session_mcp::SessionMcp>>> {
        Arc::clone(&self.mcp_state)
    }

    /// Closes the session's long-lived MCP connections, if any.
    pub(super) async fn shutdown_mcp(&self) {
        let current = self.mcp_state.lock().await.take();
        if let Some(current) = current {
            current.manager.shutdown().await;
        }
    }
}

/// One recorded conversation message for `session/load` replay.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct ConversationMessage {
    role: ConversationRole,
    text: String,
}

/// Who produced a recorded conversation message.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[allow(clippy::enum_variant_names)]
enum ConversationRole {
    User,
    Agent,
    /// Host-derived terminal completion report. Kept distinct from streamed
    /// model text so replay cannot turn it into unsupported model prose.
    FinalResponse,
}

const CONVERSATION_MAX_MESSAGES: usize = 256;
const MODEL_TRANSCRIPT_MAX_BYTES: usize = 1024 * 1024;

const ASK_MODE_ID: &str = "ask";
const WRITE_MODE_ID: &str = "write";
const PLAN_MODE_ID: &str = "plan";
const PLAN_PAYLOAD_MARKER: &str = "<!-- ee-plan";

fn default_telemetry_attribution() -> TelemetryAttribution {
    TelemetryAttribution::new(
        TelemetryVersionLabels {
            provider_version: "ee-acp".into(),
            model_version: "default".into(),
            prompt_version: "acp-v1".into(),
            manifest_version: "mcp-v1".into(),
            schema_version: "telemetry-v1".into(),
            policy_version: "policy-v1".into(),
            routing_version: "orchestrator-v1".into(),
        },
        TelemetryTransport::Acp,
    )
    .expect("built-in telemetry attribution is valid")
}

fn default_session_mode() -> SessionModeId {
    SessionModeId::new(ASK_MODE_ID)
}

/// Emits typed, evidence-derived completion on the existing ACP text-update
/// surface. No ACP request or response schema changes; a unique message id
/// lets the host pane retain this terminal state separately from model prose.
fn emit_final_response(
    sink: &UpdateSink,
    final_response: &FinalResponse,
    next_final_response: &AtomicU64,
) -> Result<(), ProviderError> {
    let id = next_final_response.fetch_add(1, Ordering::Relaxed);
    sink.agent_message_chunk(
        format!("{FINAL_RESPONSE_MESSAGE_ID_PREFIX}{id}"),
        final_response.to_string(),
    )
    .map_err(|error| {
        ProviderError::BackendFailure(format!("failed to emit final response: {error}"))
    })
}

/// One turn's telemetry inputs, grouped so the recorder call stays readable.
struct ProviderTelemetryTurn<'a> {
    turn_id: &'a str,
    started_at: Instant,
    events: &'a [crate::events::OrchestratorEvent],
    outcome: TelemetryTurnOutcome,
    terminal_state: Option<crate::completion::CompletionState>,
    evidence_ids: Vec<String>,
    /// Provider-reported turn usage, when the ACP result carried it.
    usage: Option<&'a ee_agent_protocol::Usage>,
}

fn finish_provider_telemetry(
    recorder: &Arc<Mutex<TelemetryRecorder>>,
    turn: ProviderTelemetryTurn<'_>,
) {
    let ProviderTelemetryTurn {
        turn_id,
        started_at,
        events,
        outcome,
        terminal_state,
        evidence_ids,
        usage,
    } = turn;
    let mut recorder = recorder.lock().expect("telemetry recorder poisoned");
    let elapsed_ms = started_at.elapsed().as_millis().min(u128::from(u64::MAX)) as u64;
    let mut operation_id = 1_u64;
    let mut model_calls = 0_u64;
    let mut tool_calls = 0_u64;
    let mut approval_count = 0_u64;
    let mut retry_count = 0_u64;
    let mut repair_count = 0_u64;
    let mut recovery_count = 0_u64;
    let mut validation_count = 0_u64;
    for event in events {
        match event {
            crate::events::OrchestratorEvent::ModelRequested { .. } => model_calls += 1,
            crate::events::OrchestratorEvent::ToolFinished { tool_name, success, .. } => {
                tool_calls += 1;
                let stage = if crate::strategy::is_validation_tool_name(tool_name) {
                    validation_count += 1;
                    WaterfallStage::Validation
                } else {
                    WaterfallStage::ToolExecution
                };
                let _ = recorder.record_started(
                    turn_id,
                    elapsed_ms,
                    stage,
                    operation_id,
                    Some(tool_name),
                );
                let _ = recorder.record_finished(
                    turn_id,
                    WaterfallFinish {
                        elapsed_ms,
                        stage,
                        operation_id,
                        outcome: if *success {
                            WaterfallOutcome::Succeeded
                        } else {
                            WaterfallOutcome::Failed
                        },
                        tool_failure: (!success).then_some(ToolFailureReason::InternalError),
                        tool_name: Some(tool_name.clone()),
                    },
                );
                operation_id += 1;
            }
            crate::events::OrchestratorEvent::ApprovalRequested { tool_name, .. } => {
                approval_count += 1;
                let _ = recorder.record_started(
                    turn_id,
                    elapsed_ms,
                    WaterfallStage::Approval,
                    operation_id,
                    Some(tool_name),
                );
                let _ = recorder.record_finished(
                    turn_id,
                    WaterfallFinish {
                        elapsed_ms,
                        stage: WaterfallStage::Approval,
                        operation_id,
                        outcome: WaterfallOutcome::Succeeded,
                        tool_failure: None,
                        tool_name: Some(tool_name.clone()),
                    },
                );
                operation_id += 1;
            }
            crate::events::OrchestratorEvent::RetryScheduled { tool_name, .. } => {
                retry_count += 1;
                let _ = recorder.record_started(
                    turn_id,
                    elapsed_ms,
                    WaterfallStage::Retry,
                    operation_id,
                    Some(tool_name),
                );
                let _ = recorder.record_finished(
                    turn_id,
                    WaterfallFinish {
                        elapsed_ms,
                        stage: WaterfallStage::Retry,
                        operation_id,
                        outcome: WaterfallOutcome::Succeeded,
                        tool_failure: None,
                        tool_name: Some(tool_name.clone()),
                    },
                );
                operation_id += 1;
            }
            crate::events::OrchestratorEvent::CheckpointSaved { .. }
            | crate::events::OrchestratorEvent::TurnInterrupted { .. }
            | crate::events::OrchestratorEvent::TurnResumed { .. }
            | crate::events::OrchestratorEvent::RepairStarted { .. }
            | crate::events::OrchestratorEvent::RepairStopped { .. } => {
                match event {
                    crate::events::OrchestratorEvent::RepairStarted { .. }
                    | crate::events::OrchestratorEvent::RepairStopped { .. } => repair_count += 1,
                    _ => recovery_count += 1,
                }
                let _ = recorder.record_started(
                    turn_id,
                    elapsed_ms,
                    WaterfallStage::Recovery,
                    operation_id,
                    None,
                );
                let _ = recorder.record_finished(
                    turn_id,
                    WaterfallFinish {
                        elapsed_ms,
                        stage: WaterfallStage::Recovery,
                        operation_id,
                        outcome: WaterfallOutcome::Succeeded,
                        tool_failure: None,
                        tool_name: None,
                    },
                );
                operation_id += 1;
            }
            _ => {}
        }
    }
    for _ in 0..model_calls {
        let _ = recorder.record_started(
            turn_id,
            elapsed_ms,
            WaterfallStage::ModelCall,
            operation_id,
            None,
        );
        let _ = recorder.record_finished(
            turn_id,
            WaterfallFinish {
                elapsed_ms,
                stage: WaterfallStage::ModelCall,
                operation_id,
                outcome: WaterfallOutcome::Succeeded,
                tool_failure: None,
                tool_name: None,
            },
        );
        operation_id += 1;
    }
    // Exact host approval outcomes remain host-owned and are never inferred.
    let evidence_artifacts = if outcome == TelemetryTurnOutcome::Failed {
        evidence_ids
            .into_iter()
            .filter_map(|id| crate::observability::RedactedEvidenceRef::new(id).ok())
            .collect()
    } else {
        Vec::new()
    };
    let _ = recorder.finish_turn_with_terminal_state(
        turn_id,
        outcome,
        terminal_state,
        TelemetrySummary {
            latency_ms: elapsed_ms,
            approval_count,
            retry_count,
            repair_count,
            recovery_count,
            validation_count,
            tool_calls,
            model_calls,
            cached_input_tokens: usage.and_then(|usage| usage.cached_read_tokens).unwrap_or(0),
            cache_creation_input_tokens: usage
                .and_then(|usage| usage.cached_write_tokens)
                .unwrap_or(0),
            estimated_cost_microusd: 0,
            ..TelemetrySummary::default()
        },
        None,
        evidence_artifacts,
    );
}

fn session_modes(current_mode: SessionModeId) -> SessionModeState {
    let mut modes = SessionModeState::new(
        ASK_MODE_ID,
        vec![
            SessionMode::new(ASK_MODE_ID, "Ask"),
            SessionMode::new(WRITE_MODE_ID, "Write"),
            SessionMode::new(PLAN_MODE_ID, "Plan"),
        ],
    );
    modes.current_mode_id = current_mode;
    modes
}

/// Standard ACP `mode` config option id.
pub(super) const MODE_CONFIG_ID: &str = "mode";

/// Standard ACP `model` config option id.
pub(super) const MODEL_CONFIG_ID: &str = "model";

/// Standard ACP `mode` config option for one current mode.
///
/// Advertised alongside the legacy v1 `modes` state so built-in and external
/// agents share one `/mode` path on v1 and v2.  ACP v2 dropped `session/set_mode`
/// and carries modes as an ordinary config option instead.
pub(super) fn mode_config_option(current_mode: &SessionModeId) -> SessionConfigOption {
    let choices = session_modes(current_mode.clone())
        .available_modes
        .into_iter()
        .map(|mode| SessionConfigSelectOption::new(mode.id.0.to_string(), mode.name))
        .collect::<Vec<_>>();
    SessionConfigOption::select(MODE_CONFIG_ID, "Mode", current_mode.0.to_string(), choices)
        .category(SessionConfigOptionCategory::Mode)
}

/// Appends the standard `mode` and `model` config options to any existing
/// options.
///
/// `current_model` is the registry route id; an unknown route falls back to
/// the first enabled model so the advertised current value is always valid.
pub(super) fn config_options_with_session(
    options: Option<Vec<SessionConfigOption>>,
    current_mode: &SessionModeId,
    models: &[crate::model_registry::ModelInfo],
    current_model: &str,
) -> Option<Vec<SessionConfigOption>> {
    let mut options = options.unwrap_or_default();
    options.push(mode_config_option(current_mode));
    if let Some(model) = model_config_option(models, current_model) {
        options.push(model);
    }
    Some(options)
}

/// Standard ACP `model` config option for the enabled registry routes.
///
/// Returns `None` when the provider advertises no enabled model, so an agent
/// without a model surface never shows an empty picker.
pub(super) fn model_config_option(
    models: &[crate::model_registry::ModelInfo],
    current_model: &str,
) -> Option<SessionConfigOption> {
    let enabled = models.iter().filter(|model| model.enabled).collect::<Vec<_>>();
    if enabled.is_empty() {
        return None;
    }
    let choices = enabled
        .iter()
        .map(|model| {
            SessionConfigSelectOption::new(
                model.id.clone(),
                model.display_name.clone().unwrap_or_else(|| model.identity.display_name.clone()),
            )
        })
        .collect::<Vec<_>>();
    let current = enabled
        .iter()
        .find(|model| model.id == current_model)
        .map_or_else(|| enabled[0].id.clone(), |model| model.id.clone());
    Some(
        SessionConfigOption::select("model", "Model", current, choices)
            .category(SessionConfigOptionCategory::Model),
    )
}

/// Effective tool policy for one advertised session mode.
///
/// `ask` and `plan` intentionally share this read-only policy; `plan` only
/// adds planning behavior in `prompt`. `write` preserves the base policy.
fn mode_policy(base: &PolicyEngine, mode: &SessionModeId) -> Result<PolicyEngine, ProviderError> {
    let mut policy: ToolPolicy = base.policy().clone();
    match mode.to_string().as_str() {
        ASK_MODE_ID => {
            policy.allow_read = true;
            policy.allow_write = false;
            policy.allow_execute = false;
            policy.allow_delegate = false;
            policy.allow_host_approved_side_effects = false;
        }
        PLAN_MODE_ID => {
            policy.allow_read = true;
            policy.allow_write = false;
            policy.allow_execute = false;
            policy.allow_delegate = false;
            policy.allow_host_approved_side_effects = false;
        }
        WRITE_MODE_ID => {}
        _ => {
            return Err(ProviderError::InvalidRequest(format!("unsupported session mode: {mode}")));
        }
    }
    let read_only = matches!(mode.to_string().as_str(), ASK_MODE_ID | PLAN_MODE_ID);
    Ok(PolicyEngine::new(policy).with_read_only_mode(read_only))
}

fn parse_plan_items(response: &str) -> Result<Vec<crate::plan_compiler::PlanInput>, ProviderError> {
    let (_, payload) = response.split_once(PLAN_PAYLOAD_MARKER).ok_or_else(|| {
        ProviderError::BackendFailure(
            "plan mode response omitted required <!-- ee-plan ... --> payload".to_string(),
        )
    })?;
    let (payload, _) = payload.split_once("-->").ok_or_else(|| {
        ProviderError::BackendFailure(
            "plan mode payload is missing its closing --> marker".to_string(),
        )
    })?;
    let items: Vec<crate::plan_compiler::PlanInput> = serde_json::from_str(payload.trim())
        .map_err(|error| {
            ProviderError::BackendFailure(format!(
                "plan mode payload is not valid plan JSON: {error}"
            ))
        })?;
    if items.is_empty() {
        return Err(ProviderError::BackendFailure(
            "plan mode payload must contain at least one task".to_string(),
        ));
    }
    Ok(items)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PersistedSession {
    #[serde(default = "default_session_mode")]
    mode: SessionModeId,
    /// Model registry id selected by a mid-session switch, when one was made.
    #[serde(default)]
    model_id: Option<String>,
    /// Selected user-defined primary agent, when one was active.
    #[serde(default)]
    agent: Option<String>,
    /// Runtime reasoning-effort override, when the client selected one.
    #[serde(default)]
    reasoning_effort: Option<String>,
}

/// ACP provider adapter around [`OrchestratorRuntime`].
///
/// Generic over the injected [`ModelAdapter`].  Instances are cheap to clone
/// (all state is shared behind `Arc`), so providers can keep a probe handle
/// alongside the one handed to the framework server.
pub struct OrchestratorProvider {
    config: OrchestratorProviderConfig,
    models: Arc<crate::model_registry::ModelRegistry>,
    policy: PolicyEngine,
    /// Agent plugin host shared by every session (process-scoped).
    plugins: Arc<crate::plugin_runtime::AgentPluginHost>,
    sessions: Arc<Mutex<HashMap<String, SessionRuntime>>>,
    persisted: Arc<Mutex<HashMap<String, PersistedSession>>>,
    session_store: Arc<SessionStateStore>,
    next_session: Arc<AtomicU64>,
    /// Unique final-response message ids across sessions and turns.
    next_final_response: Arc<AtomicU64>,
    /// User-controlled, local-only per-turn telemetry. Never session-persisted.
    telemetry: Arc<Mutex<TelemetryRecorder>>,
    /// Opaque telemetry IDs independent of ACP session/task identifiers.
    next_telemetry_turn: Arc<AtomicU64>,
}

impl Clone for OrchestratorProvider {
    fn clone(&self) -> Self {
        Self {
            config: self.config.clone(),
            models: self.models.clone(),
            policy: self.policy.clone(),
            plugins: self.plugins.clone(),
            sessions: self.sessions.clone(),
            persisted: self.persisted.clone(),
            session_store: self.session_store.clone(),
            next_session: self.next_session.clone(),
            next_final_response: self.next_final_response.clone(),
            telemetry: self.telemetry.clone(),
            next_telemetry_turn: self.next_telemetry_turn.clone(),
        }
    }
}

mod adopt_command;
mod agent_impl;
mod branch_command;
mod builder;
mod checkpoint_command;
mod conversation;
mod harness_command;
mod prompt_bundle;
mod ralph_command;
mod reflect_command;
mod snapshot_command;

#[cfg(test)]
mod tests;
