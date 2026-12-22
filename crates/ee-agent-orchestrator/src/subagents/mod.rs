//! Subagent delegation: logical in-process workers.
//!
//! Subagents are not OS processes; they are reduced `LoopEngine` runs over
//! the shared tool registry, with a scoped role (name, instructions, allowed
//! tool classes, iteration cap, optional model selection), a child task node
//! in the task graph, and a bounded structured handoff returned to the parent. The
//! `SubagentManager` supervises every child: it runs deterministic delegation
//! admission (duplicate-work, write-scope, depth, and aggregate budget
//! preflight plus live write-scope locks), enforces the configured depth and
//! parallelism limits, propagates cancellation from parent to children, and
//! merges child memory items (never sensitive ones) into the parent store —
//! after the child handoff's citations were verified against its execution
//! evidence, and only when the child completed.  Failed, cancelled, and
//! unverified child output is quarantined instead of merged.  Verified
//! structured findings feed root reconciliation and block final synthesis until
//! contradictory keys are explicitly resolved.  The built-in `delegate_task`
//! tool exposes delegation to the model; the built-in role library lives in
//! [`crate::subagent_roles`].
//!
//! Model selection: the manager resolves the child adapter through the
//! shared [`ModelRegistry`] before the child task node exists — a role's
//! explicit `model` id wins, followed by configured role routing, the parent
//! loop's adapter id, then the registry default. Unknown ids are rejected with
//! a deterministic error and never create a node. The selected id is recorded
//! on the child task, in the `SubagentStarted` event, and in the child's
//! `ModelRequest` diagnostic metadata; the advertised model list is exposed
//! to the delegating model through `ModelRequest` and the `delegate_task`
//! schema.

pub(crate) use std::fmt;
pub(crate) use std::path::PathBuf;
pub(crate) use std::sync::{Arc, Mutex, RwLock};

pub(crate) use ee_agent_acp_server::{ClientBridge, UpdateSink};
pub(crate) use ee_agent_protocol::SessionId;
pub(crate) use serde::{Deserialize, Serialize};
pub(crate) use tokio::sync::{Semaphore, mpsc, watch};
pub(crate) use tokio::time::Instant;

pub(crate) use crate::budget::BudgetTracker;
pub(crate) use crate::child_registry::{
    ChildProgress, ChildRegistry, ChildState, MAX_CHILD_ROLE_CHARS,
};
pub(crate) use crate::config::OrchestratorConfig;

pub(crate) use crate::decision_log::DecisionLog;

pub(crate) use crate::error::OrchestratorError;
pub(crate) use crate::events::{EventRecorder, OrchestratorEvent};
pub(crate) use crate::loop_engine::{LoopEngine, LoopOptions, TranscriptRunRequest};
pub(crate) use crate::memory::{MemoryItem, MemoryStore};
pub(crate) use crate::metrics::OrchestratorMetrics;
pub(crate) use crate::model::{ModelAdapter, ModelMessage, ModelRole, Transcript};
pub(crate) use crate::model_registry::{DEFAULT_MODEL_ID, ModelRegistry};
pub(crate) use crate::model_router::{ModelRouter, TaskKind};
pub(crate) use crate::policy::{PolicyEngine, ToolPolicy};
pub use crate::subagent_handoff::SubagentStatus;
pub(crate) use crate::subagent_handoff::{
    GENERIC_HANDOFF_INSTRUCTIONS, HandoffOutputFormat, SubagentHandoff,
};
pub(crate) use crate::subagent_roles::BuiltinSubagentRole;
pub(crate) use crate::subagent_verifier::{
    SubagentEvidence, SubagentQuarantine, SubagentResultVerifier,
};
pub(crate) use crate::tasks::{TaskGraph, TaskId, TaskStatus, truncate};
pub(crate) use crate::tool_dependencies::{ToolDataClass, ToolDependency};
pub(crate) use crate::tools::{
    ServerTool, SideEffectClass, ToolCallContext, ToolDefinition, ToolErrorKind, ToolFuture,
    ToolRegistry, ToolResult,
};
pub(crate) use crate::trust::TrustLevel;
pub(crate) use crate::user_agents::UserAgentRegistry;
pub(crate) use crate::workspace_scope::WorkspaceScope;

/// Default max loop iterations for a subagent role.
pub const SUBAGENT_DEFAULT_MAX_ITERATIONS: usize = 8;
/// Legacy cap used for error summaries and quarantine inspection.
pub const SUBAGENT_SUMMARY_MAX_CHARS: usize = 4_000;
/// Session id namespace for subagent turns; subagent work streams no updates
/// to the client, so this only labels internal events.
const SUBAGENT_SESSION: &str = "subagent";
/// Default role name when the model omits one.
const DEFAULT_ROLE_NAME: &str = "worker";

/// Stable identifier for one subagent (1:1 with its child task).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct SubagentId(String);

impl SubagentId {
    /// Creates a subagent id from its string form.
    #[must_use]
    pub fn new(id: impl Into<String>) -> Self {
        Self(id.into())
    }

    /// The id as a string slice.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for SubagentId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Scoped worker configuration for one subagent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct SubagentRole {
    /// Human-readable role name (also the child task title).
    pub name: String,
    /// Instructions seeded as a system message in the child transcript.
    pub instructions: String,
    /// Tool classes the child may use; everything else is policy-denied.
    pub allowed_tool_classes: Vec<SideEffectClass>,
    /// Child loop iteration cap; `None` is unbounded.
    pub max_iterations: Option<usize>,
    /// File globs narrowing the parent workspace scope for this child; empty
    /// inherits the parent scope unchanged.
    pub allowed_scope_globs: Vec<String>,
    /// Registry model id the child runs on; `None` falls back to the parent
    /// loop's adapter.
    #[serde(default)]
    pub model: Option<String>,
    /// Whether successful output must cite backend-observed files or tools.
    /// Custom roles default fail-closed through [`SubagentRole::new`].
    pub requires_evidence: bool,
    /// Whether this role's writes run in an isolated git worktree when the
    /// session enables worktree isolation. Defaults to the shared checkout.
    #[serde(default)]
    pub workspace_isolation: crate::workspace_isolation::WorkspaceIsolation,
    /// Optional per-agent permission overlay. Only user-defined agent files
    /// can set this; model-supplied custom roles cannot.
    #[serde(default)]
    pub permission_rules: Option<crate::permission_rules::PermissionRuleset>,
}

impl SubagentRole {
    /// Creates a read-only role with default iteration cap.
    #[must_use]
    pub fn new(name: impl Into<String>, instructions: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            instructions: instructions.into(),
            allowed_tool_classes: vec![SideEffectClass::Read],
            max_iterations: Some(SUBAGENT_DEFAULT_MAX_ITERATIONS),
            allowed_scope_globs: Vec::new(),
            model: None,
            requires_evidence: true,
            workspace_isolation: crate::workspace_isolation::WorkspaceIsolation::Shared,
            permission_rules: None,
        }
    }

    /// Sets the allowed tool classes.
    #[must_use]
    pub fn with_allowed_tool_classes(mut self, classes: Vec<SideEffectClass>) -> Self {
        self.allowed_tool_classes = classes;
        self
    }

    /// Sets the child loop iteration cap.
    #[must_use]
    pub fn with_max_iterations(mut self, iterations: usize) -> Self {
        self.max_iterations = Some(iterations);
        self
    }

    /// Removes the child loop iteration cap.
    #[must_use]
    pub fn with_unbounded_iterations(mut self) -> Self {
        self.max_iterations = None;
        self
    }

    /// Sets the file globs narrowing the parent workspace scope for the
    /// child; empty inherits the parent scope.
    #[must_use]
    pub fn with_allowed_scope_globs(mut self, globs: Vec<String>) -> Self {
        self.allowed_scope_globs = globs;
        self
    }

    /// Sets the registry model id this child runs on; `None` (the default)
    /// falls back to the parent loop's adapter.
    #[must_use]
    pub fn with_model(mut self, model: impl Into<String>) -> Self {
        self.model = Some(model.into());
        self
    }

    /// Sets evidence policy. Intended for trusted backend role definitions;
    /// model-supplied custom-role arguments cannot disable this policy.
    #[must_use]
    pub fn with_requires_evidence(mut self, requires_evidence: bool) -> Self {
        self.requires_evidence = requires_evidence;
        self
    }

    /// Requests git-worktree isolation for this role's writes. The manager
    /// honors it only when session isolation is enabled.
    #[must_use]
    pub fn with_workspace_isolation(
        mut self,
        isolation: crate::workspace_isolation::WorkspaceIsolation,
    ) -> Self {
        self.workspace_isolation = isolation;
        self
    }
}

/// Delegation request from the model, before the child task node exists.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub(crate) struct DelegationRequest {
    /// Task the subagent is delegated from.
    pub parent_task_id: TaskId,
    /// Scoped worker configuration.
    pub role: SubagentRole,
    /// The delegation prompt.
    pub scoped_prompt: String,
    /// Parent transcript snapshot the child sees as context.
    pub context_snapshot: Vec<ModelMessage>,
    /// Parent's active workspace scope; the child scope is narrowed from it.
    pub scope: Option<WorkspaceScope>,
    /// Registry id of the adapter the delegating loop runs on; the fallback
    /// when the role selects no model.
    pub model_id: Option<String>,
    /// Retained child transcript to continue, when resuming a prior child.
    pub resume_child_id: Option<String>,
    /// Whether a `researcher`/`code_reader` child inherits a compacted parent
    /// context snapshot instead of the raw parent transcript.
    pub fork_context: bool,
    /// Parent session id. Child bridge requests carry this id so session
    /// grants, `/approval`, and the active mode stay scoped to the parent
    /// thread instead of a process-global `subagent` pseudo-session.
    pub parent_session_id: String,
    /// Parent tool policy to intersect with the child policy. `None` keeps
    /// the role policy unchanged (tests and legacy callers).
    pub parent_policy: Option<crate::policy::ToolPolicy>,
    /// Parent turn's read cache shared with the child so read hits cross the
    /// parent/child boundary and mutations invalidate the same cache.
    pub tool_cache: Option<Arc<Mutex<crate::tool_cache::ToolResultCache>>>,
}

/// Full delegation request, built by the manager after the child task node
/// exists.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct SubagentRequest {
    /// Task the subagent is delegated from.
    pub parent_task_id: TaskId,
    /// Task node created for the subagent.
    pub child_task_id: TaskId,
    /// Scoped worker configuration.
    pub role: SubagentRole,
    /// The delegation prompt.
    pub scoped_prompt: String,
    /// Parent transcript snapshot the child sees as context.
    pub context_snapshot: Vec<ModelMessage>,
    /// The child's narrowed workspace scope (roots inherited, globs narrowed).
    pub scope: Option<WorkspaceScope>,
    /// Accepted absolute write paths for this child. Runtime admission locks
    /// them through [`crate::write_conflicts::WriteScopeConflictDetector`]
    /// before spawn and releases them when the child ends; the coordinator's
    /// detector uses the same field for explicit task-graph fan-out; empty
    /// means the child intends no writes.
    #[serde(default)]
    pub write_scope: Vec<PathBuf>,
    /// Registry model id the child runs on (resolved selection or parent
    /// fallback), recorded before the child task node was created.
    #[serde(default)]
    pub model_id: Option<String>,
    /// Parent session id carried into every child bridge request.
    #[serde(default)]
    pub parent_session_id: String,
    /// Parent policy snapshot the child policy intersects.
    #[serde(default)]
    pub parent_policy: Option<crate::policy::ToolPolicy>,
}

impl SubagentRequest {
    /// Sets the intended absolute write paths for the child.
    #[must_use]
    pub fn with_write_scope(mut self, scope: Vec<PathBuf>) -> Self {
        self.write_scope = scope;
        self
    }
}

/// Bounded outcome of one subagent run, returned to the parent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct SubagentResult {
    /// Stable subagent id.
    pub subagent_id: SubagentId,
    /// Single authoritative parent handoff, including status, summary, claims,
    /// and backend-observed evidence.
    pub handoff: SubagentHandoff,
    /// Memory items the child produced (never sensitive).
    pub produced_memory_items: Vec<MemoryItem>,
    /// Tool calls the child executed.
    pub tool_call_count: usize,
    /// Bounded error summary, when the child failed or was cancelled.
    pub error_summary: Option<String>,
}

impl SubagentResult {
    /// Validates backend identity and handoff integrity at persistence and
    /// injected fan-in boundaries.
    pub(crate) fn validate_against(
        &self,
        expected_id: &str,
        expected_role: Option<&str>,
        expected_status: Option<SubagentStatus>,
    ) -> Result<(), OrchestratorError> {
        if self.subagent_id.as_str() != expected_id {
            return Err(OrchestratorError::InvalidState(format!(
                "subagent result id {} does not match expected child {expected_id}",
                self.subagent_id
            )));
        }
        if self.handoff.subagent_id != self.subagent_id.as_str() {
            return Err(OrchestratorError::InvalidState(format!(
                "subagent handoff id {} does not match result id {}",
                self.handoff.subagent_id, self.subagent_id
            )));
        }
        if let Some(role) = expected_role
            && self.handoff.role != role
        {
            return Err(OrchestratorError::InvalidState(format!(
                "subagent handoff role {} does not match expected role {role}",
                self.handoff.role
            )));
        }
        if let Some(status) = expected_status
            && self.handoff.status != status
        {
            return Err(OrchestratorError::InvalidState(format!(
                "subagent handoff status {:?} does not match task status {status:?}",
                self.handoff.status
            )));
        }
        self.handoff.validate_integrity().map_err(OrchestratorError::InvalidState)
    }
}

/// A resolved child adapter: the adapter plus its registry id.
pub(crate) struct ResolvedModel {
    adapter: Arc<dyn ModelAdapter>,
    id: Option<String>,
}

/// Shared routing and telemetry stores used by subagent execution.
pub(crate) struct SubagentObservability {
    pub(crate) router: Arc<RwLock<Option<ModelRouter>>>,
    pub(crate) metrics: Arc<Mutex<OrchestratorMetrics>>,
    pub(crate) decisions: Arc<Mutex<DecisionLog>>,
}

pub(crate) struct SubagentState {
    pub(crate) tasks: Arc<Mutex<TaskGraph>>,
    pub(crate) memory: Arc<Mutex<MemoryStore>>,
    pub(crate) budget: Arc<Mutex<BudgetTracker>>,
    pub(crate) children: Arc<ChildRegistry>,
    /// Retained worktrees awaiting host apply; pruned on session close.
    pub(crate) worktrees: Arc<Mutex<Vec<crate::workspace_isolation::WorktreeWorkspace>>>,
    /// Bounded completed child transcripts for `resume_child_id`.
    pub(crate) transcripts: Arc<Mutex<crate::subagent_transcripts::ChildTranscriptStore>>,
}

impl SubagentState {
    pub(crate) fn new(
        tasks: Arc<Mutex<TaskGraph>>,
        memory: Arc<Mutex<MemoryStore>>,
        budget: Arc<Mutex<BudgetTracker>>,
        children: Arc<ChildRegistry>,
    ) -> Self {
        Self {
            tasks,
            memory,
            budget,
            children,
            worktrees: Arc::new(Mutex::new(Vec::new())),
            transcripts: Arc::new(Mutex::new(
                crate::subagent_transcripts::ChildTranscriptStore::default(),
            )),
        }
    }

    /// Shares an existing worktree registry (runtime-owned cleanup surface).
    #[must_use]
    pub(crate) fn with_worktrees(
        mut self,
        worktrees: Arc<Mutex<Vec<crate::workspace_isolation::WorktreeWorkspace>>>,
    ) -> Self {
        self.worktrees = worktrees;
        self
    }

    /// Shares a session-scoped retained transcript store.
    #[must_use]
    pub(crate) fn with_transcripts(
        mut self,
        transcripts: Arc<Mutex<crate::subagent_transcripts::ChildTranscriptStore>>,
    ) -> Self {
        self.transcripts = transcripts;
        self
    }
}

impl SubagentObservability {
    pub(crate) fn new(
        router: Arc<RwLock<Option<ModelRouter>>>,
        metrics: Arc<Mutex<OrchestratorMetrics>>,
        decisions: Arc<Mutex<DecisionLog>>,
    ) -> Self {
        Self { router, metrics, decisions }
    }
}

/// In-process subagent manager enforcing depth, parallelism, and scoped
/// memory rules.  Owned by the runtime and driven by [`DelegateTool`].
pub(crate) struct SubagentManager {
    config: OrchestratorConfig,
    models: Arc<ModelRegistry>,
    tools: Arc<Mutex<ToolRegistry>>,
    tasks: Arc<Mutex<TaskGraph>>,
    memory: Arc<Mutex<MemoryStore>>,
    budget: Arc<Mutex<BudgetTracker>>,
    observability: SubagentObservability,
    semaphore: Arc<Semaphore>,
    quarantine: Arc<Mutex<SubagentQuarantine>>,
    children: Arc<ChildRegistry>,
    worktrees: Arc<Mutex<Vec<crate::workspace_isolation::WorktreeWorkspace>>>,
    transcripts: Arc<Mutex<crate::subagent_transcripts::ChildTranscriptStore>>,
    /// Shared background registry: detached delegates report here so the
    /// parent loop can surface completion notices and refuse to settle early.
    background_jobs: crate::background_jobs::SharedBackgroundJobs,
    /// User-defined agents discovered for this session. Shared with the
    /// runtime so `/agent` and `delegate_task` see the same definitions.
    user_agents: Arc<RwLock<UserAgentRegistry>>,
    /// Runtime preflight and write-scope admission state.
    admission: Arc<Mutex<admission::DelegationAdmission>>,
    /// Verified child-report synthesis state for root reconciliation.
    synthesis: Arc<crate::subagent_synthesis::SubagentSynthesis>,
}

/// Synchronous fail-safe for a dropped or panicking child future. Normal
/// completion disarms it after registry and task state reach a terminal state.
struct ChildRunGuard {
    children: Arc<ChildRegistry>,
    tasks: Arc<Mutex<TaskGraph>>,
    events: EventRecorder,
    subagent_id: SubagentId,
    task_id: TaskId,
    armed: bool,
}

impl ChildRunGuard {
    fn new(
        children: Arc<ChildRegistry>,
        tasks: Arc<Mutex<TaskGraph>>,
        events: EventRecorder,
        subagent_id: SubagentId,
        task_id: TaskId,
    ) -> Self {
        Self { children, tasks, events, subagent_id, task_id, armed: true }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for ChildRunGuard {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        let _ = self.children.cancel(&self.subagent_id);
        let mut tasks = self.tasks.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let active = tasks
            .get(&self.task_id)
            .is_some_and(|task| matches!(task.status, TaskStatus::Pending | TaskStatus::Running));
        if active {
            let _ = tasks.transition(&self.task_id, TaskStatus::Cancelled);
        }
        drop(tasks);
        if self.children.finish(&self.subagent_id, ChildState::Cancelled) && active {
            self.events.record(OrchestratorEvent::SubagentFinished {
                subagent_id: self.subagent_id.as_str().to_string(),
                success: false,
            });
        }
    }
}
pub(crate) fn merge_memory_items(store: &mut MemoryStore, items: &[MemoryItem]) -> usize {
    let mut merged = 0usize;
    for item in items {
        if item.sensitive {
            continue;
        }
        if store.insert(item.clone()).is_ok() {
            merged += 1;
        }
    }
    merged
}

/// Resolves when the cancel signal fires.
async fn cancelled(mut cancel: watch::Receiver<bool>) {
    if *cancel.borrow() {
        return;
    }
    let _ = cancel.changed().await;
}
pub(crate) struct DelegateTool {
    manager: Arc<SubagentManager>,
    /// Live parent session policy; every child policy intersects it.
    parent_policy: Arc<RwLock<PolicyEngine>>,
}

/// Parsed and validated `delegate_task` arguments.
#[derive(Debug)]
struct DelegateArguments {
    role: SubagentRole,
    prompt: String,
    resume_child_id: Option<String>,
    fork_context: bool,
    background: bool,
    admission: admission::DelegationAdmissionInput,
}

impl DelegateTool {
    /// Creates the tool backed by the given manager.
    pub(crate) fn new(
        manager: Arc<SubagentManager>,
        parent_policy: Arc<RwLock<PolicyEngine>>,
    ) -> Self {
        Self { manager, parent_policy }
    }

    /// Parses and validates delegation arguments.
    fn role_from_arguments(
        arguments: &serde_json::Value,
        user_agents: &UserAgentRegistry,
    ) -> Result<DelegateArguments, String> {
        let map = arguments.as_object().ok_or("delegate arguments must be a JSON object")?;
        let prompt = map
            .get("prompt")
            .and_then(serde_json::Value::as_str)
            .filter(|text| !text.trim().is_empty())
            .ok_or("missing required argument: prompt")?
            .to_string();
        let admission = admission::DelegationAdmissionInput::parse(map)?;
        let name = match map.get("role_name") {
            None => DEFAULT_ROLE_NAME.to_string(),
            Some(serde_json::Value::String(name)) => {
                let name = name.trim();
                let mut chars = name.chars();
                let valid = name.chars().count() <= MAX_CHILD_ROLE_CHARS
                    && chars.next().is_some_and(|character| character.is_ascii_alphanumeric())
                    && chars.all(|character| {
                        character.is_ascii_alphanumeric() || matches!(character, '_' | '-')
                    });
                if !valid {
                    return Err(format!(
                        "role_name must be a 1-{MAX_CHILD_ROLE_CHARS} character ASCII identifier using letters, digits, '_' or '-', starting with a letter or digit"
                    ));
                }
                name.to_string()
            }
            Some(_) => return Err("role_name must be a string".into()),
        };
        let allowed_scope_globs = match map.get("allowed_scope_globs") {
            Some(globs) => {
                let globs = globs.as_array().ok_or("allowed_scope_globs must be an array")?;
                globs
                    .iter()
                    .map(|glob| {
                        glob.as_str()
                            .map(str::to_string)
                            .ok_or("allowed_scope_globs entries must be strings")
                    })
                    .collect::<Result<Vec<_>, _>>()?
            }
            None => Vec::new(),
        };
        // Optional registry model id for the child; unknown ids are rejected
        // by the manager before the child task node exists.
        let model = map
            .get("model")
            .and_then(serde_json::Value::as_str)
            .filter(|text| !text.is_empty())
            .map(str::to_string);
        let resume_child_id = map
            .get("resume_child_id")
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .map(str::to_string);
        if let Some(child_id) = &resume_child_id
            && child_id.chars().count() > MAX_CHILD_ROLE_CHARS
        {
            return Err(format!(
                "resume_child_id must be at most {MAX_CHILD_ROLE_CHARS} characters"
            ));
        }
        let fork_context = match map.get("fork_context") {
            None => false,
            Some(serde_json::Value::Bool(value)) => *value,
            Some(_) => return Err("fork_context must be a boolean".into()),
        };
        let background = match map.get("background") {
            None => false,
            Some(serde_json::Value::Bool(value)) => *value,
            Some(_) => return Err("background must be a boolean".into()),
        };

        // Built-in role security contracts are immutable at the tool boundary.
        // Model-supplied instructions, tool classes, and iteration limits are
        // ignored; only scope narrowing and model selection may vary.
        if let Some(builtin) = BuiltinSubagentRole::by_name(&name) {
            let mut role = builtin.role();
            role.allowed_scope_globs = allowed_scope_globs;
            role.model = model;
            return Ok(DelegateArguments {
                role,
                prompt,
                resume_child_id,
                fork_context,
                background,
                admission: admission.clone(),
            });
        }

        // User-defined agents join the role library after the built-ins, so a
        // project file can never shadow a hardened built-in policy.
        if let Some(agent) = user_agents.get(&name) {
            if !agent.is_subagent() {
                return Err(format!(
                    "agent `{name}` is primary-only; select it in the root session instead of delegating"
                ));
            }
            let mut role = agent.to_subagent_role();
            role.allowed_scope_globs = allowed_scope_globs;
            if model.is_some() {
                role.model = model;
            }
            return Ok(DelegateArguments {
                role,
                prompt,
                resume_child_id,
                fork_context,
                background,
                admission: admission.clone(),
            });
        }

        let instructions =
            map.get("instructions").and_then(serde_json::Value::as_str).unwrap_or("").to_string();
        let mut allowed = Vec::new();
        if let Some(classes) = map.get("allowed_tool_classes") {
            let classes = classes.as_array().ok_or("allowed_tool_classes must be an array")?;
            for class in classes {
                let name = class.as_str().ok_or("allowed_tool_classes entries must be strings")?;
                let parsed = match name {
                    "read" => SideEffectClass::Read,
                    "write" => SideEffectClass::Write,
                    "execute" => SideEffectClass::Execute,
                    "delegate" => SideEffectClass::Delegate,
                    _ => return Err(format!("unknown tool class: {name}")),
                };
                allowed.push(parsed);
            }
        }
        if allowed.is_empty() {
            allowed.push(SideEffectClass::Read);
        }
        let max_iterations = map
            .get("max_iterations")
            .and_then(serde_json::Value::as_u64)
            .map(|value| value as usize)
            .filter(|value| *value > 0)
            .or(Some(SUBAGENT_DEFAULT_MAX_ITERATIONS));
        Ok(DelegateArguments {
            role: SubagentRole {
                name,
                instructions,
                allowed_tool_classes: allowed,
                max_iterations,
                allowed_scope_globs,
                model,
                requires_evidence: true,
                workspace_isolation: crate::workspace_isolation::WorkspaceIsolation::Shared,
                permission_rules: None,
            },
            prompt,
            resume_child_id,
            fork_context,
            background,
            admission,
        })
    }
}

impl ServerTool for DelegateTool {
    fn definition(&self) -> ToolDefinition {
        // Advertise the registered models so the delegating model can pick;
        // ids only — never provider secrets or credentials.
        let models = self.manager.models.advertised();
        let ids: Vec<String> = models.iter().map(|model| model.id.clone()).collect();
        let described = if ids.is_empty() {
            String::new()
        } else {
            format!(
                " Available models: {} — set `model` to one of these ids, or omit it to use the parent model.",
                ids.iter().map(String::as_str).collect::<Vec<_>>().join(", ")
            )
        };
        let user_roles = self
            .manager
            .user_agents
            .read()
            .expect("user agent registry poisoned")
            .subagent()
            .map(|agent| agent.name.clone())
            .collect::<Vec<_>>();
        let role_help = if user_roles.is_empty() {
            format!(
                "Built-in role ({}) or custom role identifier",
                BuiltinSubagentRole::ALL
                    .iter()
                    .map(|role| role.name())
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        } else {
            format!(
                "Built-in role ({}) or a project/user agent ({})",
                BuiltinSubagentRole::ALL
                    .iter()
                    .map(|role| role.name())
                    .collect::<Vec<_>>()
                    .join(", "),
                user_roles.join(", ")
            )
        };
        let mut input_schema = serde_json::json!({
            "type": "object",
            "properties": {
                "prompt": { "type": "string" },
                "role_name": {
                    "type": "string",
                    "maxLength": MAX_CHILD_ROLE_CHARS,
                    "pattern": "^[A-Za-z0-9][A-Za-z0-9_-]*$",
                    "description": role_help,
                },
                "instructions": { "type": "string" },
                "allowed_tool_classes": { "type": "array" },
                "allowed_scope_globs": { "type": "array" },
                "max_iterations": { "type": "integer" },
                "model": {
                    "type": "string",
                    "description": "Registry model id the subagent runs on; omit to use the parent model",
                    "enum": ids,
                },
                "resume_child_id": {
                    "type": "string",
                    "description": "Child id from a prior completed delegate_task; continues that child's retained transcript under the same role policy",
                },
                "fork_context": {
                    "type": "boolean",
                    "description": "For researcher/code_reader: inherit a bounded compacted snapshot of the parent conversation instead of starting with only the delegation prompt",
                },
                "background": {
                    "type": "boolean",
                    "description": "Return a child id immediately and deliver the bounded structured handoff as a system reminder at the next step instead of blocking this turn",
                },
            },
            "required": ["prompt"]
        });
        if let Some(properties) =
            input_schema.get_mut("properties").and_then(serde_json::Value::as_object_mut)
        {
            properties.extend(admission::schema_properties());
        }
        ToolDefinition {
            name: "delegate_task".into(),
            description: format!(
                "Delegates a bounded task to a logical subagent that runs in-process with scoped instructions, tools, and memory, and returns bounded structured handoff JSON. Optional admission fields (`work_key`, `write_scope`, token/cost estimates, conflict risk) are checked by deterministic preflight before child creation.{described}"
            ),
            input_schema,
            side_effect_class: SideEffectClass::Delegate,
            cache_class: crate::tools::ToolCacheClass::Uncacheable,
            side_effect_subclass: None,
            host_approval: false,
            trusted_external: false,
            classifier_eligible: false,
            required_capabilities: Vec::new(),
            strict: false,
            format: None,
            dependency: ToolDependency::new().produces(vec![ToolDataClass::SubagentSummary]),
        }
    }

    fn execute(
        &self,
        arguments: serde_json::Value,
        client: ClientBridge,
        cancel: watch::Receiver<bool>,
        context: ToolCallContext,
    ) -> ToolFuture<ToolResult> {
        let manager = self.manager.clone();
        let parent_policy = self.parent_policy.clone();
        Box::pin(async move {
            let arguments = match Self::role_from_arguments(
                &arguments,
                &manager.user_agents.read().expect("user agent registry poisoned"),
            ) {
                Ok(arguments) => arguments,
                Err(reason) => return ToolResult::failure(ToolErrorKind::InvalidArguments, reason),
            };
            let DelegateArguments {
                role,
                prompt,
                resume_child_id,
                fork_context,
                background,
                admission,
            } = arguments;
            let request = DelegationRequest {
                parent_task_id: context.task.id.clone(),
                role,
                scoped_prompt: prompt,
                // Children start with their scoped delegation prompt by
                // default; only explicit `fork_context` inherits a bounded
                // compacted snapshot of parent conversation text.
                context_snapshot: if fork_context { context.transcript } else { Vec::new() },
                scope: context.scope.clone(),
                model_id: context.model_id.clone(),
                resume_child_id,
                fork_context,
                parent_session_id: client.session_id().0.to_string(),
                parent_policy: Some(
                    parent_policy.read().expect("policy poisoned").policy().clone(),
                ),
                tool_cache: context.tool_cache.clone(),
            };
            if background {
                let jobs = manager.background_jobs.clone();
                let role_name = request.role.name.clone();
                let (job_id, cancel) =
                    jobs.register_subagent(role_name.clone(), request.scoped_prompt.clone());
                let child_events = context.events.clone();
                let child_manager = manager.clone();
                let child_jobs = jobs.clone();
                let task_job_id = job_id.clone();
                let admission = admission.clone();
                tokio::spawn(async move {
                    let result = child_manager
                        .spawn_with_admission(request, admission, client, cancel, child_events)
                        .await;
                    let (status, child_id, summary, handoff_json) = match result {
                        Ok(result) => {
                            let status = match result.handoff.status {
                                SubagentStatus::Completed => {
                                    crate::background_jobs::BackgroundSubagentStatus::Completed
                                }
                                SubagentStatus::Failed => {
                                    crate::background_jobs::BackgroundSubagentStatus::Failed
                                }
                                SubagentStatus::Cancelled => {
                                    crate::background_jobs::BackgroundSubagentStatus::Cancelled
                                }
                            };
                            let handoff_json = (result.handoff.status == SubagentStatus::Completed)
                                .then(|| result.handoff.to_json().ok())
                                .flatten();
                            let summary = result
                                .error_summary
                                .clone()
                                .or_else(|| Some(result.handoff.summary.clone()));
                            (
                                status,
                                Some(result.subagent_id.as_str().to_string()),
                                summary,
                                handoff_json,
                            )
                        }
                        Err(error) => (
                            crate::background_jobs::BackgroundSubagentStatus::Failed,
                            None,
                            Some(error.to_string()),
                            None,
                        ),
                    };
                    child_jobs.finish_subagent(
                        &task_job_id,
                        status,
                        child_id,
                        summary,
                        handoff_json,
                    );
                });
                return ToolResult::success(
                    serde_json::json!({
                        "background": true,
                        "child_id": job_id,
                        "role": role_name,
                        "status": "running",
                        "message": "delegate started in the background; its completion summary arrives automatically at the next step",
                    })
                    .to_string(),
                );
            }
            match manager
                .spawn_with_admission(request, admission, client, cancel, context.events)
                .await
            {
                Ok(result) => match result.handoff.status {
                    SubagentStatus::Completed => match result.handoff.to_json() {
                        Ok(handoff) => ToolResult::success(handoff),
                        Err(error) => ToolResult::failure(
                            ToolErrorKind::Backend,
                            format!("subagent handoff serialization failed: {error}"),
                        ),
                    },
                    SubagentStatus::Failed => ToolResult::failure(
                        ToolErrorKind::Backend,
                        result.error_summary.unwrap_or_else(|| "subagent failed".into()),
                    ),
                    SubagentStatus::Cancelled => ToolResult::failure(
                        ToolErrorKind::Cancelled,
                        result.error_summary.unwrap_or_else(|| "subagent cancelled".into()),
                    ),
                },
                Err(error) => ToolResult::failure(ToolErrorKind::Backend, error.to_string()),
            }
        })
    }
}

mod admission;
mod manager;

#[cfg(test)]
mod tests;
