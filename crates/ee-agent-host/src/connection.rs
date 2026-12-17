//! Agent connection: one agent subprocess speaking ACP v1 over stdio.
//!
//! The connection owns:
//!
//! - the subprocess lifecycle (`command`/`args`/`env`/`cwd`, kill on drop);
//! - the ACP `initialize` handshake with strict v1-only negotiation and a
//!   bounded timeout;
//! - the session command driver (prompt, cancel, set-mode, authenticate,
//!   session/new, session/load, logout) with per-request timeouts and an
//!   explicit cancellation path for turns;
//! - concurrent prompt scheduling across sessions on one connection while
//!   preserving one active turn per session. Non-prompt commands retain FIFO
//!   driver ordering and remain responsive while prompt responses are pending;
//! - inbound dispatch: `session/update` notifications route to session
//!   threads, `session/request_permission` goes through the permission
//!   broker, and file/terminal/elicitation requests go to the registered
//!   [`ClientRequestHandler`] after a capability gate.
//!
//! The SDK's `Builder`/`ConnectionTo` machinery does the JSON-RPC framing,
//! request correlation, and response routing; this module only adapts it to
//! a tokio subprocess and the host lifecycle.

use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ee_agent_protocol::{
    Agent as AgentRole, AgentCapabilities, AuthenticateRequest, AuthenticateResponse,
    BooleanConfigOptionCapabilities, CancelNotification, CancelRequestNotification,
    Client as ClientRole, ClientCapabilities, ClientSessionCapabilities, CloseSessionRequest,
    CloseSessionResponse, CompleteElicitationNotification, ConnectMcpRequest, ConnectionTo,
    CreateElicitationRequest, CreateTerminalRequest, DeleteSessionRequest, DeleteSessionResponse,
    DisconnectMcpRequest, ElicitationCapabilities, ElicitationFormCapabilities,
    ElicitationUrlCapabilities, Error as RpcError, FileSystemCapabilities, ForkSessionRequest,
    ForkSessionResponse, Implementation, InitializeRequest, InitializeResponse,
    KillTerminalRequest, ListSessionsRequest, ListSessionsResponse, LoadSessionRequest,
    LoadSessionResponse, LogoutRequest, LogoutResponse, McpServer, McpServerAcpId, McpServerStdio,
    MessageMcpNotification, MessageMcpRequest, NewSessionRequest, NewSessionResponse,
    PromptDelivery, PromptRequest, PromptResponse, ProtocolVersion, ReadTextFileRequest,
    ReleaseTerminalRequest, RequestId, RequestPermissionOutcome, RequestPermissionRequest,
    RequestPermissionResponse, ResumeSessionRequest, ResumeSessionResponse, SessionConfigOption,
    SessionConfigOptionValue, SessionConfigOptionsCapabilities, SessionId, SessionNotification,
    SetSessionConfigOptionRequest, SetSessionConfigOptionResponse, SetSessionModeRequest,
    SetSessionModeResponse, StopReason, TerminalOutputRequest, WaitForTerminalExitRequest,
    WriteTextFileRequest, agent_capabilities_from_v2, on_receive_notification, on_receive_request,
    v2,
};
use futures::stream::{FuturesUnordered, StreamExt};
use tokio::sync::{mpsc, oneshot, watch};
use tokio_util::compat::{TokioAsyncReadCompatExt, TokioAsyncWriteCompatExt};

use crate::error::AgentError;
use crate::events::{AgentConnectionState, AgentEvent, ConnectionCloseReason, PermissionRequestId};
use crate::inbound::{ClientRequest, ClientRequestHandler, HandlerCapabilities};
use crate::mcp_over_acp::{EeProxyMode, EeProxyToolProfile, McpOverAcpRegistry};
use crate::permission::PermissionBroker;
use crate::process::{AgentProcess, AgentProcessConfig, spawn_stderr_reader};
use crate::session::{AgentThread, ThreadShared};
use crate::workspace_memory::WorkspaceMemoryHost;

/// Default timeout for the ACP `initialize` handshake.
pub const DEFAULT_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(30);
/// Default timeout for non-prompt ACP requests.
pub const DEFAULT_REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
/// Default simultaneous prompt limit for sessions sharing one connection.
pub const DEFAULT_MAX_CONCURRENT_PROMPTS: usize = 4;

/// ACP protocol selection for one connection.
///
/// The host probes v2 first under [`Self::Auto`]; an agent that rejects or
/// downgrades that handshake is reconnected on v1.  Explicit `V1`/`V2`
/// requests never probe the other surface.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ProtocolPreference {
    /// Negotiate v2 with graceful fallback to v1 (default).
    #[default]
    Auto,
    /// Require the stable v1 surface.
    V1,
    /// Require the v2 Preview surface.
    V2,
}

impl ProtocolPreference {
    /// A single wire version to request, or `None` when the connection should
    /// probe v2 and fall back to v1.
    #[must_use]
    pub const fn requested(self) -> Option<ProtocolVersion> {
        match self {
            Self::Auto => None,
            Self::V1 => Some(ProtocolVersion::V1),
            Self::V2 => Some(ProtocolVersion::V2),
        }
    }

    /// Stable config label (`auto`, `v1`, or `v2`).
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::V1 => "v1",
            Self::V2 => "v2",
        }
    }

    /// Parses a config value case-insensitively.
    ///
    /// # Errors
    ///
    /// Returns the rejected value when it is not `auto`, `v1`, or `v2`.
    pub fn parse(value: &str) -> Result<Self, String> {
        match value.trim().to_ascii_lowercase().as_str() {
            "auto" => Ok(Self::Auto),
            "v1" => Ok(Self::V1),
            "v2" => Ok(Self::V2),
            other => Err(format!("protocol must be \"auto\", \"v1\", or \"v2\", got {other:?}")),
        }
    }
}

/// Connection tuning knobs (tests use tiny timeouts).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentConnectionOptions {
    /// Timeout for `initialize` negotiation.
    pub handshake_timeout: Duration,
    /// Timeout for `session/new`, `session/load`, `session/set_mode`,
    /// `authenticate`, and `logout` requests.
    pub request_timeout: Duration,
    /// ACP protocol selection for `initialize`.
    ///
    /// `Auto` (the default) negotiates through the SDK's single-spawn protocol
    /// connector: it sends the v2 `initialize` first and reuses the same
    /// process for the v1 surface when the request is replay-safe. Explicit
    /// `V1`/`V2` pins one surface and surface negotiation failures instead of
    /// falling back.
    pub protocol: ProtocolPreference,
    /// Whether the ee MCP proxy is configured (arms ACP-native MCP-over-ACP
    /// hosting for this connection; the agent still has to advertise
    /// `mcp_capabilities.acp` before anything is served). Enabled by default;
    /// hosts opt out explicitly when they do not want editor tools exposed.
    pub ee_proxy_enabled: bool,
    /// Maximum prompt requests sent concurrently on one agent connection.
    /// Additional cross-session prompts wait FIFO; same-session overlap rejects.
    pub max_concurrent_prompts: usize,
    /// Connection-owned ee MCP tool exposure profile.
    pub ee_proxy_tool_profile: EeProxyToolProfile,
    /// Workspace-scoped sandbox applied to host-spawned stdio MCP servers.
    /// `None` means no containment is configured; a configured policy never
    /// spawns an uncontained server because
    /// [`McpProcessSandbox::spec_for`](crate::process::McpProcessSandbox::spec_for)
    /// fails closed.
    pub mcp_sandbox: Option<Arc<crate::process::McpProcessSandbox>>,
}

impl Default for AgentConnectionOptions {
    fn default() -> Self {
        Self {
            handshake_timeout: DEFAULT_HANDSHAKE_TIMEOUT,
            request_timeout: DEFAULT_REQUEST_TIMEOUT,
            protocol: ProtocolPreference::Auto,
            ee_proxy_enabled: true,
            max_concurrent_prompts: DEFAULT_MAX_CONCURRENT_PROMPTS,
            ee_proxy_tool_profile: EeProxyToolProfile::Full,
            mcp_sandbox: None,
        }
    }
}

/// Commands the session driver executes on the connection.
pub(crate) enum ConnectionCommand {
    NewSession {
        request: NewSessionRequest,
        tx: oneshot::Sender<Result<NewSessionResponse, AgentError>>,
    },
    LoadSession {
        request: LoadSessionRequest,
        tx: oneshot::Sender<Result<LoadSessionResponse, AgentError>>,
    },
    ListSessions {
        request: ListSessionsRequest,
        tx: oneshot::Sender<Result<ListSessionsResponse, AgentError>>,
    },
    DeleteSession {
        request: DeleteSessionRequest,
        tx: oneshot::Sender<Result<DeleteSessionResponse, AgentError>>,
    },
    ForkSession {
        request: ForkSessionRequest,
        tx: oneshot::Sender<Result<ForkSessionResponse, AgentError>>,
    },
    ResumeSession {
        request: ResumeSessionRequest,
        tx: oneshot::Sender<Result<ResumeSessionResponse, AgentError>>,
    },
    CloseSession {
        request: CloseSessionRequest,
        tx: oneshot::Sender<Result<CloseSessionResponse, AgentError>>,
    },
    SetMode {
        request: SetSessionModeRequest,
        tx: oneshot::Sender<Result<SetSessionModeResponse, AgentError>>,
    },
    SetConfigOption {
        request: SetSessionConfigOptionRequest,
        tx: oneshot::Sender<Result<SetSessionConfigOptionResponse, AgentError>>,
    },
    SetModel {
        request: ee_agent_protocol::SetSessionModelRequest,
        tx: oneshot::Sender<Result<ee_agent_protocol::SetSessionModelResponse, AgentError>>,
    },
    TurnDiff {
        request: ee_agent_protocol::SessionTurnDiffRequest,
        tx: oneshot::Sender<Result<ee_agent_protocol::SessionTurnDiffResponse, AgentError>>,
    },
    Authenticate {
        request: AuthenticateRequest,
        tx: oneshot::Sender<Result<AuthenticateResponse, AgentError>>,
    },
    Logout {
        request: LogoutRequest,
        tx: oneshot::Sender<Result<LogoutResponse, AgentError>>,
    },
    Prompt {
        request: PromptRequest,
        cancel: watch::Receiver<bool>,
        tx: oneshot::Sender<Result<PromptResponse, AgentError>>,
    },
    /// Delivers a prompt to a running turn (or its queue) without taking the
    /// host's per-session turn reservation.
    SteerPrompt {
        request: PromptRequest,
        tx: oneshot::Sender<Result<PromptResponse, AgentError>>,
    },
    CancelSession {
        session_id: SessionId,
    },
    Close,
}

/// Resolved v2 turn end carried by the idle `state_update`.
#[derive(Debug, Clone)]
pub(crate) struct V2TurnEnd {
    pub stop_reason: StopReason,
    pub usage: Option<ee_agent_protocol::Usage>,
    /// Structured `recoverable` payload from the server's `_meta`.
    pub recoverable: Option<serde_json::Value>,
    /// Diagnostic error message from `_meta.error` when a v2 prompt failed
    /// after acceptance.
    pub error: Option<String>,
}

/// Session update that arrived before `spawn_thread` registered the session
/// handle (for example, `AvailableCommandsUpdate` or initial `UsageUpdate`
/// emitted immediately after `session/new` or `session/fork`).
pub(crate) enum EarlySessionUpdate {
    V1(ee_agent_protocol::SessionUpdate),
    V2(v2::SessionUpdate),
}

const MAX_EARLY_UPDATE_SESSIONS: usize = 16;
const MAX_EARLY_UPDATES_PER_SESSION: usize = 64;

/// Default read-only mode ids (`agents.read_only_modes` defaults).
pub(crate) fn default_read_only_modes() -> BTreeSet<String> {
    [ee_agent_protocol::ASK_MODE_ID, ee_agent_protocol::PLAN_MODE_ID]
        .into_iter()
        .map(str::to_string)
        .collect()
}

pub(crate) struct AgentConnectionInner {
    pub agent_id: String,
    pub state: watch::Sender<AgentConnectionState>,
    pub commands: mpsc::UnboundedSender<ConnectionCommand>,
    pub broker: PermissionBroker,
    /// Read-only agent mode ids used by the ACP preflight side-effect gate.
    pub read_only_modes: BTreeSet<String>,
    pub events: mpsc::UnboundedSender<AgentEvent>,
    pub handler: Arc<dyn ClientRequestHandler>,
    pub handler_capabilities: HandlerCapabilities,
    pub workspace_memory: Arc<WorkspaceMemoryHost>,
    pub process: Arc<Mutex<Option<AgentProcess>>>,
    pub threads: Arc<Mutex<HashMap<SessionId, Arc<ThreadShared>>>>,
    /// Bounded buffer for `session/update` notifications that arrive between
    /// the agent creating a session and `spawn_thread` inserting it into
    /// `threads`. Always locked after `threads`.
    pub early_updates: Mutex<HashMap<SessionId, Vec<EarlySessionUpdate>>>,
    /// ACP-native MCP-over-ACP hosting for the ee proxy.
    pub mcp: McpOverAcpRegistry,
    /// Workspace-scoped sandbox for host-spawned stdio MCP servers.
    pub mcp_sandbox: Option<Arc<crate::process::McpProcessSandbox>>,
    /// The protocol version negotiated at `initialize` (set once the
    /// handshake succeeds); v2 turns end through `v2_turn_ends`.
    pub negotiated_protocol_version: Mutex<Option<ProtocolVersion>>,
    /// Pending v2 turn-end waiters keyed by session: the driver registers a
    /// oneshot after the prompt acknowledgment, and the idle `state_update`
    /// resolves it with the agent's stop reason, end-turn usage, and optional
    /// recoverable-pause metadata.
    pub v2_turn_ends: Mutex<HashMap<SessionId, oneshot::Sender<V2TurnEnd>>>,
    active_url_elicitations: Mutex<HashMap<String, Option<SessionId>>>,
    completed_url_elicitations: Mutex<HashSet<String>>,
    pending_client_requests: Mutex<HashMap<String, watch::Sender<bool>>>,
    pending_permission_requests: Mutex<HashMap<String, PermissionRequestId>>,
    shutdown: watch::Sender<bool>,
    closed_once: AtomicBool,
}

impl AgentConnectionInner {
    pub(crate) fn set_state(&self, state: AgentConnectionState) {
        let _ = self.state.send(state.clone());
        let _ = self
            .events
            .send(AgentEvent::ConnectionStateChanged { agent_id: self.agent_id.clone(), state });
    }

    /// Whether the agent advertised `mcp_capabilities.acp` (MCP-over-ACP
    /// support) during `initialize`.
    pub(crate) fn agent_advertises_acp(&self) -> bool {
        matches!(
            &*self.state.borrow(),
            AgentConnectionState::Ready { agent_capabilities, .. }
                if agent_capabilities.mcp_capabilities.acp
        )
    }

    /// Whether the active mode of `session_id` permits implicit side effects.
    /// A missing session or mode follows the shared vocabulary's
    /// `NotAdvertised` rule (the agent backend already decides), but a
    /// read-only or unclassified advertised id blocks auto-approval.
    pub(crate) fn session_permits_side_effects(&self, session_id: &SessionId) -> bool {
        let mode = self
            .threads
            .lock()
            .expect("threads poisoned")
            .get(session_id)
            .and_then(|thread| {
                thread.state.lock().expect("session state poisoned").current_mode.clone()
            })
            .map(|mode| mode.0.to_string());
        ee_agent_protocol::classify_mode(mode.as_deref(), &self.read_only_modes)
            .permits_trusted_side_effects()
    }

    /// Notifies all session threads and the broker that the connection is
    /// gone, so no pending work outlives the process.  Runs at most once.
    pub fn notify_connection_closed(&self, reason: ConnectionCloseReason) {
        if self.closed_once.swap(true, Ordering::SeqCst) {
            return;
        }
        self.broker.cancel_all();
        self.cancel_all_client_requests();
        self.pending_permission_requests
            .lock()
            .expect("pending permission requests poisoned")
            .clear();
        self.mcp.close_all();
        self.early_updates.lock().expect("early updates poisoned").clear();
        let threads: Vec<Arc<ThreadShared>> =
            self.threads.lock().expect("threads poisoned").values().cloned().collect();
        for thread in threads {
            thread.notify_connection_lost(reason.clone());
        }
    }

    /// Buffers a `session/update` that arrived before `spawn_thread` registered
    /// `session_id`. Caller must hold `self.threads` so `spawn_thread` cannot
    /// drain and insert concurrently.
    pub(crate) fn buffer_early_update(
        &self,
        session_id: SessionId,
        update: EarlySessionUpdate,
    ) -> bool {
        let mut early = self.early_updates.lock().expect("early updates poisoned");
        if !early.contains_key(&session_id) && early.len() >= MAX_EARLY_UPDATE_SESSIONS {
            return false;
        }
        let queue = early.entry(session_id).or_default();
        if queue.len() >= MAX_EARLY_UPDATES_PER_SESSION {
            return false;
        }
        queue.push(update);
        true
    }

    /// Removes and returns any buffered early updates for `session_id`.
    pub(crate) fn take_early_updates(&self, session_id: &SessionId) -> Vec<EarlySessionUpdate> {
        self.early_updates
            .lock()
            .expect("early updates poisoned")
            .remove(session_id)
            .unwrap_or_default()
    }

    fn child_exit_status(&self) -> Option<std::process::ExitStatus> {
        self.process
            .lock()
            .expect("process poisoned")
            .as_mut()
            .and_then(|process| process.child().try_wait().ok().flatten())
    }

    fn register_url_elicitation(&self, elicitation_id: &str, session_id: Option<SessionId>) {
        self.active_url_elicitations
            .lock()
            .expect("active url elicitations poisoned")
            .insert(elicitation_id.to_string(), session_id);
    }

    fn finish_url_elicitation(&self, elicitation_id: &str) {
        self.active_url_elicitations
            .lock()
            .expect("active url elicitations poisoned")
            .remove(elicitation_id);
        self.completed_url_elicitations
            .lock()
            .expect("completed url elicitations poisoned")
            .insert(elicitation_id.to_string());
    }

    fn complete_url_elicitation(&self, elicitation_id: &str) -> Option<Option<SessionId>> {
        let session_id = self
            .active_url_elicitations
            .lock()
            .expect("active url elicitations poisoned")
            .remove(elicitation_id)?;
        self.completed_url_elicitations
            .lock()
            .expect("completed url elicitations poisoned")
            .insert(elicitation_id.to_string());
        Some(session_id)
    }

    fn register_client_request(&self, request_id: &RequestId) -> watch::Receiver<bool> {
        let key = request_id_key(request_id);
        let (tx, rx) = watch::channel(false);
        self.pending_client_requests
            .lock()
            .expect("pending client requests poisoned")
            .insert(key, tx);
        rx
    }

    fn register_permission_request(
        &self,
        request_id: &RequestId,
        permission_id: PermissionRequestId,
    ) {
        let key = request_id_key(request_id);
        self.pending_permission_requests
            .lock()
            .expect("pending permission requests poisoned")
            .insert(key, permission_id);
    }

    fn finish_permission_request(&self, request_id: &RequestId) {
        let key = request_id_key(request_id);
        self.pending_permission_requests
            .lock()
            .expect("pending permission requests poisoned")
            .remove(&key);
    }

    fn cancel_client_request(&self, request_id: &RequestId) -> bool {
        let key = request_id_key(request_id);
        if let Some(cancel) = self
            .pending_client_requests
            .lock()
            .expect("pending client requests poisoned")
            .remove(&key)
        {
            return cancel.send(true).is_ok();
        }
        let Some(permission_id) = self
            .pending_permission_requests
            .lock()
            .expect("pending permission requests poisoned")
            .remove(&key)
        else {
            return false;
        };
        // Pending permission is answered with the spec's `cancelled` outcome
        // instead of an error; the spawned task sends the response and emits
        // `PermissionResolved` so the prompt is dismissed.
        self.broker.respond(permission_id, RequestPermissionOutcome::Cancelled)
    }

    fn finish_client_request(&self, request_id: &RequestId) {
        let key = request_id_key(request_id);
        self.pending_client_requests.lock().expect("pending client requests poisoned").remove(&key);
    }

    fn cancel_all_client_requests(&self) {
        let pending = std::mem::take(
            &mut *self.pending_client_requests.lock().expect("pending client requests poisoned"),
        );
        for cancel in pending.into_values() {
            let _ = cancel.send(true);
        }
    }
}

fn request_id_key(request_id: &RequestId) -> String {
    serde_json::to_string(request_id).unwrap_or_else(|_| format!("{request_id:?}"))
}

/// A handle to one agent connection (cloneable; the last drop kills the
/// subprocess and resolves pending requests).
#[derive(Clone)]
pub struct AgentConnection {
    pub(crate) agent_id: String,
    pub(crate) inner: Arc<AgentConnectionInner>,
}

impl std::fmt::Debug for AgentConnection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AgentConnection").field("agent_id", &self.agent_id).finish_non_exhaustive()
    }
}

mod connect;
pub(crate) use connect::ConnectionBootstrap;
mod driver;
mod inbound_dispatch;
mod introspect;
mod protocol;
mod session_servers;
mod sessions;
mod threads;

#[cfg(test)]
mod tests {
    use super::protocol::client_capabilities;
    use super::*;

    #[test]
    fn default_options_are_bounded() {
        let options = AgentConnectionOptions::default();
        assert_eq!(options.handshake_timeout, DEFAULT_HANDSHAKE_TIMEOUT);
        assert_eq!(options.request_timeout, DEFAULT_REQUEST_TIMEOUT);
    }

    /// Default connections probe the newest surface first and fall back.
    #[test]
    fn default_protocol_preference_is_auto() {
        assert_eq!(AgentConnectionOptions::default().protocol, ProtocolPreference::Auto);
    }

    #[test]
    fn protocol_preference_parses_case_insensitively() {
        assert_eq!(ProtocolPreference::parse("AUTO"), Ok(ProtocolPreference::Auto));
        assert_eq!(ProtocolPreference::parse(" v1 "), Ok(ProtocolPreference::V1));
        assert_eq!(ProtocolPreference::parse("V2"), Ok(ProtocolPreference::V2));
        assert!(ProtocolPreference::parse("v3").is_err());
        assert_eq!(ProtocolPreference::Auto.requested(), None);
        assert_eq!(ProtocolPreference::V1.requested(), Some(ProtocolVersion::V1));
        assert_eq!(ProtocolPreference::V2.requested(), Some(ProtocolVersion::V2));
    }

    #[test]
    fn client_capabilities_reflect_handler_capabilities() {
        let caps = client_capabilities(&HandlerCapabilities::all());
        assert!(caps.fs.read_text_file);
        assert!(caps.fs.write_text_file);
        assert!(caps.terminal);
        assert!(caps.elicitation.is_some());

        let none = client_capabilities(&HandlerCapabilities::none());
        assert!(!none.fs.read_text_file);
        assert!(!none.fs.write_text_file);
        assert!(!none.terminal);
        assert!(none.elicitation.is_none());
    }
}
