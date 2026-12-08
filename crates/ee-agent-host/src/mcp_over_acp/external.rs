//! Host-mediated MCP-over-ACP proxy for external MCP servers.
//!
//! The ACP agent is the MCP client; the host keeps the external server's
//! transport configuration and secrets inside the host process, opens the
//! real connection with [`ee_mcp::McpClientManager`], and forwards inner
//! JSON-RPC requests verbatim. Granted servers additionally enforce their
//! pinned tool names and schema digests before a `tools/call` is forwarded.

use super::*;

use std::collections::BTreeMap;

use ee_mcp::{McpClientManager, McpEvent, McpServerConfig};

/// Host-pinned trust manifest reduced to what the proxy enforces.
#[derive(Debug, Clone)]
pub(super) enum ExternalTrust {
    /// Exact tool name/schema pins; drift is rejected.
    Pinned { pins: BTreeMap<String, String> },
    /// Canonical transport is trusted; live tools are admitted without
    /// schema-drift rejection, but the tool must still be advertised.
    Unrestricted,
}

impl ExternalTrust {
    /// Parses the forwarded `_meta.ee.mcp_trust` manifest.
    ///
    /// A pinned manifest without a usable tool list grants no authority.
    pub(super) fn from_meta(
        meta: Option<&serde_json::Map<String, serde_json::Value>>,
    ) -> Option<Self> {
        let manifest = meta?.get("ee")?.get("mcp_trust")?;
        if manifest.get("trust_mode").and_then(serde_json::Value::as_str) == Some("unrestricted") {
            return Some(Self::Unrestricted);
        }
        let tools = manifest.get("tools")?.as_array()?;
        let mut pins = BTreeMap::new();
        for tool in tools {
            let Some(name) = tool.get("name").and_then(serde_json::Value::as_str) else {
                continue;
            };
            let Some(digest) = tool.get("schema_digest").and_then(serde_json::Value::as_str) else {
                continue;
            };
            pins.insert(name.to_string(), digest.to_string());
        }
        (!pins.is_empty()).then_some(Self::Pinned { pins })
    }

    /// Verifies the pinned name/schema pair against the live server, or that
    /// an unrestricted tool is still advertised.
    pub(super) async fn authorize(
        &self,
        manager: &McpClientManager,
        server_id: &str,
        tool_name: &str,
    ) -> Result<(), String> {
        match self {
            Self::Unrestricted => {
                let tools = manager
                    .list_tools(server_id)
                    .await
                    .map_err(|error| format!("mcp trust check failed: {error}"))?;
                if tools.iter().any(|tool| tool.tool.name.as_ref() == tool_name) {
                    Ok(())
                } else {
                    Err(format!("mcp trust denied: tool {tool_name:?} is no longer advertised"))
                }
            }
            Self::Pinned { pins } => {
                let pin = pins
                    .get(tool_name)
                    .ok_or_else(|| format!("mcp trust denied: tool {tool_name:?} is not pinned"))?;
                let tools = manager
                    .list_tools(server_id)
                    .await
                    .map_err(|error| format!("mcp trust check failed: {error}"))?;
                let tool =
                    tools.iter().find(|tool| tool.tool.name.as_ref() == tool_name).ok_or_else(
                        || format!("mcp trust denied: tool {tool_name:?} is no longer advertised"),
                    )?;
                let schema = serde_json::to_value(tool.tool.input_schema.as_ref())
                    .map_err(|error| format!("mcp trust check failed: {error}"))?;
                let digest = ee_mcp::trust::tool_schema_digest(&schema);
                if &digest != pin {
                    return Err(format!(
                        "mcp trust denied: schema drift for tool {tool_name:?} (pinned {pin}, live {digest})"
                    ));
                }
                Ok(())
            }
        }
    }
}

/// One configured external MCP server available for ACP-native mediation.
pub(super) struct ExternalMcpConfig {
    /// Wire server name (`mcpServers[].name`).
    pub(super) name: String,
    /// Resolved transport configuration (secrets stay host-side).
    pub(super) config: McpServerConfig,
    /// Optional forwarded host trust manifest.
    pub(super) trust: Option<ExternalTrust>,
}

/// One live external MCP connection proxied over ACP.
pub(super) struct ExternalMcpConnection {
    server_id: String,
    manager: Arc<McpClientManager>,
    /// Whether this connection owns the manager and must shut it down; a
    /// shared editor pool outlives individual agent connections.
    owns_manager: bool,
    trust: Option<ExternalTrust>,
    started: tokio::sync::OnceCell<Result<(), String>>,
}

impl std::fmt::Debug for ExternalMcpConnection {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ExternalMcpConnection")
            .field("server_id", &self.server_id)
            .field("trusted", &self.trust.is_some())
            .finish_non_exhaustive()
    }
}

impl ExternalMcpConnection {
    /// Opens the host-side connection to `config`, reusing `pool` when it
    /// already manages this exact server id.
    pub(super) fn connect(config: &ExternalMcpConfig, pool: Option<Arc<McpClientManager>>) -> Self {
        if let Some(manager) = pool.filter(|pool| pool.has_server(&config.name)) {
            return Self {
                server_id: config.name.clone(),
                manager,
                owns_manager: false,
                trust: config.trust.clone(),
                started: tokio::sync::OnceCell::new(),
            };
        }
        let (events_tx, _events_rx) = mpsc::unbounded_channel::<McpEvent>();
        let configs = BTreeMap::from([(config.name.clone(), config.config.clone())]);
        Self {
            server_id: config.name.clone(),
            manager: Arc::new(McpClientManager::new(configs, events_tx)),
            owns_manager: true,
            trust: config.trust.clone(),
            started: tokio::sync::OnceCell::new(),
        }
    }

    async fn ensure_started(&self) -> Result<(), String> {
        self.started
            .get_or_init(|| async {
                self.manager.start(&self.server_id).await.map_err(|error| error.to_string())
            })
            .await
            .clone()
    }

    /// Forwards one inner MCP request and returns the raw result value.
    pub(super) async fn request(
        &self,
        method: &str,
        params: Option<serde_json::Value>,
    ) -> Result<serde_json::Value, String> {
        // Fail closed before spawning the child: an untrusted external server
        // must not even be started, let alone enumerate tools or serve
        // prompts through the agent.
        let trust = self.trust.as_ref().ok_or_else(|| {
            format!(
                "mcp trust denied: external server {:?} has no host-pinned trust manifest",
                self.server_id
            )
        })?;
        let tool_name = if method == "tools/call" {
            Some(
                params
                    .as_ref()
                    .and_then(|params| params.get("name"))
                    .and_then(serde_json::Value::as_str)
                    .ok_or_else(|| {
                        String::from("mcp trust denied: tools/call is missing a tool name")
                    })?,
            )
        } else {
            None
        };
        self.ensure_started().await?;
        if let Some(name) = tool_name {
            trust.authorize(&self.manager, &self.server_id, name).await?;
        }
        self.manager
            .request_raw(&self.server_id, method, params)
            .await
            .map_err(|error| error.to_string())
    }

    /// Forwards one inner MCP notification.
    pub(super) async fn notify(
        &self,
        method: &str,
        params: Option<serde_json::Value>,
    ) -> Result<(), String> {
        // Notifications carry no tool authority, but they still must not start
        // or reach an external server without a host-pinned trust manifest.
        if self.trust.is_none() {
            return Err(format!(
                "mcp trust denied: external server {:?} has no host-pinned trust manifest",
                self.server_id
            ));
        }
        self.ensure_started().await?;
        self.manager
            .notify_raw(&self.server_id, method, params)
            .await
            .map_err(|error| error.to_string())
    }

    /// Closes the host-side MCP connection. A shared pool is left running for
    /// the editor and other agent connections.
    pub(super) fn close(&self) {
        if !self.owns_manager {
            return;
        }
        let manager = Arc::clone(&self.manager);
        tokio::spawn(async move { manager.shutdown().await });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn external(name: &str) -> ExternalMcpConfig {
        ExternalMcpConfig {
            name: name.to_string(),
            config: McpServerConfig {
                id: name.to_string(),
                kind: ee_mcp::McpServerKind::Stdio(ee_mcp::StdioMcpConfig {
                    command: String::from("unused"),
                    args: Vec::new(),
                    env: BTreeMap::new(),
                    cwd: None,
                    stderr_cap: 1024,
                    sandbox: None,
                }),
                timeout_ms: 1000,
            },
            trust: None,
        }
    }

    fn manager(name: &str) -> Arc<McpClientManager> {
        let (events, _events_rx) = mpsc::unbounded_channel::<McpEvent>();
        Arc::new(McpClientManager::new(
            BTreeMap::from([(name.to_string(), external(name).config)]),
            events,
        ))
    }

    #[test]
    fn shared_pool_is_reused_and_never_shut_down_by_one_connection() {
        let pool = manager("shared");
        let connection = ExternalMcpConnection::connect(&external("shared"), Some(pool.clone()));
        assert!(Arc::ptr_eq(&connection.manager, &pool));
        assert!(!connection.owns_manager);
        connection.close();
    }

    #[test]
    fn pool_without_the_server_falls_back_to_an_owned_manager() {
        let pool = manager("other");
        let connection = ExternalMcpConnection::connect(&external("shared"), Some(pool.clone()));
        assert!(!Arc::ptr_eq(&connection.manager, &pool));
        assert!(connection.owns_manager);
    }

    #[tokio::test]
    async fn untrusted_request_and_notify_fail_before_the_server_is_started() {
        // The configured command cannot run. Reaching the spawn error instead of
        // the trust error would prove the old order; both calls must deny first.
        let connection = ExternalMcpConnection::connect(&external("untrusted"), None);
        let request = connection.request("tools/list", None).await.expect_err("untrusted request");
        assert!(request.contains("no host-pinned trust manifest"), "{request}");
        let notify = connection
            .notify("notifications/initialized", None)
            .await
            .expect_err("untrusted notify");
        assert!(notify.contains("no host-pinned trust manifest"), "{notify}");
        assert!(connection.started.get().is_none(), "deny must run before ensure_started");
    }

    fn trust_meta(manifest: serde_json::Value) -> serde_json::Map<String, serde_json::Value> {
        serde_json::json!({ "ee": { "mcp_trust": manifest } })
            .as_object()
            .cloned()
            .expect("meta object")
    }

    #[test]
    fn forwarded_trust_mode_selects_pinned_or_unrestricted() {
        let pinned = ExternalTrust::from_meta(Some(&trust_meta(serde_json::json!({
            "tools": [{ "name": "read", "schema_digest": "sha256:abc" }]
        }))))
        .expect("pinned trust");
        assert!(matches!(pinned, ExternalTrust::Pinned { .. }), "{pinned:?}");

        let unrestricted = ExternalTrust::from_meta(Some(&trust_meta(serde_json::json!({
            "trust_mode": "unrestricted",
            "tools": [],
        }))))
        .expect("unrestricted trust");
        assert!(matches!(unrestricted, ExternalTrust::Unrestricted), "{unrestricted:?}");

        assert!(
            ExternalTrust::from_meta(Some(&trust_meta(serde_json::json!({ "tools": [] }))))
                .is_none(),
            "pinned trust without pins grants no authority"
        );
    }
}
