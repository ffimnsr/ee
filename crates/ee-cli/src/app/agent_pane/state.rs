//! Pane state model: `AgentPaneState`, layout, prompt structs, session lifecycle types.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc as std_mpsc;
use std::time::Instant;

use ee_agent_host::{
    AgentThread, CriticProgressEvent, ExternalCritiqueOutcome, PermissionRequestId,
};
use ee_agent_protocol::{ContentBlock, PermissionOption, SessionUpdate};
use tokio::sync::watch;

use super::super::*;

use super::elicitation::ElicitationPrompt;
use super::host::AgentHostBridge;
use super::thread_ui::{AgentThreadUi, ExternalEditorRequest, TranscriptItem};

// ── Pane layout ──────────────────────────────────────────────────────────────

/// Where the agents pane sits.  `Closed` keeps the editor layout untouched.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum AgentPaneLayout {
    #[default]
    Closed,
    Right,
    Bottom,
    Full,
}

impl AgentPaneLayout {
    /// Parses the `:agents_layout` argument.
    pub(super) fn parse(arg: &str) -> Option<Self> {
        match arg {
            "right" => Some(Self::Right),
            "bottom" => Some(Self::Bottom),
            "full" => Some(Self::Full),
            _ => None,
        }
    }
}

// ── Permission prompt ────────────────────────────────────────────────────────

/// A pending `session/request_permission` awaiting an explicit choice.
#[derive(Debug)]
pub(crate) struct PermissionPrompt {
    pub(crate) session_id: String,
    pub(crate) request_id: PermissionRequestId,
    #[cfg(test)]
    pub(crate) tool_title: String,
    pub(crate) options: Vec<PermissionOption>,
    pub(crate) selected: usize,
    /// Every identity the agent's approval covers (primary plus a companion
    /// `Patch` key for write payloads carrying an ordered edit list).
    pub(crate) agent_permission_keys: Vec<crate::app::agent_bridge::AgentOperationKey>,
    /// Coarse operation class from the structured tool kind, used only by
    /// heuristic alignment.
    pub(crate) agent_permission_class: Option<crate::app::agent_bridge::AgentGrantClass>,
    /// ee-computed summary of the same operation, rendered in the permission
    /// prompt and transcript export (never agent display text).
    pub(crate) preview: crate::app::agent_bridge::AgentPermissionPreview,
}

/// Local picker shown after submitting `/mode` without an argument.
#[derive(Debug)]
pub(crate) struct ModeSelectionPrompt {
    pub(crate) thread_index: usize,
    pub(crate) options: Vec<String>,
    pub(crate) selected: usize,
}

/// Explicit confirmation required before enabling session-local bypass mode.
#[derive(Debug)]
pub(crate) struct ApprovalModeConfirmation {
    pub(crate) thread_index: usize,
    pub(crate) session_id: String,
}

/// Explicit confirmation before removing local session state. This never deletes provider data.
#[derive(Debug)]
pub(crate) struct SessionDeletionConfirmation {
    pub(crate) thread_index: usize,
    pub(crate) agent_id: String,
    pub(crate) session_id: String,
    pub(crate) session_name: String,
}

/// Explicit confirmation before granting an external workspace root to agent tools.
#[derive(Debug)]
pub(crate) struct AdditionalDirectoryConfirmation {
    pub(crate) path: PathBuf,
}

/// Explicit confirmation before stopping more than one agent-owned terminal.
#[derive(Debug)]
pub(crate) struct TerminalStopConfirmation {
    pub(crate) agent_id: String,
    pub(crate) session_id: String,
    pub(crate) terminal_ids: Vec<String>,
}

// ── Pane state ───────────────────────────────────────────────────────────────

pub(super) type SessionLifecycleResult =
    Result<Result<AgentThread, ee_agent_host::AgentError>, ee_agent_host::AgentError>;

pub(crate) struct PendingExternalCritic {
    pub(crate) root_session_id: String,
    pub(crate) requested_revision: String,
    pub(crate) started_at: Instant,
    pub(crate) cancel: watch::Sender<bool>,
    pub(crate) reply: std_mpsc::Receiver<ExternalCritiqueOutcome>,
    pub(crate) progress: std_mpsc::Receiver<CriticProgressEvent>,
    pub(crate) tools_seen: usize,
    pub(crate) last_activity: String,
    pub(crate) route_label: String,
    pub(crate) fix_after_review: bool,
}

/// Latest verified critique retained per root session so `/rubber-duck fix`
/// can remediate fresh findings immediately without re-running the critic.
#[derive(Debug, Clone)]
pub(crate) struct LastVerifiedCritique {
    pub(crate) revision: String,
    pub(crate) report_json: String,
    pub(crate) has_findings: bool,
    pub(crate) stale: bool,
}

/// Stable identity for one create/load/resume operation.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct SessionLifecycleKey {
    pub(crate) agent_id: String,
    /// Known up front for reconnects; `None` for fresh `session/new`.
    pub(crate) session_id: Option<String>,
    pub(crate) operation_id: u64,
}

/// A session lifecycle operation in flight (polled by [`App::pump_agents`]).
#[derive(Debug)]
pub(crate) struct PendingSession {
    pub(crate) reply: std_mpsc::Receiver<Result<AgentThread, ee_agent_host::AgentError>>,
    pub(super) fork: Option<PendingFork>,
}

/// One fresh ACP session seeded from redacted visible parent messages, or a
/// provider-side fork whose context the agent copied itself.
#[derive(Debug)]
pub(super) struct PendingFork {
    pub(super) parent_session_id: String,
    pub(super) seed: Vec<ContentBlock>,
    pub(super) activate_child: bool,
    /// True for `session/fork`: the provider copied the parent context, so no
    /// seed prompt is sent to the child.
    pub(super) provider_side: bool,
}

/// One ACP session returned by `session/list` that is not open locally.
#[derive(Debug, Clone)]
pub(crate) struct RemoteAgentSession {
    pub(crate) agent_id: String,
    pub(crate) session_id: String,
    pub(crate) title: Option<String>,
    pub(crate) updated_at: Option<String>,
}

/// One client-persisted session within a workspace thread list.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub(crate) struct PersistedAgentSession {
    /// Agent server id the session belongs to.
    pub(super) agent_id: String,
    /// Session id as returned by `session/new` (stable across restarts for
    /// durable recovery checkpoints).
    pub(crate) session_id: String,
    /// The last submitted prompt text, kept while a turn is recoverable so
    /// the resend path works after a restart.
    pub(super) last_prompt: Option<String>,
    /// User-selected local session name. Absent in records written before Phase 1.
    #[serde(default)]
    pub(super) session_name: Option<String>,
    /// Full local transcript fallback. The durable session journal is
    /// canonical; this stays full only when that journal write failed.
    #[serde(default)]
    pub(super) transcript: Vec<TranscriptItem>,
}

/// Ordered client-side session registry for one canonical workspace.
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub(super) struct PersistedAgentWorkspace {
    /// Versioned separately from editor session state so agent metadata can
    /// evolve without invalidating buffer/tab restoration.
    #[serde(default = "persisted_agent_workspace_version")]
    pub(super) version: u32,
    /// Session selected when this workspace was last closed.
    #[serde(default)]
    pub(super) active_session_id: Option<String>,
    /// Open, non-archived session threads in display order.
    #[serde(default)]
    pub(super) sessions: Vec<PersistedAgentSession>,
    /// Locally archived sessions that must survive a restart. Transcript bodies
    /// live in the workspace journal; this is metadata and a write-failure
    /// fallback only.
    #[serde(default)]
    pub(super) archived_sessions: Vec<PersistedAgentSession>,
}

pub(super) const fn persisted_agent_workspace_version() -> u32 {
    3
}

/// Transitional read format for the former one-session-per-workspace record.
#[derive(Debug, Clone, serde::Deserialize)]
#[serde(untagged)]
pub(super) enum PersistedAgentWorkspaceDocument {
    Legacy(PersistedAgentSession),
    Workspace(PersistedAgentWorkspace),
}

impl PersistedAgentWorkspaceDocument {
    pub(super) fn into_workspace(self) -> PersistedAgentWorkspace {
        match self {
            Self::Legacy(session) => PersistedAgentWorkspace {
                version: persisted_agent_workspace_version(),
                active_session_id: Some(session.session_id.clone()),
                sessions: vec![session],
                archived_sessions: Vec::new(),
            },
            Self::Workspace(workspace) => workspace,
        }
    }
}

/// Sequential startup restoration state. One ACP connection processes loads in
/// order, preserving per-connection request ordering and replay buffering.
#[derive(Debug)]
pub(super) struct WorkspaceRestore {
    pub(super) active_session_id: Option<String>,
    pub(super) sessions: VecDeque<PersistedAgentSession>,
    pub(super) order: BTreeMap<String, usize>,
    pub(super) in_flight: BTreeSet<String>,
    pub(super) failed: bool,
}

/// In-flight thread control command awaiting the host worker reply.
#[derive(Debug)]
pub(crate) struct PendingThreadAction {
    /// Thread the command was issued for.
    pub(crate) thread_index: usize,
    /// Session model selected by `/model`. Only the `session/set_model` route
    /// sets it; ACP config-option switches report the new value themselves.
    pub(crate) session_model: Option<String>,
    pub(crate) reply: std_mpsc::Receiver<Result<String, String>>,
}

/// Cached host-local workspace trust status keyed by the trust document
/// generation.  Keeps hot policy and terminal checks from re-reading and
/// re-parsing the unified document on every evaluation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct WorkspaceTrustCacheEntry {
    pub(crate) root: PathBuf,
    pub(crate) generation: Option<crate::policy::store_layout::TrustDocumentGeneration>,
    pub(crate) policy: crate::secrets::resolve::WorkspaceRefPolicy,
    pub(crate) terminal_execution: bool,
    pub(crate) terminal_unrestricted: bool,
}

/// What to do after the inline workspace-trust answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum WorkspaceTrustResume {
    /// Open the detected-agent or configured-server picker.
    OpenPicker,
}

/// All agents-pane UI state; `Default` is the closed, inert startup state.
pub(crate) struct AgentPaneState {
    pub(crate) layout: AgentPaneLayout,
    pub(crate) threads: Vec<AgentThreadUi>,
    /// Locally hidden threads. Kept in memory so transcript can be restored/exported.
    pub(crate) archived_threads: Vec<AgentThreadUi>,
    /// Durable archived-session metadata loaded from the workspace registry.
    /// The full transcript is read from the journal on restore.
    pub(crate) archived_persisted: Vec<PersistedAgentSession>,
    /// True once this run loaded (or established) workspace session state.
    /// An editor-only run that never opens the agents pane must not persist an
    /// empty snapshot over existing registry metadata.
    pub(crate) workspace_persisted_loaded: bool,
    /// Lazily opened workspace journal. Disabled in tests unless a test state
    /// base is set, so tests never touch the developer's real data directory.
    pub(crate) session_archive:
        std::cell::OnceCell<Option<crate::agent_session_store::WorkspaceSessionArchive>>,
    pub(crate) active_thread: Option<usize>,
    pub(crate) next_thread_index: usize,
    /// Whether streamed `agent_thought_chunk` messages are shown in transcript.
    pub(crate) show_thoughts: bool,
    /// Whether the mouse pointer is currently hovering over the agent status bar
    /// (activates the floating detailed status overlay).
    pub(crate) status_bar_hovered: bool,
    /// Per-session turn change summaries, `/changes` dialog, and diff overlay.
    pub(crate) turn_changes: super::turn_changes::TurnChangesState,
    /// `/terminal attach` live screen overlay (read-only by default; opt-in edit).
    pub(crate) terminal_attach: super::terminal_attach::TerminalAttachState,
    /// Memoized rendered transcript for the active thread, keyed by content,
    /// width, and view state so redraws and scrolling never re-parse every row.
    pub(crate) transcript_render_cache: crate::ui::TranscriptRenderCache,
    /// In-flight create/load/resume operations keyed by connection, session,
    /// and stable local operation id.
    pub(crate) pending_sessions: BTreeMap<SessionLifecycleKey, PendingSession>,
    next_lifecycle_operation_id: u64,
    /// Workspace threads waiting for bounded parallel ACP session restoration.
    pub(super) workspace_restore: Option<WorkspaceRestore>,
    /// Composer text typed before a session exists or while session startup fails.
    pub(crate) pending_draft: String,
    /// External editor request consumed only by terminal-owning main loop.
    pub(super) pending_external_editor: Option<ExternalEditorRequest>,
    /// In-flight cancellation replies, keyed by originating session id.
    pub(crate) pending_cancels: BTreeMap<String, std_mpsc::Receiver<Result<(), String>>>,
    /// In-flight `session/list` replies keyed by agent id.
    pub(crate) pending_session_lists: BTreeMap<
        String,
        std_mpsc::Receiver<Result<ee_agent_protocol::ListSessionsResponse, String>>,
    >,
    /// In-flight `session/delete` replies keyed by session id.
    pub(crate) pending_session_deletes: BTreeMap<String, std_mpsc::Receiver<Result<(), String>>>,
    /// In-flight live MCP refresh replies keyed by session id.
    pub(crate) pending_session_mcp_refreshes:
        BTreeMap<String, std_mpsc::Receiver<Result<(), ee_agent_host::AgentError>>>,
    /// In-flight login/logout replies keyed by agent id.
    pub(crate) pending_auth: BTreeMap<String, std_mpsc::Receiver<Result<(), String>>>,
    /// Latest ACP-listed sessions available for remote reconnection.
    pub(crate) remote_sessions: Vec<RemoteAgentSession>,

    pub(super) pending_thread_action: Option<PendingThreadAction>,
    pub(crate) pending_external_critic: Option<PendingExternalCritic>,
    pub(crate) last_verified_critique: BTreeMap<String, LastVerifiedCritique>,
    /// Pending permission requests, FIFO within each session.
    pub(crate) permissions: BTreeMap<String, VecDeque<PermissionPrompt>>,
    /// Clock time each queued permission prompt first reached the UI.
    pub(crate) permission_prompt_started:
        BTreeMap<(String, PermissionRequestId), std::time::SystemTime>,
    pub(crate) mode_selection: Option<ModeSelectionPrompt>,
    pub(crate) approval_mode_confirmation: Option<ApprovalModeConfirmation>,
    pub(crate) session_deletion_confirmation: Option<SessionDeletionConfirmation>,
    pub(crate) additional_directory_confirmation: Option<AdditionalDirectoryConfirmation>,
    pub(crate) terminal_stop_confirmation: Option<TerminalStopConfirmation>,
    /// Explicit user-approved extra roots. Session-local and never persisted.
    pub(crate) additional_workspace_roots: BTreeSet<PathBuf>,
    /// External directories the user approved for read-class tools only
    /// (I21). Session-local, never persisted, and never consulted by writes or
    /// execute tools. Directories are canonical.
    pub(crate) external_read_roots: BTreeSet<PathBuf>,
    /// Test-only override for the remote reference cache root (I25).
    pub(crate) test_reference_cache_base: Option<PathBuf>,
    /// Test-only override for the config home used by host permission setup.
    /// Keeps saved `agent-permissions.json` state out of the developer config.
    pub(crate) test_config_home: Option<PathBuf>,
    /// Test-only override for the sandbox backend probe, so matrix tests can
    /// exercise unavailable-backend paths without depending on the host.
    #[cfg(test)]
    pub(crate) test_sandbox_available: Option<bool>,
    /// Pending elicitation requests, FIFO within each session. Empty-string key
    /// represents connection-scoped requests without ACP session identity.
    pub(crate) elicitations: BTreeMap<String, VecDeque<ElicitationPrompt>>,
    /// Bridge approval queue (file writes, terminal creates); the front one
    /// is shown and answered first.
    pub(crate) approvals: VecDeque<crate::app::agent_bridge::ApprovalPrompt>,
    /// Canonical write scopes held from pre-approval until mutation resolves.
    pub(crate) write_leases: crate::app::write_leases::WriteLeaseCoordinator,
    pub(crate) next_write_turn_id: u64,
    pub(crate) error: Option<String>,
    /// One-shot startup guidance shown at the top of the first agent
    /// transcript when no terminal prompt was available.
    pub(crate) startup_trust_notice: Option<String>,
    pub(crate) previous_editor_mode: Option<Mode>,
    pub(crate) host: Option<AgentHostBridge>,
    /// Session ids that already emitted `ThreadCreated` (event may beat the
    /// new-session reply; both orders are handled).
    pub(crate) created_sessions: BTreeSet<String>,
    /// Detected executables backing the zero-config setup picker. Bounded by
    /// discovery; cleared when the picker is confirmed.
    pub(crate) setup_candidates: Vec<crate::agent_discovery::DiscoveredAgent>,
    /// Registry agents backing the "browse ACP registry" picker page.
    pub(crate) setup_registry_candidates: Vec<crate::agent_registry::RegistryAgent>,
    /// Background registry fetch started from the setup picker.
    pub(crate) setup_registry_pending:
        Option<std_mpsc::Receiver<Result<Vec<crate::agent_registry::RegistryAgent>, String>>>,
    /// Background manifest/registry preparation for one selected setup row.
    pub(crate) setup_install_pending:
        Option<std_mpsc::Receiver<Result<crate::agent_setup::PreparedTuiAgent, String>>>,
    /// Server id waiting for an inline workspace-trust answer (y/n).
    pub(crate) setup_trust_pending: Option<String>,
    /// Whether the last rendered pane actually showed the inline trust banner.
    /// Keys must never answer a prompt that is not on screen.
    pub(crate) trust_banner_visible: std::cell::Cell<bool>,
    /// Workspace trust was undecided when agents were first used. The pane
    /// asks inline instead of blocking the startup stdin prompt.
    pub(crate) workspace_trust_undecided: bool,
    /// Action to resume after the inline trust answer.
    pub(crate) pending_workspace_trust: Option<WorkspaceTrustResume>,
    /// `[s]ession` answer: trust this workspace for this process only without
    /// writing a host-local decision. Scoped to the canonical workspace
    /// identity so it can never leak across repos or survive a revoke/reset.
    pub(crate) session_workspace_trust: Option<crate::policy::WorkspaceIdentity>,
    /// Test-only replacement for filesystem discovery so onboarding tests stay
    /// deterministic and never scan the developer's `$PATH`.
    #[cfg(test)]
    pub(crate) test_discovered_agents: Option<Vec<crate::agent_discovery::DiscoveredAgent>>,
    /// Test-only config write result so onboarding tests never touch the real
    /// user config layer.
    #[cfg(test)]
    pub(crate) test_setup_config_write: Option<Result<PathBuf, String>>,
    /// Test-only server inserted after the stubbed config write instead of
    /// reloading the merged configuration from disk.
    #[cfg(test)]
    pub(crate) test_setup_server: Option<crate::config::AgentServerSettings>,
    /// Reconnect in flight: `session/update` notifications that arrive before
    /// the reconnect reply (the load replays the conversation while the
    /// thread is not registered yet) are buffered here and applied after
    /// registration.
    pub(crate) pending_replay: HashMap<String, Vec<SessionUpdate>>,
    pub(crate) bridge_tx: std_mpsc::Sender<crate::app::agent_bridge::BridgeUiMessage>,
    pub(crate) bridge_rx: std_mpsc::Receiver<crate::app::agent_bridge::BridgeUiMessage>,
    /// Cached canonical workspace roots and open-buffer path snapshot.
    pub(crate) bridge_path_snapshot_cache: crate::app::agent_bridge::BridgePathSnapshotCache,
    /// Lazily started bounded background worker pool for bridge disk work.
    pub(crate) bridge_read_worker: Option<crate::app::agent_bridge::ReadWorkerPool>,
    /// Test-only gate that parks a bridge worker to prove UI ticks stay free.
    #[cfg(test)]
    pub(crate) bridge_worker_test_gate:
        Option<std::sync::Arc<crate::app::agent_bridge::WorkerTestGate>>,
    /// Deferred agent proxy tools awaited across UI ticks (no UI-thread sleep).
    pub(crate) pending_proxy_ops:
        VecDeque<crate::app::agent_bridge::proxy_deferred::PendingProxyOp>,
    /// Shared agent terminal registry (spawned here, queried by the host).
    pub(crate) terminals: crate::app::agent_bridge::AgentTerminals,
    /// MCP proxy connection scope -> stable agent/session terminal owner.
    pub(crate) proxy_terminal_owners: BTreeMap<String, crate::app::agent_bridge::TerminalOwner>,
    /// MCP proxy connection scope -> terminal id to owner recorded when created.
    pub(crate) proxy_terminal_ids:
        BTreeMap<String, BTreeMap<String, crate::app::agent_bridge::TerminalOwner>>,
    /// Recorded agent file operations (future checkpoint/restore source).
    pub(crate) action_log: Vec<crate::app::agent_bridge::ActionLogEntry>,
    /// Session-scoped approval policy (Phase 7).
    pub(crate) approval_policy: crate::app::agent_bridge::ApprovalPolicy,
    /// Agent-proposed permission decisions (Phases 1–3); entries die with
    /// their session and never bypass mandatory confirmations.
    pub(crate) agent_permissions: crate::app::agent_bridge::AgentPermissionLedger,
    /// Privacy-safe alignment counters for `/permissions` (counts only).
    pub(crate) alignment_stats: crate::app::agent_bridge::AgentAlignmentStats,
    /// Lazy service instance. Its bounded cache dies with this pane/session scope.
    pub(crate) web_context_service: Option<Arc<dyn crate::app::agent_bridge::WebContextBackend>>,
    /// Trusted semantic config used to build `web_context_service`; a mismatch
    /// discards cached remote text and session grants before rebuilding.
    pub(crate) web_context_config_fingerprint: Option<String>,
    /// Session-local approval-dialog behavior. Entries die with their session
    /// and never persist to workspace or user configuration.
    pub(crate) approval_modes: BTreeMap<String, crate::app::agent_bridge::ToolApprovalMode>,
    /// Session-local successful-use counters for persistent rules; rows die
    /// with the session (Phase 2 command trust).
    pub(crate) usage_ledger: crate::policy::UsageLedger,
    /// Effective host-local policy snapshot. Disk changes activate only through
    /// initial load or explicit reload/persistence paths.
    pub(crate) trust_policy: std::cell::RefCell<Option<Arc<crate::policy::TrustStoreDocument>>>,
    /// Fingerprint of the unified document when `trust_policy` was loaded, so
    /// external CLI edits are noticed on the next evaluation.
    pub(crate) trust_generation:
        std::cell::RefCell<Option<crate::policy::store_layout::TrustDocumentGeneration>>,
    /// Cached workspace trust/terminal-grant snapshot for the primary root.
    pub(crate) workspace_trust_cache: std::cell::RefCell<Option<WorkspaceTrustCacheEntry>>,
    /// Canonical root the trust caches currently describe, and the buffer id
    /// that last triggered a check. Used to re-evaluate trust on repo switch.
    pub(crate) trust_workspace_root: std::cell::RefCell<Option<PathBuf>>,
    pub(crate) trust_active_buffer: std::cell::Cell<Option<u32>>,
    /// Effective pinned MCP server grants for the primary workspace. Only
    /// populated while the workspace trust decision is `trusted`; disk changes
    /// activate through initial load, reload, or explicit grant persistence.
    pub(crate) mcp_server_trust: std::cell::RefCell<Option<crate::policy::McpServerTrust>>,
    /// Phase 6 MCP state: health registry, browsing, and the proxy listener.
    pub(crate) mcp: crate::app::agents_mcp::McpPaneState,
    /// Lazily built host-bound secrets store shared by agent launch and MCP
    /// resolution; never cloned, never `Debug`.
    pub(crate) secret_store: Option<crate::secrets::SecretStore>,
    /// Secret-like resolved agent env values collected when the host config
    /// was built (phase 5); feeds stderr/diagnostics redaction.
    pub(crate) resolved_secret_values: Vec<String>,
    /// Membership index for `resolved_secret_values` to avoid duplicate clones.
    pub(crate) resolved_secret_value_set: HashSet<String>,
    /// Agent servers skipped at launch-time resolution (trust gate, missing
    /// store, missing/foreign secret), keyed by server id. Mirrors the MCP
    /// pane's `Failed` entries so the reason stays visible after the stderr
    /// warning scrolls away.
    pub(crate) launch_failures: BTreeMap<String, String>,
    /// Test-only: agent id → fake transport factory (see `tests/agent_pane.rs`).
    #[cfg(test)]
    pub(crate) test_fake_transports: BTreeMap<String, Arc<dyn ee_agent_host::FakeTransportFactory>>,
    /// Test-only: injected secrets store used at launch-time resolution
    /// instead of the real keychain-backed default.
    #[cfg(test)]
    pub(crate) test_secret_store: Option<crate::secrets::SecretStore>,
    /// Test-only: host-local trust store base directory (isolates persistent
    /// grants from real user state).
    #[cfg(test)]
    pub(crate) test_trust_store_base: Option<PathBuf>,
    /// Test-only: session-state file base directory (isolates the persisted
    /// reconnect record from real user state).
    #[cfg(test)]
    pub(crate) test_session_state_base: Option<PathBuf>,
    /// Test-only: export output base directory (isolates transcript files from user state).
    #[cfg(test)]
    pub(crate) test_export_base: Option<PathBuf>,
}

impl Default for AgentPaneState {
    fn default() -> Self {
        let (bridge_tx, bridge_rx) = std_mpsc::channel();
        Self {
            layout: AgentPaneLayout::Closed,
            threads: Vec::new(),
            archived_threads: Vec::new(),
            archived_persisted: Vec::new(),
            workspace_persisted_loaded: false,
            session_archive: std::cell::OnceCell::new(),
            active_thread: None,
            next_thread_index: 0,
            show_thoughts: true,
            status_bar_hovered: false,
            turn_changes: super::turn_changes::TurnChangesState::default(),
            terminal_attach: super::terminal_attach::TerminalAttachState::default(),
            transcript_render_cache: crate::ui::TranscriptRenderCache::default(),
            pending_sessions: BTreeMap::new(),
            next_lifecycle_operation_id: 0,
            workspace_restore: None,
            pending_draft: String::new(),
            pending_external_editor: None,
            pending_cancels: BTreeMap::new(),
            pending_session_lists: BTreeMap::new(),
            pending_session_deletes: BTreeMap::new(),
            pending_session_mcp_refreshes: BTreeMap::new(),
            pending_auth: BTreeMap::new(),
            remote_sessions: Vec::new(),

            pending_thread_action: None,
            pending_external_critic: None,
            last_verified_critique: BTreeMap::new(),
            permissions: BTreeMap::new(),
            permission_prompt_started: BTreeMap::new(),
            mode_selection: None,
            approval_mode_confirmation: None,
            session_deletion_confirmation: None,
            additional_directory_confirmation: None,
            terminal_stop_confirmation: None,
            additional_workspace_roots: BTreeSet::new(),
            external_read_roots: BTreeSet::new(),
            test_reference_cache_base: None,
            test_config_home: None,
            #[cfg(test)]
            test_sandbox_available: None,
            elicitations: BTreeMap::new(),
            approvals: VecDeque::new(),
            write_leases: crate::app::write_leases::WriteLeaseCoordinator::default(),
            next_write_turn_id: 0,
            error: None,
            startup_trust_notice: None,
            previous_editor_mode: None,
            host: None,
            created_sessions: BTreeSet::new(),
            setup_candidates: Vec::new(),
            setup_registry_candidates: Vec::new(),
            setup_registry_pending: None,
            setup_install_pending: None,
            setup_trust_pending: None,
            trust_banner_visible: std::cell::Cell::new(true),
            workspace_trust_undecided: false,
            pending_workspace_trust: None,
            session_workspace_trust: None,
            #[cfg(test)]
            test_discovered_agents: None,
            #[cfg(test)]
            test_setup_config_write: None,
            #[cfg(test)]
            test_setup_server: None,
            pending_replay: HashMap::new(),
            bridge_tx,
            bridge_rx,
            bridge_path_snapshot_cache: crate::app::agent_bridge::BridgePathSnapshotCache::default(
            ),
            bridge_read_worker: None,
            #[cfg(test)]
            bridge_worker_test_gate: None,
            pending_proxy_ops: VecDeque::new(),
            terminals: crate::app::agent_bridge::AgentTerminals::default(),
            proxy_terminal_owners: BTreeMap::new(),
            proxy_terminal_ids: BTreeMap::new(),
            action_log: Vec::new(),
            approval_policy: crate::app::agent_bridge::ApprovalPolicy::default(),
            agent_permissions: crate::app::agent_bridge::AgentPermissionLedger::default(),
            alignment_stats: crate::app::agent_bridge::AgentAlignmentStats::default(),
            web_context_service: None,
            web_context_config_fingerprint: None,
            approval_modes: BTreeMap::new(),
            usage_ledger: crate::policy::UsageLedger::default(),
            trust_policy: std::cell::RefCell::new(None),
            trust_generation: std::cell::RefCell::new(None),
            workspace_trust_cache: std::cell::RefCell::new(None),
            trust_workspace_root: std::cell::RefCell::new(None),
            trust_active_buffer: std::cell::Cell::new(None),
            mcp_server_trust: std::cell::RefCell::new(None),
            mcp: crate::app::agents_mcp::McpPaneState::default(),
            secret_store: None,
            resolved_secret_values: Vec::new(),
            resolved_secret_value_set: HashSet::new(),
            launch_failures: BTreeMap::new(),
            #[cfg(test)]
            test_fake_transports: BTreeMap::new(),
            #[cfg(test)]
            test_secret_store: None,
            #[cfg(test)]
            test_trust_store_base: None,
            #[cfg(test)]
            test_session_state_base: None,
            #[cfg(test)]
            test_export_base: None,
        }
    }
}

impl std::fmt::Debug for AgentPaneState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AgentPaneState")
            .field("layout", &self.layout)
            .field("threads", &self.threads.iter().map(|t| &t.display_name).collect::<Vec<_>>())
            .field("active_thread", &self.active_thread)
            .finish_non_exhaustive()
    }
}

impl AgentPaneState {
    pub(super) const CONNECTION_SCOPED_INTERACTION_KEY: &'static str = "";

    /// Lazily built host-bound secrets store shared by agent launch and MCP
    /// resolution. Tests inject `test_secret_store` once; production builds
    /// the real keychain-backed default on first use.
    pub(crate) fn secret_store(&mut self) -> Option<&crate::secrets::SecretStore> {
        #[cfg(test)]
        {
            if self.secret_store.is_none() {
                self.secret_store = self.test_secret_store.take();
            }
            // Test binaries merge the developer's real global config, which may
            // carry `secret://` references. Never fall back to the OS keychain
            // here: a locked keychain blocks the test process on an
            // authorization prompt. Tests that need secrets inject
            // `test_secret_store`.
            self.secret_store.as_ref()
        }
        #[cfg(not(test))]
        {
            if self.secret_store.is_none() {
                self.secret_store = match crate::secrets::SecretStore::default() {
                    Ok(store) => Some(store),
                    Err(err) => {
                        eprintln!("ee: warning: secrets store unavailable: {err}");
                        None
                    }
                };
            }
            self.secret_store.as_ref()
        }
    }

    pub(super) fn next_lifecycle_key(
        &mut self,
        agent_id: String,
        session_id: Option<String>,
    ) -> SessionLifecycleKey {
        let operation_id = self.next_lifecycle_operation_id;
        self.next_lifecycle_operation_id = self.next_lifecycle_operation_id.wrapping_add(1);
        SessionLifecycleKey { agent_id, session_id, operation_id }
    }

    /// Index of the active thread, if any.
    pub(crate) fn active_thread_index(&self) -> Option<usize> {
        self.active_thread
    }

    pub(crate) fn thread_index(&self, session_id: &str) -> Option<usize> {
        self.threads.iter().position(|thread| thread.session_id == session_id)
    }

    pub(super) fn active_session_id(&self) -> Option<&str> {
        self.active_thread_index()
            .and_then(|index| self.threads.get(index))
            .map(|thread| thread.session_id.as_str())
    }

    pub(crate) fn permission(&self) -> Option<&PermissionPrompt> {
        self.active_session_id()
            .and_then(|session_id| self.permissions.get(session_id))
            .and_then(VecDeque::front)
    }

    pub(super) fn permission_mut(&mut self) -> Option<&mut PermissionPrompt> {
        let session_id = self.active_session_id()?.to_string();
        self.permissions.get_mut(&session_id).and_then(VecDeque::front_mut)
    }

    pub(super) fn take_permission(&mut self) -> Option<PermissionPrompt> {
        let session_id = self.active_session_id()?.to_string();
        let prompt = self.permissions.get_mut(&session_id)?.pop_front();
        if self.permissions.get(&session_id).is_some_and(VecDeque::is_empty) {
            self.permissions.remove(&session_id);
        }
        prompt
    }

    pub(super) fn remove_permission(&mut self, session_id: &str, request_id: PermissionRequestId) {
        let Some(queue) = self.permissions.get_mut(session_id) else {
            return;
        };
        queue.retain(|prompt| prompt.request_id != request_id);
        if queue.is_empty() {
            self.permissions.remove(session_id);
        }
    }

    fn visible_elicitation_key(&self) -> Option<String> {
        if let Some(session_id) = self.active_session_id()
            && self.elicitations.get(session_id).is_some_and(|queue| !queue.is_empty())
        {
            return Some(session_id.to_string());
        }
        self.elicitations
            .get(Self::CONNECTION_SCOPED_INTERACTION_KEY)
            .filter(|queue| !queue.is_empty())
            .map(|_| Self::CONNECTION_SCOPED_INTERACTION_KEY.to_string())
    }

    pub(crate) fn elicitation(&self) -> Option<&ElicitationPrompt> {
        let key = self.visible_elicitation_key()?;
        self.elicitations.get(&key).and_then(VecDeque::front)
    }

    pub(super) fn elicitation_mut(&mut self) -> Option<&mut ElicitationPrompt> {
        let key = self.visible_elicitation_key()?;
        self.elicitations.get_mut(&key).and_then(VecDeque::front_mut)
    }

    pub(super) fn take_elicitation(&mut self) -> Option<ElicitationPrompt> {
        let key = self.visible_elicitation_key()?;
        let prompt = self.elicitations.get_mut(&key)?.pop_front();
        if self.elicitations.get(&key).is_some_and(VecDeque::is_empty) {
            self.elicitations.remove(&key);
        }
        prompt
    }

    pub(super) fn clear_session_interactions(&mut self, session_id: &str) {
        self.permissions.remove(session_id);
        // External read grants are app-session scoped in storage but must not
        // outlive a closed agent session (I21 fail-closed revocation).
        self.external_read_roots.clear();
        self.elicitations.remove(session_id);
        self.pending_cancels.remove(session_id);
        self.last_verified_critique.remove(session_id);
        if self
            .pending_external_critic
            .as_ref()
            .is_some_and(|pending| pending.root_session_id == session_id)
            && let Some(pending) = self.pending_external_critic.take()
        {
            let _ = pending.cancel.send(true);
        }
        self.approvals.retain(|prompt| prompt.session_id != session_id);
        self.write_leases.release_session(session_id);
    }

    /// Adds one resolved secret for redaction without duplicating storage.
    pub(crate) fn push_resolved_secret(&mut self, value: String) {
        if self.resolved_secret_value_set.insert(value.clone()) {
            self.resolved_secret_values.push(value);
        }
    }

    /// Extends resolved secret values while deduplicating.
    pub(crate) fn extend_resolved_secrets(&mut self, values: impl IntoIterator<Item = String>) {
        for value in values {
            self.push_resolved_secret(value);
        }
    }

    /// Session ids of archived threads currently held in memory.  Used to
    /// filter persisted archive records in O(1) per record instead of
    /// scanning the in-memory list for every persisted entry.
    pub(crate) fn archived_thread_session_ids(&self) -> HashSet<&str> {
        self.archived_threads.iter().map(|thread| thread.session_id.as_str()).collect()
    }

    /// Persisted archive records that are not shadowed by an in-memory
    /// archived thread, in original order.
    pub(crate) fn visible_archived_persisted(&self) -> Vec<&PersistedAgentSession> {
        let in_memory = self.archived_thread_session_ids();
        self.archived_persisted
            .iter()
            .filter(|record| !in_memory.contains(record.session_id.as_str()))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layout_parses_explicit_values_only() {
        assert_eq!(AgentPaneLayout::parse("right"), Some(AgentPaneLayout::Right));
        assert_eq!(AgentPaneLayout::parse("bottom"), Some(AgentPaneLayout::Bottom));
        assert_eq!(AgentPaneLayout::parse("full"), Some(AgentPaneLayout::Full));
        assert_eq!(AgentPaneLayout::parse("left"), None);
    }
}
