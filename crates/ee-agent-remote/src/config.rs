//! Resolved remote-host configuration.
//!
//! The remote host shares the editor's agent launch configuration shape
//! (`AgentProcessConfig`, `PermissionRules`, workspace memory) so a headless
//! process behaves like the editor for the same config layers. Remote-only
//! policy (permission mode, timeouts, queue bounds, audit path) lives here.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use ee_agent_host::permission_rules::PermissionRuleset;
use ee_agent_host::{
    AgentManagerConfig, AgentProcessConfig, MemoryRetention, PermissionRules,
    WorkspaceMemoryHostConfig, WorkspaceMemoryQuotas,
};

use crate::error::RemoteError;

/// Default bounded approval timeout; expiry always ends in deny.
pub const DEFAULT_APPROVAL_TIMEOUT: Duration = Duration::from_secs(300);
/// Default per-request deadline for remote registry methods.
pub const DEFAULT_REQUEST_TIMEOUT: Duration = Duration::from_secs(120);
/// Default idle WebSocket timeout that never kills in-flight turns.
pub const DEFAULT_IDLE_TIMEOUT: Duration = Duration::from_secs(600);
/// Default per-connection outbound queue bound.
pub const DEFAULT_MAX_OUTBOUND_QUEUE: usize = 256;
/// Default per-session notification ring capacity.
pub const DEFAULT_RING_CAPACITY: usize = 2_048;
/// Default durable history page size.
pub const DEFAULT_HISTORY_PAGE_SIZE: usize = 200;
/// Default audit log size cap before one rotation.
pub const DEFAULT_AUDIT_MAX_BYTES: u64 = 8 * 1024 * 1024;

/// How remote approvals are answered.
///
/// No mode ever blanket-auto-approves writes or terminals from agent context
/// alone. Parse errors fail closed to [`Self::Ask`] (surface everything).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RemotePermissionMode {
    /// Approvals surface to the connected client, then time out to deny.
    #[default]
    Ask,
    /// Only declarative `PermissionRules`/trust profiles answer; anything
    /// unmatched stays pending until the timeout denies it.
    Rules,
    /// Every gated operation is refused immediately.
    Deny,
}

impl RemotePermissionMode {
    /// Parses the config value. Unknown values error; callers fall back to
    /// `Ask` semantics instead of widening authority.
    ///
    /// # Errors
    ///
    /// Returns the rejected value in the message.
    pub fn parse(value: &str) -> Result<Self, String> {
        match value.trim().to_ascii_lowercase().as_str() {
            "ask" => Ok(Self::Ask),
            "rules" => Ok(Self::Rules),
            "deny" => Ok(Self::Deny),
            other => Err(format!(
                "remote_permission_mode must be \"ask\", \"rules\", or \"deny\", got {other:?}"
            )),
        }
    }

    /// Stable config label.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ask => "ask",
            Self::Rules => "rules",
            Self::Deny => "deny",
        }
    }

    /// Whether this mode may emit client-visible approval requests.
    #[must_use]
    pub fn surfaces_approvals(self) -> bool {
        self == Self::Ask
    }
}

/// Resolved configuration for one remote host process.
#[derive(Clone)]
pub struct RemoteHostConfig {
    /// Agent id → launch config. Empty is allowed for tests; `serve` rejects
    /// it with a typed error before starting.
    pub agents: BTreeMap<String, AgentProcessConfig>,
    /// Agent id → ACP protocol preference. Missing entries auto-negotiate
    /// v2 with a v1 fallback.
    pub protocols: BTreeMap<String, ee_agent_host::ProtocolPreference>,
    /// Whether the ee MCP proxy is armed on agent connections.
    pub ee_proxy_enabled: bool,
    /// External MCP servers forwarded to every new/resumed session.
    ///
    /// Resolved env/header values stay inside this host when the agent
    /// supports ACP-native MCP-over-ACP; otherwise they are forwarded as the
    /// standard `mcpServers` wire shape.
    pub mcp_servers: Vec<ee_agent_protocol::McpServer>,
    /// One long-lived external MCP client shared by every agent connection.
    /// `None` lets each connection spawn its own server child.
    pub mcp_pool: Option<Arc<ee_mcp::McpClientManager>>,
    /// Stdio `ee --mcp-proxy` fallback when this host runs alongside an
    /// editor-owned proxy listener. `None` on hosts that only speak
    /// ACP-native MCP-over-ACP.
    pub ee_proxy_stdio_fallback: Option<ee_agent_protocol::McpServerStdio>,
    /// Per-agent MCP server allowlists. A missing agent entry forwards every
    /// configured server; an explicit empty list forwards none.
    pub mcp_server_allowlists: BTreeMap<String, Vec<String>>,
    /// Resolved workspace-memory settings.
    pub workspace_memory: WorkspaceMemoryHostConfig,
    /// Declarative permission rules evaluated before any approval round-trip.
    pub permission_rules: Arc<PermissionRules>,
    /// Optional unified ACP permission policy shared with the editor path.
    pub acp_permission_decider: Option<Arc<dyn ee_agent_host::AcpPermissionDecider>>,
    /// Agent modes that never receive implicit write/execution approval.
    pub read_only_modes: std::collections::BTreeSet<String>,
    /// Agents that honor ee prompt delivery (`steer`/`queue`) while a turn is
    /// already running. Derived from the launch command by the CLI.
    pub prompt_delivery_agents: std::collections::BTreeSet<String>,
    /// Remote approval posture.
    pub permission_mode: RemotePermissionMode,
    /// Roots the headless handler may touch without further grants.
    pub allowed_roots: Vec<PathBuf>,
    /// Optional terminal containment applied to every headless terminal.
    pub terminal_sandbox: Option<ee_sandbox::SandboxPolicy>,
    /// Named read-only reference roots forwarded from `[agents.references]`.
    pub reference_roots: BTreeMap<String, PathBuf>,
    /// How headless answers agent elicitation requests when no interactive
    /// client is attached.
    pub elicitation: crate::headless::HeadlessElicitationPolicy,
    /// Known secret values (configured env values) removed from every outbound
    /// payload in addition to the generic credential-shape pass.
    pub secret_values: Vec<String>,
    /// Configured default agent id, when set.
    pub default_agent: Option<String>,
    /// Configured external critic agent id, when `[agents.rubber_duck]` names
    /// one. Headless status reports it; critic execution stays editor-owned.
    pub external_critic_agent: Option<String>,
    /// Whether `[agents.web_context]` is enabled for this host.
    pub web_context_enabled: bool,
    /// Resolved web-context provider configuration. Credentials are already
    /// resolved by the frontend; headless never reads `secret://` itself.
    pub web_context: Option<ee_agent_host::AgentWebContextConfig>,
    /// How long an approval stays pending before it is denied.
    pub approval_timeout: Duration,
    /// Per-request deadline for registry methods.
    pub request_timeout: Duration,
    /// Idle connection timeout; in-flight turns are never interrupted.
    pub idle_timeout: Duration,
    /// Per-connection outbound queue bound before `overload` is returned.
    pub max_outbound_queue: usize,
    /// Per-session notification ring capacity.
    pub ring_capacity: usize,
    /// Durable notification/history page size cap.
    pub history_page_size: usize,
    /// Audit log path; `None` disables the audit trail.
    pub audit_path: Option<PathBuf>,
    /// Audit log size cap before one rotation.
    pub audit_max_bytes: u64,
    /// Durable provider-side session log directory, when configured.
    pub session_log_dir: Option<PathBuf>,
    /// Test-only: agent id → fake transport factory.
    #[cfg(feature = "test-utils")]
    pub fake_transports: BTreeMap<String, Arc<dyn ee_agent_host::FakeTransportFactory>>,
}

impl RemoteHostConfig {
    /// Whether any configured agent honors ee prompt delivery.
    #[must_use]
    pub fn supports_prompt_delivery(&self) -> bool {
        !self.prompt_delivery_agents.is_empty()
    }

    /// Whether one agent honors ee prompt delivery.
    #[must_use]
    pub fn agent_supports_prompt_delivery(&self, agent_id: &str) -> bool {
        self.prompt_delivery_agents.contains(agent_id)
    }

    /// External MCP servers forwarded to one agent, honoring the configured
    /// per-agent allowlist. A missing allowlist forwards every server.
    #[must_use]
    pub fn mcp_servers_for(&self, agent_id: &str) -> Vec<ee_agent_protocol::McpServer> {
        let Some(allowed) = self.mcp_server_allowlists.get(agent_id) else {
            return self.mcp_servers.clone();
        };
        self.mcp_servers
            .iter()
            .filter(|server| allowed.iter().any(|id| id == mcp_server_name(server)))
            .cloned()
            .collect()
    }
}

fn mcp_server_name(server: &ee_agent_protocol::McpServer) -> &str {
    match server {
        ee_agent_protocol::McpServer::Stdio(server) => &server.name,
        ee_agent_protocol::McpServer::Http(server) => &server.name,
        ee_agent_protocol::McpServer::Sse(server) => &server.name,
        ee_agent_protocol::McpServer::Acp(server) => &server.name,
        _ => "",
    }
}

impl Default for RemoteHostConfig {
    fn default() -> Self {
        Self {
            agents: BTreeMap::new(),
            protocols: BTreeMap::new(),
            ee_proxy_enabled: true,
            mcp_servers: Vec::new(),
            mcp_pool: None,
            ee_proxy_stdio_fallback: None,
            mcp_server_allowlists: BTreeMap::new(),
            workspace_memory: WorkspaceMemoryHostConfig::default(),
            permission_rules: Arc::new(PermissionRules::new(PermissionRuleset::empty())),
            acp_permission_decider: None,
            read_only_modes: ["ask", "plan"].into_iter().map(str::to_string).collect(),
            prompt_delivery_agents: std::collections::BTreeSet::new(),
            permission_mode: RemotePermissionMode::Ask,
            allowed_roots: Vec::new(),
            terminal_sandbox: None,
            reference_roots: BTreeMap::new(),
            elicitation: crate::headless::HeadlessElicitationPolicy::default(),
            secret_values: Vec::new(),
            default_agent: None,
            external_critic_agent: None,
            web_context_enabled: false,
            web_context: None,
            approval_timeout: DEFAULT_APPROVAL_TIMEOUT,
            request_timeout: DEFAULT_REQUEST_TIMEOUT,
            idle_timeout: DEFAULT_IDLE_TIMEOUT,
            max_outbound_queue: DEFAULT_MAX_OUTBOUND_QUEUE,
            ring_capacity: DEFAULT_RING_CAPACITY,
            history_page_size: DEFAULT_HISTORY_PAGE_SIZE,
            audit_path: None,
            audit_max_bytes: DEFAULT_AUDIT_MAX_BYTES,
            session_log_dir: None,
            #[cfg(feature = "test-utils")]
            fake_transports: BTreeMap::new(),
        }
    }
}

impl std::fmt::Debug for RemoteHostConfig {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("RemoteHostConfig")
            .field("agents", &self.agents.keys().collect::<Vec<_>>())
            .field("permission_mode", &self.permission_mode)
            .field("allowed_roots", &self.allowed_roots)
            .finish_non_exhaustive()
    }
}

impl RemoteHostConfig {
    /// Validates launch invariants before any process or socket is created.
    ///
    /// # Errors
    ///
    /// Returns `invalid_params` for an empty server map or an invalid agent
    /// process config (empty command, relative cwd).
    pub fn validate(&self) -> Result<(), RemoteError> {
        if self.agents.is_empty() {
            return Err(RemoteError::invalid_params(
                "no agents configured; add [agents.servers.<id>] to ee config",
            ));
        }
        for (agent_id, process) in &self.agents {
            process.validate().map_err(|error| {
                RemoteError::invalid_params(format!("agents.servers.{agent_id}: {error}"))
            })?;
        }
        if self.ring_capacity == 0 {
            return Err(RemoteError::invalid_params("ring capacity must be greater than zero"));
        }
        Ok(())
    }

    /// Builds the manager config, applying the remote permission mode.
    ///
    /// `deny` replaces the configured ruleset with deny-all so the host broker
    /// refuses gated operations before any remote round-trip.
    #[must_use]
    pub fn manager_config(&self) -> AgentManagerConfig {
        let permission_rules = match self.permission_mode {
            RemotePermissionMode::Deny => {
                Arc::new(PermissionRules::new(PermissionRuleset::deny_all()))
            }
            RemotePermissionMode::Ask | RemotePermissionMode::Rules => {
                self.permission_rules.clone()
            }
        };
        // Struct-update syntax keeps the host's own `test-utils` field set
        // intact under cross-crate feature unification; this crate fills only
        // the fields it owns.
        #[cfg(feature = "test-utils")]
        let manager = AgentManagerConfig {
            agents: self.agents.clone(),
            protocols: self.protocols.clone(),
            ee_proxy_enabled: self.ee_proxy_enabled,
            workspace_memory: self.workspace_memory.clone(),
            permission_rules,
            acp_permission_decider: self.acp_permission_decider.clone(),
            read_only_modes: self.read_only_modes.clone(),
            mcp_pool: self.mcp_pool.clone(),
            fake_transports: self.fake_transports.clone(),
        };
        #[cfg(not(feature = "test-utils"))]
        let manager = AgentManagerConfig {
            agents: self.agents.clone(),
            protocols: self.protocols.clone(),
            ee_proxy_enabled: self.ee_proxy_enabled,
            workspace_memory: self.workspace_memory.clone(),
            permission_rules,
            acp_permission_decider: self.acp_permission_decider.clone(),
            read_only_modes: self.read_only_modes.clone(),
            mcp_pool: self.mcp_pool.clone(),
            ..AgentManagerConfig::default()
        };
        manager
    }

    /// Bounded workspace-memory settings for a fixed set of trusted roots.
    #[must_use]
    pub fn workspace_memory_for_roots(roots: Vec<PathBuf>) -> WorkspaceMemoryHostConfig {
        WorkspaceMemoryHostConfig {
            enabled: true,
            trusted_roots: roots,
            database_path: None,
            quotas: WorkspaceMemoryQuotas::default(),
            busy_timeout: Duration::from_millis(5_000),
            retention: MemoryRetention::default(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unknown_permission_mode_is_rejected() {
        assert!(RemotePermissionMode::parse("ask").is_ok());
        assert!(RemotePermissionMode::parse("RULES").is_ok());
        assert!(RemotePermissionMode::parse("deny ").is_ok());
        assert!(RemotePermissionMode::parse("allow-all").is_err());
    }

    #[test]
    fn deny_mode_replaces_rules_with_deny_all() {
        let mut config = RemoteHostConfig {
            permission_mode: RemotePermissionMode::Deny,
            ..RemoteHostConfig::default()
        };
        config.agents.insert("a".into(), AgentProcessConfig::new("agent"));
        let manager = config.manager_config();
        assert_eq!(
            manager.permission_rules.decide(&ee_agent_host::PermissionTarget::from_tool_call(
                &ee_agent_protocol::ToolCallUpdate::new(
                    "c",
                    ee_agent_protocol::ToolCallUpdateFields::new()
                        .name("bash")
                        .kind(ee_agent_protocol::ToolKind::Execute),
                )
            )),
            ee_agent_host::PermissionEffect::Deny
        );
    }

    #[test]
    fn manager_config_forwards_protocol_preferences() {
        let mut config = RemoteHostConfig::default();
        config.agents.insert("a".into(), AgentProcessConfig::new("agent"));
        config.agents.insert("b".into(), AgentProcessConfig::new("agent-b"));
        config.protocols.insert("a".into(), ee_agent_host::ProtocolPreference::V2);
        config.protocols.insert("b".into(), ee_agent_host::ProtocolPreference::Auto);
        let manager = config.manager_config();
        assert_eq!(manager.protocols.get("a"), Some(&ee_agent_host::ProtocolPreference::V2));
        assert_eq!(manager.protocols.get("b"), Some(&ee_agent_host::ProtocolPreference::Auto));
    }

    #[test]
    fn empty_agent_map_fails_with_typed_error() {
        let error = RemoteHostConfig::default().validate().expect_err("no agents");
        assert_eq!(error.code(), crate::error::RemoteErrorCode::InvalidParams);
        assert!(error.message().contains("[agents.servers"));
    }

    #[test]
    fn manager_config_shares_the_external_mcp_pool() {
        let (events, _events_rx) = tokio::sync::mpsc::unbounded_channel();
        let pool = Arc::new(ee_mcp::McpClientManager::new(BTreeMap::new(), events));
        let mut config = RemoteHostConfig::default();
        config.agents.insert("a".into(), AgentProcessConfig::new("agent"));
        config.mcp_pool = Some(pool.clone());

        let manager = config.manager_config();
        assert!(
            manager.mcp_pool.as_ref().is_some_and(|configured| Arc::ptr_eq(configured, &pool)),
            "remote/harness connections must reuse the host's long-lived MCP client"
        );
    }

    #[test]
    fn prompt_delivery_capability_tracks_configured_agents() {
        let mut config = RemoteHostConfig::default();
        assert!(!config.supports_prompt_delivery());
        config.prompt_delivery_agents.insert(String::from("local"));
        assert!(config.supports_prompt_delivery());
        assert!(config.agent_supports_prompt_delivery("local"));
        assert!(!config.agent_supports_prompt_delivery("external"));
    }

    #[test]
    fn per_agent_allowlist_filters_forwarded_mcp_servers() {
        let server = |name: &str| {
            ee_agent_protocol::McpServer::Stdio(ee_agent_protocol::McpServerStdio::new(
                name,
                PathBuf::from("/bin/true"),
            ))
        };
        let config = RemoteHostConfig {
            mcp_servers: vec![server("atlas"), server("remote")],
            mcp_server_allowlists: BTreeMap::from([(
                String::from("restricted"),
                vec![String::from("atlas")],
            )]),
            ..RemoteHostConfig::default()
        };

        assert_eq!(config.mcp_servers_for("unrestricted").len(), 2);
        let forwarded = config.mcp_servers_for("restricted");
        assert_eq!(forwarded.len(), 1);
        assert!(
            matches!(&forwarded[0], ee_agent_protocol::McpServer::Stdio(stdio) if stdio.name == "atlas")
        );
    }
}
