//! Resolved ACP agent subprocess definitions and merge/validation helpers.
//!
//! `[agents.servers.<id>]` and `[mcp.servers.<id>]` are independent
//! namespaces. The per-agent `mcp_servers` allowlist is handled by
//! [`super::agent_mcp_allowlist`].

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use super::agents_settings::AgentEnvValue;
use super::discovery::ConfigLayerKind;
use super::raw::AgentServerToml;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct AgentServerSettings {
    /// Optional frontend-only label shown in agent pickers.
    pub label: Option<String>,
    pub command: String,
    pub args: Vec<String>,
    pub env: BTreeMap<String, AgentEnvValue>,
    pub cwd: Option<PathBuf>,
    /// ACP protocol preference for this agent. `auto` probes v2 and falls
    /// back to v1; `v1`/`v2` pin one surface.
    pub protocol: AgentProtocol,
    /// MCP server ids forwarded to this agent. `None` forwards every
    /// configured server; `Some(empty)` forwards none. The built-in `ee`
    /// proxy is always attached and is not governed by this list.
    pub mcp_servers: Option<BTreeSet<String>>,
}

/// Selected ACP protocol preference for one configured agent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum AgentProtocol {
    /// Probe v2 and reconnect with v1 when the agent rejects the v2
    /// handshake (default).
    #[default]
    Auto,
    /// Stable ACP v1; never probes v2.
    V1,
    /// ACP v2 Preview; needs an MCP route for client tools and surfaces
    /// negotiation failures instead of falling back.
    V2,
}

impl AgentProtocol {
    /// Parses the config value case-insensitively.
    pub(crate) fn parse(value: &str) -> Result<Self, String> {
        match value.trim().to_ascii_lowercase().as_str() {
            "auto" => Ok(Self::Auto),
            "v1" => Ok(Self::V1),
            "v2" => Ok(Self::V2),
            other => Err(format!("protocol must be \"auto\", \"v1\", or \"v2\", got {other:?}")),
        }
    }

    /// Stable config label.
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::V1 => "v1",
            Self::V2 => "v2",
        }
    }

    /// Host-side connection preference.
    #[cfg(feature = "agents")]
    pub(crate) fn preference(self) -> ee_agent_host::ProtocolPreference {
        match self {
            Self::Auto => ee_agent_host::ProtocolPreference::Auto,
            Self::V1 => ee_agent_host::ProtocolPreference::V1,
            Self::V2 => ee_agent_host::ProtocolPreference::V2,
        }
    }
}

pub(super) fn validate_agent_server(id: &str, server: &AgentServerToml) -> Result<(), String> {
    if id.trim().is_empty() {
        return Err(String::from("agent server id must not be empty"));
    }
    if server.command.as_deref().is_some_and(|command| command.trim().is_empty()) {
        return Err(String::from("agent server command must not be empty"));
    }
    if server.label.as_deref().is_some_and(|label| label.trim().is_empty()) {
        return Err(String::from("agent server label must not be empty"));
    }
    for (key, value) in &server.env {
        crate::secrets::resolve::validate_secret_value(value, false).map_err(|err| {
            format!("invalid secret reference in agents.servers.{id}.env.{key}: {err}")
        })?;
    }
    if let Some(protocol) = &server.protocol {
        AgentProtocol::parse(protocol)
            .map_err(|error| format!("invalid agents.servers.{id}.protocol: {error}"))?;
    }
    if let Some(mcp_servers) = &server.mcp_servers {
        super::agent_mcp_allowlist::validate(id, mcp_servers)?;
    }
    Ok(())
}

pub(super) fn merge_agent_server(
    id: &str,
    server: &AgentServerToml,
    existing: Option<&AgentServerSettings>,
    kind: ConfigLayerKind,
) -> Result<AgentServerSettings, String> {
    validate_agent_server(id, server)?;

    let command = server
        .command
        .as_deref()
        .map(str::trim)
        .map(str::to_owned)
        .or_else(|| existing.map(|server| server.command.clone()))
        .unwrap_or_default();
    let args = server
        .args
        .clone()
        .or_else(|| existing.map(|server| server.args.clone()))
        .unwrap_or_default();
    let mut env = existing.map(|server| server.env.clone()).unwrap_or_default();
    for (key, value) in &server.env {
        if crate::secrets::is_secret_reference_text(value) && kind == ConfigLayerKind::System {
            return Err(format!(
                "secret references are not allowed in system config layers, \
                 but agents.servers.{id}.env.{key} comes from {} config",
                kind.label()
            ));
        }
        env.insert(key.clone(), AgentEnvValue { layer: kind, raw: value.clone() });
    }

    Ok(AgentServerSettings {
        label: server
            .label
            .as_deref()
            .map(str::trim)
            .map(str::to_owned)
            .or_else(|| existing.and_then(|server| server.label.clone())),
        command,
        args,
        env,
        cwd: server.cwd.clone().or_else(|| existing.and_then(|server| server.cwd.clone())),
        protocol: match &server.protocol {
            Some(protocol) => AgentProtocol::parse(protocol)?,
            None => existing.map_or(AgentProtocol::Auto, |server| server.protocol),
        },
        mcp_servers: super::agent_mcp_allowlist::merge(server, existing),
    })
}
