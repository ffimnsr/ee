//! Resolved ACP agent subprocess definitions and merge/validation helpers.
//!
//! `[agents.servers.<id>]` and `[mcp.servers.<id>]` are independent
//! namespaces. The per-agent `mcp_servers` allowlist is handled by
//! [`super::agent_mcp_allowlist`].

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use super::agents_settings::AgentEnvValue;
use super::discovery::ConfigLayerKind;
use super::raw::{AgentCompactionModeToml, AgentModelOverrideToml, AgentServerToml};

#[derive(Debug, Clone, PartialEq)]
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
    /// Typed provider runtime settings passed to the subprocess through the
    /// canonical `EE_AGENT_*` environment contract.
    pub runtime: ee_agent_protocol::RuntimeOverrides,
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
        crate::config::validate_env_template(value).map_err(|err| {
            format!("invalid environment template in agents.servers.{id}.env.{key}: {err}")
        })?;
    }
    if let Some(protocol) = &server.protocol {
        AgentProtocol::parse(protocol)
            .map_err(|error| format!("invalid agents.servers.{id}.protocol: {error}"))?;
    }
    if let Some(mcp_servers) = &server.mcp_servers {
        super::agent_mcp_allowlist::validate(id, mcp_servers)?;
    }
    if let Some(model) = &server.model
        && model.trim().is_empty()
    {
        return Err(format!("agents.servers.{id}.model must not be empty"));
    }
    if let Some(base_url) = &server.base_url {
        validate_base_url(id, base_url)?;
    }
    for (name, value) in [
        ("timeout_ms", server.timeout_ms),
        ("headers_timeout_ms", server.headers_timeout_ms),
        ("chunk_timeout_ms", server.chunk_timeout_ms),
    ] {
        if value == Some(0) {
            return Err(format!("agents.servers.{id}.{name} must be at least 1"));
        }
    }
    if let (Some(base), Some(max)) = (server.retry_base_delay_ms, server.retry_max_delay_ms)
        && base > max
    {
        return Err(format!(
            "agents.servers.{id}.retry_base_delay_ms ({base}) must not exceed \
             retry_max_delay_ms ({max})"
        ));
    }
    Ok(())
}

/// Validates a provider endpoint override: absolute `http(s)` URL without
/// embedded credentials.
fn validate_base_url(id: &str, raw: &str) -> Result<(), String> {
    let parsed = url::Url::parse(raw.trim())
        .map_err(|error| format!("agents.servers.{id}.base_url is not a URL: {error}"))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(format!(
            "agents.servers.{id}.base_url must use http or https, got {:?}",
            parsed.scheme()
        ));
    }
    if parsed.host_str().is_none() {
        return Err(format!("agents.servers.{id}.base_url must name a host"));
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(format!(
            "agents.servers.{id}.base_url must not embed credentials; use secret:// env values"
        ));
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
        runtime: ee_agent_protocol::RuntimeOverrides {
            model: merged(&server.model, existing.and_then(|s| s.runtime.model.as_ref())),
            base_url: merged(&server.base_url, existing.and_then(|s| s.runtime.base_url.as_ref())),
            compaction_mode: merged(
                &server.compaction_mode.map(AgentCompactionModeToml::label).map(str::to_owned),
                existing.and_then(|s| s.runtime.compaction_mode.as_ref()),
            ),
            timeout_ms: merged(
                &server.timeout_ms,
                existing.and_then(|s| s.runtime.timeout_ms.as_ref()),
            ),
            headers_timeout_ms: merged(
                &server.headers_timeout_ms,
                existing.and_then(|s| s.runtime.headers_timeout_ms.as_ref()),
            ),
            chunk_timeout_ms: merged(
                &server.chunk_timeout_ms,
                existing.and_then(|s| s.runtime.chunk_timeout_ms.as_ref()),
            ),
            retry_max_attempts: merged(
                &server.retry_max_attempts,
                existing.and_then(|s| s.runtime.retry_max_attempts.as_ref()),
            ),
            retry_base_delay_ms: merged(
                &server.retry_base_delay_ms,
                existing.and_then(|s| s.runtime.retry_base_delay_ms.as_ref()),
            ),
            retry_max_delay_ms: merged(
                &server.retry_max_delay_ms,
                existing.and_then(|s| s.runtime.retry_max_delay_ms.as_ref()),
            ),
            small_model: merged(
                &server.small_model,
                existing.and_then(|s| s.runtime.small_model.as_ref()),
            ),
            disable_free_models: merged(
                &server.disable_free_models,
                existing.and_then(|s| s.runtime.disable_free_models.as_ref()),
            ),
            org_id: merged(&server.org_id, existing.and_then(|s| s.runtime.org_id.as_ref())),
            model_overrides: merge_model_overrides(
                server.models.as_ref(),
                existing.map(|server| &server.runtime.model_overrides),
            )?,
        },
    })
}

/// Merges typed per-model overrides across config layers.
///
/// The map is field-merged per model id: a higher layer only replaces the
/// fields it names, while headers merge by header name and an omitted body
/// keeps the lower layer's overlay.
fn merge_model_overrides(
    patch: Option<&BTreeMap<String, AgentModelOverrideToml>>,
    existing: Option<&BTreeMap<String, ee_agent_protocol::provider_runtime::ModelRuntimeOverride>>,
) -> Result<BTreeMap<String, ee_agent_protocol::provider_runtime::ModelRuntimeOverride>, String> {
    let mut merged = existing.cloned().unwrap_or_default();
    if let Some(patch) = patch {
        for (model, entry) in patch {
            let target = merged.entry(model.clone()).or_default();
            if entry.disabled.is_some() {
                target.disabled = entry.disabled;
            }
            if let Some(variant) = &entry.variant {
                target.variant = Some(variant.clone());
            }
            for (name, value) in &entry.headers {
                target.headers.insert(name.clone(), value.clone());
            }
            if let Some(body) = &entry.body {
                target.body = Some(body.clone());
            }
        }
    }
    ee_agent_protocol::provider_runtime::validate_model_overrides(&merged)?;
    Ok(merged)
}

fn merged<T: Clone>(patch: &Option<T>, existing: Option<&T>) -> Option<T> {
    patch.clone().or_else(|| existing.cloned())
}
