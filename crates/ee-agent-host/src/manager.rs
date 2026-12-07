//! Agent manager: the host entry point the editor integration (ee-cli) owns.
//!
//! The manager holds the resolved agent configurations, lazily starts
//! connections on first session creation, and never spawns a subprocess
//! unless a session is actually requested.  Dropping the manager closes
//! every connection (killing subprocesses and resolving pending work).

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use tokio::sync::mpsc;

use crate::connection::{AgentConnection, AgentConnectionOptions, ProtocolPreference};
use crate::error::AgentError;
use crate::events::AgentEvent;
use crate::inbound::ClientRequestHandler;
use crate::permission_rules::PermissionRules;
use crate::process::AgentProcessConfig;
use crate::session::AgentThread;
use crate::turn_evidence::TurnEvidence;
use crate::workspace_memory::{
    WorkspaceMemoryBulkMutationResult, WorkspaceMemoryExportDto, WorkspaceMemoryHost,
    WorkspaceMemoryHostConfig, WorkspaceMemoryHostError, WorkspaceMemoryHostStatus,
    WorkspaceMemoryMutationApproval,
};
use crate::workspace_verified_facts::{
    WorkspaceVerifiedFactCandidate, WorkspaceVerifiedFactCandidateError,
    WorkspaceVerifiedSourceIdentity, derive_workspace_verified_fact_candidates,
};
use ee_agent_orchestrator::{
    ContextPack, ContextPackBuilder, WorkspaceContextFact, WorkspaceFactAuthority,
    WorkspaceFactFreshness, WorkspaceFactSelectionReason, WorkspaceFactState,
    WorkspaceRecallContext,
};
use ee_mcp::{WorkspaceFact, WorkspaceFactMutationResult, WorkspaceFactsResult};

#[cfg(feature = "test-utils")]
use crate::fake::FakeAgentTransport;

/// Builds one fake agent transport for a connection (test-utils only).
///
/// Implementations call [`crate::fake::FakeAgent::spawn`] and return the
/// transport; keeping the spawned [`crate::fake::FakeAgent`] handle is the
/// caller's responsibility (via interior mutability) so tests can assert on
/// the host's requests.
#[cfg(feature = "test-utils")]
pub trait FakeTransportFactory: Send + Sync + 'static {
    /// Builds the transport for one connection.
    fn build(&self) -> FakeAgentTransport;
}

/// Resolved agents-mode configuration the manager operates on.
#[derive(Clone)]
pub struct AgentManagerConfig {
    /// Agent id → launch config.
    pub agents: BTreeMap<String, AgentProcessConfig>,
    /// Agent id → ACP protocol preference. Missing entries use the caller's
    /// default (auto-negotiation).
    pub protocols: BTreeMap<String, ProtocolPreference>,
    /// Whether the ee MCP proxy is configured (arms ACP-native MCP-over-ACP
    /// hosting on every connection; the agent still has to advertise
    /// `mcp_capabilities.acp`). Enabled by default.
    pub ee_proxy_enabled: bool,
    /// Resolved workspace-memory settings. The editor enables memory by
    /// default via `[agents.workspace_memory]`; hosts may opt out explicitly.
    pub workspace_memory: WorkspaceMemoryHostConfig,
    /// Declarative permission rules honored before any ACP
    /// `session/request_permission` round-trip. Empty rules ask every time.
    pub permission_rules: Arc<PermissionRules>,
    /// Optional unified ACP permission policy. When set, it replaces the
    /// declarative wildcard preflight with the same evaluator the host bridge
    /// uses, including built-in safeguards and workspace gates.
    pub acp_permission_decider: Option<Arc<dyn crate::permission::AcpPermissionDecider>>,
    /// Agent modes that never receive implicit write/execution auto-approval.
    /// The host preflight consults this for the active session mode.
    pub read_only_modes: std::collections::BTreeSet<String>,
    /// Long-lived external MCP client shared with the editor's MCP host. When
    /// set, ACP-mediated external servers reuse its connections instead of
    /// spawning a second child process.
    pub mcp_pool: Option<Arc<ee_mcp::McpClientManager>>,
    /// Test-only: agent id → fake transport factory.  When present for an
    /// agent, the manager connects over the fake transport instead of
    /// spawning a subprocess.
    #[cfg(feature = "test-utils")]
    pub fake_transports: BTreeMap<String, Arc<dyn FakeTransportFactory>>,
}

impl Default for AgentManagerConfig {
    fn default() -> Self {
        Self {
            agents: BTreeMap::new(),
            protocols: BTreeMap::new(),
            ee_proxy_enabled: true,
            workspace_memory: WorkspaceMemoryHostConfig::default(),
            permission_rules: Arc::new(PermissionRules::default()),
            acp_permission_decider: None,
            read_only_modes: crate::connection::default_read_only_modes(),
            mcp_pool: None,
            #[cfg(feature = "test-utils")]
            fake_transports: BTreeMap::new(),
        }
    }
}

impl std::fmt::Debug for AgentManagerConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AgentManagerConfig")
            .field("agents", &self.agents.keys().collect::<Vec<_>>())
            .finish_non_exhaustive()
    }
}

/// Owns lazy agent connections and session creation.
#[derive(Clone)]
pub struct AgentManager {
    config: Arc<std::sync::RwLock<AgentManagerConfig>>,
    handler: Arc<dyn ClientRequestHandler>,
    events: mpsc::UnboundedSender<AgentEvent>,
    options: AgentConnectionOptions,
    workspace_memory: Arc<WorkspaceMemoryHost>,
    permission_rules: Arc<Mutex<Arc<PermissionRules>>>,
    acp_permission_decider: Arc<Mutex<Option<Arc<dyn crate::permission::AcpPermissionDecider>>>>,
    connections: Arc<Mutex<BTreeMap<String, AgentConnection>>>,
}

impl std::fmt::Debug for AgentManager {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AgentManager")
            .field(
                "agents",
                &self
                    .config
                    .read()
                    .expect("manager config poisoned")
                    .agents
                    .keys()
                    .collect::<Vec<_>>(),
            )
            .finish_non_exhaustive()
    }
}

impl AgentManager {
    /// Creates a manager over the resolved config.
    ///
    /// No subprocess is started here; connections start lazily on
    /// [`Self::new_session`].
    #[must_use]
    pub fn new(
        config: AgentManagerConfig,
        handler: Arc<dyn ClientRequestHandler>,
        events: mpsc::UnboundedSender<AgentEvent>,
    ) -> Self {
        Self::with_options(config, handler, events, AgentConnectionOptions::default())
    }

    /// Creates a manager with explicit connection tuning (tests).
    #[must_use]
    pub fn with_options(
        config: AgentManagerConfig,
        handler: Arc<dyn ClientRequestHandler>,
        events: mpsc::UnboundedSender<AgentEvent>,
        options: AgentConnectionOptions,
    ) -> Self {
        let workspace_memory = WorkspaceMemoryHost::new(&config.workspace_memory);
        Self::with_options_and_workspace_memory(config, handler, events, options, workspace_memory)
    }

    fn with_options_and_workspace_memory(
        config: AgentManagerConfig,
        handler: Arc<dyn ClientRequestHandler>,
        events: mpsc::UnboundedSender<AgentEvent>,
        options: AgentConnectionOptions,
        workspace_memory: Arc<WorkspaceMemoryHost>,
    ) -> Self {
        Self {
            permission_rules: Arc::new(Mutex::new(config.permission_rules.clone())),
            acp_permission_decider: Arc::new(Mutex::new(config.acp_permission_decider.clone())),
            config: Arc::new(std::sync::RwLock::new(config)),
            handler,
            events,
            options,
            workspace_memory,
            connections: Arc::new(Mutex::new(BTreeMap::new())),
        }
    }

    /// Replaces the ACP permission rules on every live connection and on
    /// connections created later. Used after workspace trust or saved permits
    /// change so revocation takes effect without restarting the host.
    pub fn set_permission_rules(&self, rules: Arc<PermissionRules>) {
        *self.permission_rules.lock().expect("permission rules poisoned") = rules.clone();
        for connection in self.connections.lock().expect("connections poisoned").values() {
            connection.set_permission_rules(rules.clone());
        }
    }

    /// Replaces the unified ACP permission policy on every live connection.
    pub fn set_acp_permission_decider(
        &self,
        decider: Option<Arc<dyn crate::permission::AcpPermissionDecider>>,
    ) {
        *self.acp_permission_decider.lock().expect("permission decider poisoned") = decider.clone();
        for connection in self.connections.lock().expect("connections poisoned").values() {
            connection.set_acp_permission_decider(decider.clone());
        }
    }

    /// Shares the editor's long-lived external MCP client with every live ACP
    /// connection. External servers then reuse one child process instead of
    /// spawning a duplicate per host.
    pub fn set_mcp_pool(&self, pool: Option<Arc<ee_mcp::McpClientManager>>) {
        self.config.write().expect("manager config poisoned").mcp_pool = pool.clone();
        let connections: Vec<AgentConnection> =
            self.connections.lock().expect("connections poisoned").values().cloned().collect();
        for connection in connections {
            connection.set_mcp_pool(pool.clone());
        }
    }

    fn permission_rules(&self) -> Arc<PermissionRules> {
        self.permission_rules.lock().expect("permission rules poisoned").clone()
    }

    fn acp_permission_decider(&self) -> Option<Arc<dyn crate::permission::AcpPermissionDecider>> {
        self.acp_permission_decider.lock().expect("permission decider poisoned").clone()
    }

    /// Sanitized workspace-memory status. Never exposes database path or raw storage errors.
    #[must_use]
    pub fn workspace_memory_status(&self) -> WorkspaceMemoryHostStatus {
        self.workspace_memory.status()
    }

    /// Applies a live workspace-memory enable/disable without restarting the
    /// host or closing sessions. A failed enable keeps the previous state.
    pub fn set_workspace_memory_config(
        &self,
        config: &WorkspaceMemoryHostConfig,
    ) -> Result<(), WorkspaceMemoryHostError> {
        self.workspace_memory.reconfigure(config)
    }

    /// Replaces the resolved launch/protocol/MCP settings without restarting
    /// the process. Connections whose launch config changed (or that were
    /// removed) are closed; unchanged live sessions stay connected. Rebuilt
    /// permission rules and the unified ACP decider are applied to every live
    /// connection so a `/reload` or trust change takes effect immediately.
    pub async fn reconfigure(&self, config: AgentManagerConfig) {
        let permission_rules = config.permission_rules.clone();
        let acp_permission_decider = config.acp_permission_decider.clone();
        let mcp_pool = config.mcp_pool.clone();
        let changed = {
            let mut guard = self.config.write().expect("manager config poisoned");
            let mut changed = Vec::new();
            for id in guard.agents.keys() {
                if config.agents.get(id) != guard.agents.get(id) {
                    changed.push(id.clone());
                }
            }
            changed
                .extend(config.agents.keys().filter(|id| !guard.agents.contains_key(*id)).cloned());
            let protocols_changed = config.protocols != guard.protocols;
            let read_only_changed = config.read_only_modes != guard.read_only_modes;
            let proxy_changed = config.ee_proxy_enabled != guard.ee_proxy_enabled;
            *guard = config;
            if protocols_changed || read_only_changed || proxy_changed {
                // Protocol preference, proxy arming, and the read-only mode set
                // are captured when a connection starts. Reconnect every live
                // connection so the change is not silently ignored.
                changed
                    .extend(self.connections.lock().expect("connections poisoned").keys().cloned());
            }
            changed
        };
        // Live connections keep their sessions but see the rebuilt authority.
        self.set_permission_rules(permission_rules);
        self.set_acp_permission_decider(acp_permission_decider);
        self.set_mcp_pool(mcp_pool);
        for id in changed {
            self.close_agent(&id).await;
        }
    }

    /// Returns the resolved launch config for one configured agent.
    ///
    /// Used by runtime surfaces that need to re-invoke the agent binary with
    /// the same resolved environment (for example model-choice probing).
    #[must_use]
    pub fn agent_config(&self, agent_id: &str) -> Option<AgentProcessConfig> {
        self.config.read().expect("manager config poisoned").agents.get(agent_id).cloned()
    }

    /// Lists bounded active facts from configured primary workspace.
    pub fn workspace_memory_list(
        &self,
        limit: usize,
    ) -> Result<WorkspaceFactsResult, WorkspaceMemoryHostError> {
        self.workspace_memory.list_primary(limit)
    }

    /// Recalls bounded matching facts from configured primary workspace.
    pub fn workspace_memory_recall(
        &self,
        query: impl Into<String>,
        limit: usize,
    ) -> Result<WorkspaceFactsResult, WorkspaceMemoryHostError> {
        self.workspace_memory.recall_primary(query.into(), limit)
    }

    /// Builds a context pack after bounded workspace-memory recall.
    ///
    /// Every deterministic query is bounded by the context-pack fact cap. Any
    /// recall or DTO validation failure discards the complete recall set.
    #[must_use]
    pub fn build_context_pack_with_workspace_recall(
        &self,
        builder: ContextPackBuilder,
        context: &WorkspaceRecallContext,
    ) -> ContextPack {
        let include_stale = context.freshness_policy
            == ee_agent_orchestrator::WorkspaceRecallFreshnessPolicy::IncludePotentiallyStaleWithWarning;
        build_context_pack_with_workspace_recaller(builder, context, |query, limit| {
            self.workspace_memory.recall_primary_with_stale(query.to_string(), limit, include_stale)
        })
    }

    /// Reads one exact `default` namespace fact from configured primary workspace.
    pub fn workspace_memory_read(
        &self,
        key: impl Into<String>,
    ) -> Result<WorkspaceFact, WorkspaceMemoryHostError> {
        self.workspace_memory.read_primary(key.into())
    }

    /// Stores one explicitly confirmed user assertion in configured primary workspace.
    pub fn workspace_memory_remember_approved(
        &self,
        key: impl Into<String>,
        value: impl Into<String>,
        approval: WorkspaceMemoryMutationApproval,
    ) -> Result<WorkspaceFactMutationResult, WorkspaceMemoryHostError> {
        self.workspace_memory.remember_primary_approved(key.into(), value.into(), approval)
    }

    /// Stores one explicitly confirmed replacement for an existing exact key.
    pub fn workspace_memory_replace_approved(
        &self,
        key: impl Into<String>,
        value: impl Into<String>,
        approval: WorkspaceMemoryMutationApproval,
    ) -> Result<WorkspaceFactMutationResult, WorkspaceMemoryHostError> {
        self.workspace_memory.replace_primary_approved(key.into(), value.into(), approval)
    }

    /// Derives narrow host-verified candidates from one immutable turn snapshot.
    pub fn workspace_memory_derive_verified_candidates(
        &self,
        evidence: &TurnEvidence,
    ) -> Result<Vec<WorkspaceVerifiedFactCandidate>, WorkspaceVerifiedFactCandidateError> {
        derive_workspace_verified_fact_candidates(evidence)
    }

    /// Revalidates evidence proof, then stores one explicitly approved candidate.
    pub fn workspace_memory_promote_verified_approved(
        &self,
        candidate: WorkspaceVerifiedFactCandidate,
        evidence: &TurnEvidence,
        approval: WorkspaceMemoryMutationApproval,
    ) -> Result<WorkspaceFactMutationResult, WorkspaceMemoryHostError> {
        self.workspace_memory.promote_verified_primary_approved(candidate, evidence, approval)
    }

    /// Marks revision-bound facts stale after host observes changed source identity.
    pub fn workspace_memory_invalidate_verified_source(
        &self,
        observed: WorkspaceVerifiedSourceIdentity,
    ) -> Result<WorkspaceMemoryBulkMutationResult, WorkspaceMemoryHostError> {
        self.workspace_memory.invalidate_verified_source(observed)
    }

    /// Forgets all versions of one explicitly confirmed exact key.
    pub fn workspace_memory_forget_approved(
        &self,
        key: impl Into<String>,
        approval: WorkspaceMemoryMutationApproval,
    ) -> Result<WorkspaceFactMutationResult, WorkspaceMemoryHostError> {
        self.workspace_memory.forget_primary_approved(key.into(), approval)
    }

    /// Retracts one explicitly confirmed active exact key.
    pub fn workspace_memory_retract_approved(
        &self,
        key: impl Into<String>,
        approval: WorkspaceMemoryMutationApproval,
    ) -> Result<WorkspaceFactMutationResult, WorkspaceMemoryHostError> {
        self.workspace_memory.retract_primary_approved(key.into(), approval)
    }

    /// Clears configured primary workspace after explicit frontend confirmation.
    pub fn workspace_memory_clear_approved(
        &self,
        approval: WorkspaceMemoryMutationApproval,
    ) -> Result<WorkspaceMemoryBulkMutationResult, WorkspaceMemoryHostError> {
        self.workspace_memory.clear_primary_approved(approval)
    }

    /// Applies configured retention to expired and historical records.
    pub fn workspace_memory_prune_approved(
        &self,
        approval: WorkspaceMemoryMutationApproval,
    ) -> Result<WorkspaceMemoryBulkMutationResult, WorkspaceMemoryHostError> {
        self.workspace_memory.prune_primary_approved(approval)
    }

    /// Exports configured primary workspace after explicit frontend confirmation.
    pub fn workspace_memory_export_approved(
        &self,
        include_values: bool,
        approval: WorkspaceMemoryMutationApproval,
    ) -> Result<WorkspaceMemoryExportDto, WorkspaceMemoryHostError> {
        self.workspace_memory.export_primary_approved(include_values, approval)
    }

    /// Imports a versioned export after explicit frontend confirmation.
    pub fn workspace_memory_import_approved(
        &self,
        export: WorkspaceMemoryExportDto,
        approval: WorkspaceMemoryMutationApproval,
    ) -> Result<WorkspaceMemoryBulkMutationResult, WorkspaceMemoryHostError> {
        self.workspace_memory.import_primary_approved(export, approval)
    }

    /// The configured agent ids.
    #[must_use]
    pub fn agent_ids(&self) -> Vec<String> {
        let config = self.config.read().expect("manager config poisoned");
        config.agents.keys().cloned().collect()
    }

    /// Whether `agent_id` is configured.
    #[must_use]
    pub fn has_agent(&self, agent_id: &str) -> bool {
        self.config.read().expect("manager config poisoned").agents.contains_key(agent_id)
    }

    /// Current state of an already-live connection.
    ///
    /// Returns `None` without starting the configured agent when no connection
    /// exists yet. Picker and status UIs use this to preserve lazy startup.
    #[must_use]
    pub fn connection_state(&self, agent_id: &str) -> Option<crate::events::AgentConnectionState> {
        self.connections
            .lock()
            .expect("connections poisoned")
            .get(agent_id)
            .map(AgentConnection::state)
    }

    /// Forwards one bounded plugin health/status report to the frontend.
    ///
    /// Providers produce the report from their own `AgentPluginHost`; this
    /// method never executes plugins and never inspects workspace content.
    pub fn publish_plugin_status(
        &self,
        agent_id: impl Into<String>,
        report: ee_agent_orchestrator::plugin_runtime::AgentHealthReport,
    ) {
        let _ = self.events.send(AgentEvent::PluginStatusChanged {
            agent_id: agent_id.into(),
            report: Box::new(report),
        });
    }

    /// The default agent id (`agents.default_agent` resolved by the caller),
    /// falling back to the single configured agent when unambiguous.
    #[must_use]
    pub fn resolve_default_agent(&self, default_agent: Option<&str>) -> Option<String> {
        let config = self.config.read().expect("manager config poisoned");
        if let Some(default) = default_agent {
            return config.agents.contains_key(default).then(|| default.to_string());
        }
        match config.agents.len() {
            1 => config.agents.keys().next().cloned(),
            _ => None,
        }
    }

    /// Resolves the per-agent ACP protocol preference, falling back to the
    /// caller default when the agent has no explicit override.
    fn protocol_preference_for(
        &self,
        agent_id: &str,
        fallback: ProtocolPreference,
    ) -> ProtocolPreference {
        self.config
            .read()
            .expect("manager config poisoned")
            .protocols
            .get(agent_id)
            .copied()
            .unwrap_or(fallback)
    }

    /// The configured ACP protocol preference for `agent_id`.
    ///
    /// This never starts the connection; pickers and status reports use it to
    /// show the configured value next to the negotiated wire version.
    #[must_use]
    pub fn protocol_preference(&self, agent_id: &str) -> ProtocolPreference {
        self.protocol_preference_for(agent_id, self.options.protocol)
    }

    /// The ACP version negotiated by an already-live connection.
    ///
    /// Returns `None` without starting the agent when no connection exists yet
    /// or the handshake has not completed.
    #[must_use]
    pub fn negotiated_protocol_version(
        &self,
        agent_id: &str,
    ) -> Option<ee_agent_protocol::ProtocolVersion> {
        self.connections
            .lock()
            .expect("connections poisoned")
            .get(agent_id)
            .and_then(AgentConnection::negotiated_protocol_version)
    }

    /// Capabilities advertised by an already-live connection.
    ///
    /// Returns `None` without starting the agent when no connection exists yet
    /// or the handshake has not completed.
    #[must_use]
    pub fn negotiated_agent_capabilities(
        &self,
        agent_id: &str,
    ) -> Option<ee_agent_protocol::AgentCapabilities> {
        self.connections
            .lock()
            .expect("connections poisoned")
            .get(agent_id)
            .and_then(AgentConnection::agent_capabilities)
    }

    /// Agent implementation metadata (ACP initialize `agentInfo`) from an
    /// already-live connection. Returns `None` without starting the agent.
    #[must_use]
    pub fn negotiated_agent_info(
        &self,
        agent_id: &str,
    ) -> Option<ee_agent_protocol::Implementation> {
        self.connections
            .lock()
            .expect("connections poisoned")
            .get(agent_id)
            .and_then(AgentConnection::agent_info)
    }

    /// Authentication methods advertised by an already-live connection.
    ///
    /// Returns an empty list without starting the agent when no connection
    /// exists yet or the handshake has not completed.
    #[must_use]
    pub fn auth_methods(&self, agent_id: &str) -> Vec<ee_agent_protocol::AuthMethod> {
        self.connections
            .lock()
            .expect("connections poisoned")
            .get(agent_id)
            .map(AgentConnection::auth_methods)
            .unwrap_or_default()
    }

    /// Returns the live connection for `agent_id`, starting it lazily when
    /// needed.
    ///
    /// # Errors
    ///
    /// Fails when the agent is not configured or the subprocess cannot
    /// start.
    pub async fn connection(&self, agent_id: &str) -> Result<AgentConnection, AgentError> {
        let mut options = self.options.clone();
        options.ee_proxy_enabled =
            self.config.read().expect("manager config poisoned").ee_proxy_enabled;
        self.connection_with_options(agent_id, options).await
    }

    /// Like [`Self::connection`] with explicit options (the config's
    /// `ee_proxy_enabled` still wins over the caller's options).
    async fn connection_with_options(
        &self,
        agent_id: &str,
        options: AgentConnectionOptions,
    ) -> Result<AgentConnection, AgentError> {
        let mut options = options;
        let (proxy_enabled, protocol, process) = {
            let config = self.config.read().expect("manager config poisoned");
            (
                config.ee_proxy_enabled,
                config.protocols.get(agent_id).copied().unwrap_or(options.protocol),
                config.agents.get(agent_id).cloned(),
            )
        };
        #[cfg(feature = "test-utils")]
        let fake = self
            .config
            .read()
            .expect("manager config poisoned")
            .fake_transports
            .get(agent_id)
            .cloned();
        options.ee_proxy_enabled = proxy_enabled;
        options.protocol = protocol;
        if let Some(connection) =
            self.connections.lock().expect("connections poisoned").get(agent_id)
        {
            return Ok(connection.clone());
        }
        let config = process.ok_or_else(|| AgentError::UnknownAgent(agent_id.to_string()))?;
        #[cfg(feature = "test-utils")]
        if let Some(factory) = fake {
            let factory = factory.clone();
            let connection = AgentConnection::connect_with_transport_factory(
                ee_agent_host_bootstrap(
                    self,
                    agent_id,
                    options,
                    self.permission_rules(),
                    self.acp_permission_decider(),
                ),
                move || factory.build(),
            )
            .await?;
            self.connections
                .lock()
                .expect("connections poisoned")
                .insert(agent_id.to_string(), connection.clone());
            return Ok(connection);
        }
        let connection = AgentConnection::connect_with_workspace_memory_and_rules(
            config,
            ee_agent_host_bootstrap(
                self,
                agent_id,
                options,
                self.permission_rules(),
                self.acp_permission_decider(),
            ),
        )
        .await?;
        self.connections
            .lock()
            .expect("connections poisoned")
            .insert(agent_id.to_string(), connection.clone());
        Ok(connection)
    }

    /// Starts a new session on `agent_id` (lazily starting the connection).
    ///
    /// `worktree_roots` are absolute paths; the first root becomes the ACP
    /// `cwd` and the rest are forwarded as `additionalDirectories`.
    /// `mcp_servers` are forwarded as ACP `session/new` `mcpServers` (the
    /// agent connects to them directly; ee never starts them itself here).
    /// `ee_proxy_stdio_fallback` carries the stdio `ee --mcp-proxy` entry
    /// when proxy mode is configured; the host swaps it for an ACP-native
    /// [`ee_agent_protocol::McpServer::Acp`] entry when the agent supports
    /// MCP-over-ACP.
    ///
    /// # Errors
    ///
    /// Fails when the agent is unknown, the connection handshake fails, or
    /// the agent rejects `session/new`.
    pub async fn new_session(
        &self,
        agent_id: &str,
        worktree_roots: Vec<PathBuf>,
        mcp_servers: Vec<ee_agent_protocol::McpServer>,
        ee_proxy_stdio_fallback: Option<ee_agent_protocol::McpServerStdio>,
    ) -> Result<AgentThread, AgentError> {
        self.connection(agent_id)
            .await?
            .new_session(worktree_roots, mcp_servers, ee_proxy_stdio_fallback)
            .await
    }

    /// Forks an existing session into a new one; only when the agent advertises
    /// `sessionCapabilities.fork`.
    ///
    /// # Errors
    ///
    /// Fails when the capability is missing, roots are invalid, or the agent
    /// rejects the fork.
    pub async fn fork_session(
        &self,
        agent_id: &str,
        parent_session_id: ee_agent_protocol::SessionId,
        worktree_roots: Vec<PathBuf>,
        mcp_servers: Vec<ee_agent_protocol::McpServer>,
        ee_proxy_stdio_fallback: Option<ee_agent_protocol::McpServerStdio>,
    ) -> Result<AgentThread, AgentError> {
        self.connection(agent_id)
            .await?
            .fork_session(parent_session_id, worktree_roots, mcp_servers, ee_proxy_stdio_fallback)
            .await
    }

    /// Loads an existing session; only when the agent advertises the
    /// `load_session` capability.
    ///
    /// # Errors
    ///
    /// Fails when the capability is missing, roots are invalid, or the agent
    /// rejects the load.
    pub async fn load_session(
        &self,
        agent_id: &str,
        session_id: ee_agent_protocol::SessionId,
        cwd: PathBuf,
        additional_directories: Vec<PathBuf>,
        mcp_servers: Vec<ee_agent_protocol::McpServer>,
        ee_proxy_stdio_fallback: Option<ee_agent_protocol::McpServerStdio>,
    ) -> Result<AgentThread, AgentError> {
        self.connection(agent_id)
            .await?
            .load_session(
                session_id,
                cwd,
                additional_directories,
                mcp_servers,
                ee_proxy_stdio_fallback,
            )
            .await
    }

    /// Lists existing sessions on `agent_id`; only when the agent advertises
    /// `sessionCapabilities.list`.
    pub async fn list_sessions(
        &self,
        agent_id: &str,
        cwd: Option<PathBuf>,
        cursor: Option<String>,
    ) -> Result<ee_agent_protocol::ListSessionsResponse, AgentError> {
        self.connection(agent_id).await?.list_sessions(cwd, cursor).await
    }

    /// Deletes one existing session on `agent_id`; only when the agent
    /// advertises `sessionCapabilities.delete`.
    pub async fn delete_session(
        &self,
        agent_id: &str,
        session_id: ee_agent_protocol::SessionId,
    ) -> Result<ee_agent_protocol::DeleteSessionResponse, AgentError> {
        self.connection(agent_id).await?.delete_session(session_id).await
    }

    /// Authenticates one advertised auth method on `agent_id`.
    pub async fn authenticate(
        &self,
        agent_id: &str,
        method_id: ee_agent_protocol::AuthMethodId,
    ) -> Result<ee_agent_protocol::AuthenticateResponse, AgentError> {
        self.connection(agent_id).await?.authenticate(method_id).await
    }

    /// Logs out the current authentication on `agent_id`; only when the agent
    /// advertises `auth.logout` (v1) or auth methods (v2).
    pub async fn logout(
        &self,
        agent_id: &str,
    ) -> Result<ee_agent_protocol::LogoutResponse, AgentError> {
        self.connection(agent_id).await?.logout().await
    }

    /// Resumes one existing session on `agent_id`; only when the agent
    /// advertises `sessionCapabilities.resume`.
    pub async fn resume_session(
        &self,
        agent_id: &str,
        session_id: ee_agent_protocol::SessionId,
        cwd: PathBuf,
        additional_directories: Vec<PathBuf>,
        mcp_servers: Vec<ee_agent_protocol::McpServer>,
        ee_proxy_stdio_fallback: Option<ee_agent_protocol::McpServerStdio>,
    ) -> Result<AgentThread, AgentError> {
        self.connection(agent_id)
            .await?
            .resume_session(
                session_id,
                cwd,
                additional_directories,
                mcp_servers,
                ee_proxy_stdio_fallback,
            )
            .await
    }

    /// Closes one active session on `agent_id`; only when the agent
    /// advertises `sessionCapabilities.close`.
    pub async fn close_session(
        &self,
        agent_id: &str,
        session_id: ee_agent_protocol::SessionId,
    ) -> Result<ee_agent_protocol::CloseSessionResponse, AgentError> {
        self.connection(agent_id).await?.close_session(session_id).await
    }

    /// Closes the connection for `agent_id` (kills the subprocess, resolves
    /// pending work).  Idempotent.
    pub async fn close_agent(&self, agent_id: &str) {
        let connection = self.connections.lock().expect("connections poisoned").remove(agent_id);
        if let Some(connection) = connection {
            connection.close().await;
        }
    }

    /// Closes every connection.  Called on app shutdown.
    pub async fn shutdown(&self) {
        let connections = {
            let mut guard = self.connections.lock().expect("connections poisoned");
            std::mem::take(&mut *guard)
        };
        for (_, connection) in connections {
            connection.close().await;
        }
    }

    pub(crate) fn handler_for_isolated_connection(&self) -> Arc<dyn ClientRequestHandler> {
        self.handler.clone()
    }

    pub(crate) fn connection_options(&self) -> AgentConnectionOptions {
        self.options.clone()
    }

    /// Builds a lazy isolated manager for one configured agent using a distinct
    /// inbound handler and connection profile. Used by host-owned ephemeral
    /// critic work so root sessions and critic sessions never share process,
    /// connection, permission, MCP, or thread state.
    pub(crate) fn isolated_for_agent(
        &self,
        agent_id: &str,
        handler: Arc<dyn ClientRequestHandler>,
        options: AgentConnectionOptions,
    ) -> Result<Self, AgentError> {
        let snapshot = self.config.read().expect("manager config poisoned").clone();
        let process = snapshot
            .agents
            .get(agent_id)
            .cloned()
            .ok_or_else(|| AgentError::UnknownAgent(agent_id.to_string()))?;
        let config = AgentManagerConfig {
            agents: BTreeMap::from([(agent_id.to_string(), process)]),
            protocols: snapshot
                .protocols
                .get(agent_id)
                .map(|version| BTreeMap::from([(agent_id.to_string(), *version)]))
                .unwrap_or_default(),
            ee_proxy_enabled: snapshot.ee_proxy_enabled,
            workspace_memory: snapshot.workspace_memory.clone(),
            permission_rules: self.permission_rules(),
            acp_permission_decider: self.acp_permission_decider(),
            read_only_modes: snapshot.read_only_modes.clone(),
            mcp_pool: snapshot.mcp_pool.clone(),
            #[cfg(feature = "test-utils")]
            fake_transports: snapshot
                .fake_transports
                .get(agent_id)
                .map(|factory| BTreeMap::from([(agent_id.to_string(), factory.clone())]))
                .unwrap_or_default(),
        };
        // Ephemeral critic lifecycle must never appear as a root/editor thread.
        // Dropped receiver intentionally makes critic events private; broker emits
        // only verified, privacy-safe critic outcomes through its own channel.
        let (events, _private_events) = mpsc::unbounded_channel();
        Ok(Self::with_options_and_workspace_memory(
            config,
            handler,
            events,
            options,
            self.workspace_memory.clone(),
        ))
    }

    /// Number of live connections (tests and status lines).
    #[must_use]
    pub fn live_connection_count(&self) -> usize {
        self.connections.lock().expect("connections poisoned").len()
    }
}

/// Production-callable bounded-recall integration with an injectable retrieval seam.
///
/// Host adapters can use this when recall transport differs from [`AgentManager`].
/// Any retrieval or malformed fact fails closed to an empty workspace-memory section.
#[must_use]
pub fn build_context_pack_with_workspace_recaller<E>(
    mut builder: ContextPackBuilder,
    context: &WorkspaceRecallContext,
    mut recall: impl FnMut(&str, usize) -> Result<WorkspaceFactsResult, E>,
) -> ContextPack {
    if let Some(task) = &context.active_task {
        builder = builder.with_active_task(task);
    }
    builder = builder
        .with_focus_keys(&context.focus_keys)
        .with_workspace_memory_freshness_policy(context.freshness_policy);

    let mut facts = Vec::new();
    let mut failed = false;
    for query in context.deterministic_queries() {
        match recall(&query, ee_agent_orchestrator::DEFAULT_MAX_WORKSPACE_MEMORY_FACTS) {
            Ok(result) => {
                for fact in result.facts {
                    match workspace_context_fact(fact) {
                        Some(fact)
                            if !facts.iter().any(|existing: &WorkspaceContextFact| {
                                existing.key == fact.key && existing.source_id == fact.source_id
                            }) =>
                        {
                            facts.push(fact);
                        }
                        Some(_) => {}
                        None => {
                            failed = true;
                            break;
                        }
                    }
                }
            }
            Err(_) => failed = true,
        }
        if failed {
            break;
        }
    }

    if failed {
        builder.with_workspace_memory_result::<()>(Err(())).build()
    } else {
        builder.with_workspace_memory_result::<()>(Ok(facts)).build()
    }
}

fn workspace_context_fact(fact: WorkspaceFact) -> Option<WorkspaceContextFact> {
    if fact.namespace != "default"
        || fact.key.trim().is_empty()
        || fact.value.trim().is_empty()
        || fact.provenance.source_kind.trim().is_empty()
        || fact.provenance.source_id.trim().is_empty()
    {
        return None;
    }
    let authority = match fact.authority.as_str() {
        "user_asserted" => WorkspaceFactAuthority::UserAsserted,
        "host_verified" => WorkspaceFactAuthority::HostVerified,
        "agent_candidate" => WorkspaceFactAuthority::AgentCandidate,
        _ => return None,
    };
    let freshness = match fact.freshness.as_str() {
        "current" => WorkspaceFactFreshness::Current,
        "revision_bound" => WorkspaceFactFreshness::RevisionBound,
        "stale" => WorkspaceFactFreshness::Stale,
        _ => return None,
    };
    let state = match fact.state.as_str() {
        "candidate" => WorkspaceFactState::Candidate,
        "active" => WorkspaceFactState::Active,
        "stale" => WorkspaceFactState::Stale,
        "superseded" => WorkspaceFactState::Superseded,
        "retracted" => WorkspaceFactState::Retracted,
        _ => return None,
    };
    let selection_reason = match fact.selection_reason.as_deref() {
        Some("exact_key") => WorkspaceFactSelectionReason::ExactKey,
        Some("key_prefix") => WorkspaceFactSelectionReason::KeyPrefix,
        Some("full_text") => WorkspaceFactSelectionReason::FullText,
        Some("semantic") => WorkspaceFactSelectionReason::Semantic,
        _ => return None,
    };
    Some(WorkspaceContextFact::new(
        fact.key,
        fact.value,
        authority,
        freshness,
        state,
        fact.provenance.source_id,
        selection_reason,
    ))
}

/// Builds the shared connection bootstrap for the subprocess and fake
/// transport constructors.
fn ee_agent_host_bootstrap(
    manager: &AgentManager,
    agent_id: &str,
    options: AgentConnectionOptions,
    permission_rules: Arc<PermissionRules>,
    acp_permission_decider: Option<Arc<dyn crate::permission::AcpPermissionDecider>>,
) -> crate::connection::ConnectionBootstrap {
    crate::connection::ConnectionBootstrap {
        agent_id: agent_id.to_string(),
        handler: manager.handler.clone(),
        events: manager.events.clone(),
        options,
        workspace_memory: manager.workspace_memory.clone(),
        permission_rules,
        acp_permission_decider,
        read_only_modes: manager
            .config
            .read()
            .expect("manager config poisoned")
            .read_only_modes
            .clone(),
        mcp_pool: manager.config.read().expect("manager config poisoned").mcp_pool.clone(),
    }
}

#[cfg(test)]
#[path = "manager_tests.rs"]
mod tests;
