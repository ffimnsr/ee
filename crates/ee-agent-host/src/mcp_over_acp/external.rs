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

/// Hard cap mirroring the host-side grant store name limit.
const MAX_PIN_NAME_BYTES: usize = 160;

/// Stored external tool categories accepted in a forwarded manifest.
const VALID_CATEGORIES: [&str; 6] =
    ["read", "write_create", "write_modify", "delete", "execute", "any"];

/// Host-pinned trust manifest reduced to what the proxy enforces.
///
/// `Unrestricted` keeps any explicit per-tool override pins: a pin restricts
/// that exact tool to its pinned schema digest, while tools without a pin use
/// the canonical-transport trust for the live tool surface.
#[derive(Debug, Clone)]
pub(super) enum ExternalTrust {
    /// Exact tool name/schema pins; drift is rejected.
    Pinned { pins: BTreeMap<String, String> },
    /// Canonical transport is trusted; live tools are admitted without
    /// schema-drift rejection, but every tool must still be advertised and
    /// explicit override pins keep their exact schema requirement.
    Unrestricted { pins: BTreeMap<String, String> },
}

impl ExternalTrust {
    /// Parses and verifies the forwarded `_meta.ee.mcp_trust` manifest.
    ///
    /// Every field is validated for both trust modes: the manifest must name
    /// this exact server, carry a non-empty grant id, a canonical transport
    /// identity, and a digest that recomputes over the parsed tool entries.
    /// Any malformed entry fails the whole manifest closed.
    pub(super) fn from_meta(
        server_name: &str,
        meta: Option<&serde_json::Map<String, serde_json::Value>>,
    ) -> Option<Self> {
        let manifest = meta?.get("ee")?.get("mcp_trust")?;
        let encoded = serde_json::to_vec(manifest).ok()?;
        if encoded.len() > ee_mcp::trust::MAX_MANIFEST_BYTES {
            return None;
        }
        let object = manifest.as_object()?;
        let grant_id = object.get("grant_id")?.as_str()?;
        if grant_id.is_empty()
            || grant_id.len() > MAX_PIN_NAME_BYTES
            || grant_id.chars().any(char::is_control)
        {
            return None;
        }
        if object.get("server")?.as_str()? != server_name {
            return None;
        }
        let transport_identity = object.get("transport_identity")?.as_str()?;
        if !ee_mcp::trust::is_external_transport_identity(transport_identity) {
            return None;
        }
        let manifest_digest = object.get("manifest_digest")?.as_str()?;
        if !ee_mcp::trust::valid_manifest_digest(manifest_digest) {
            return None;
        }
        let mode = match object.get("trust_mode") {
            None => ee_mcp::trust::ExternalTrustMode::Pinned,
            Some(value) => serde_json::from_value(value.clone()).ok()?,
        };
        let tools = object.get("tools")?.as_array()?;
        if tools.len() > ee_mcp::trust::MAX_MANIFEST_TOOLS {
            return None;
        }
        let mut pins = BTreeMap::new();
        let mut entries = Vec::with_capacity(tools.len());
        for tool in tools {
            let tool = tool.as_object()?;
            let name = tool.get("name")?.as_str()?;
            if name.is_empty()
                || name.len() > MAX_PIN_NAME_BYTES
                || name.chars().any(char::is_control)
            {
                return None;
            }
            let digest = tool.get("schema_digest")?.as_str()?;
            if !ee_mcp::trust::valid_tool_schema_digest(digest) {
                return None;
            }
            let category = tool.get("category")?.as_str()?;
            if !VALID_CATEGORIES.contains(&category) {
                return None;
            }
            if pins.insert(name.to_string(), digest.to_string()).is_some() {
                return None;
            }
            entries.push(ee_mcp::trust::ManifestEntry { name, schema_digest: digest, category });
        }
        let computed = ee_mcp::trust::manifest_digest(&entries).ok()?;
        if computed != manifest_digest {
            return None;
        }
        match mode {
            ee_mcp::trust::ExternalTrustMode::Pinned if pins.is_empty() => None,
            ee_mcp::trust::ExternalTrustMode::Pinned => Some(Self::Pinned { pins }),
            ee_mcp::trust::ExternalTrustMode::Unrestricted => Some(Self::Unrestricted { pins }),
        }
    }

    /// Verifies a pinned name/schema pair against the live server, or that a
    /// live tool is still advertised. In `Unrestricted` mode an explicit
    /// override pin for the tool still requires its exact schema digest.
    pub(super) async fn authorize(
        &self,
        manager: &McpClientManager,
        server_id: &str,
        tool_name: &str,
    ) -> Result<(), String> {
        match self {
            Self::Unrestricted { pins } => {
                let tools = manager
                    .list_tools(server_id)
                    .await
                    .map_err(|error| format!("mcp trust check failed: {error}"))?;
                let tool =
                    tools.iter().find(|tool| tool.tool.name.as_ref() == tool_name).ok_or_else(
                        || format!("mcp trust denied: tool {tool_name:?} is no longer advertised"),
                    )?;
                let Some(pin) = pins.get(tool_name) else {
                    return Ok(());
                };
                let schema = serde_json::to_value(tool.tool.input_schema.as_ref())
                    .map_err(|error| format!("mcp trust check failed: {error}"))?;
                let digest = ee_mcp::trust::tool_schema_digest(&schema);
                if &digest != pin {
                    return Err(format!(
                        "mcp trust denied: override pin schema drift for tool {tool_name:?} (pinned {pin}, live {digest})"
                    ));
                }
                Ok(())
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

    fn trust_denied(&self) -> String {
        format!(
            "mcp trust denied: external server {:?} has no host-pinned trust manifest; grant it from a trusted workspace with `ee agent mcp trust {}` or `/mcp trust {}`",
            self.server_id, self.server_id, self.server_id
        )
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
        let trust = self.trust.as_ref().ok_or_else(|| self.trust_denied())?;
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
            return Err(self.trust_denied());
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
        assert!(request.contains("ee agent mcp trust untrusted"), "{request}");
        assert!(request.contains("/mcp trust untrusted"), "{request}");
        let notify = connection
            .notify("notifications/initialized", None)
            .await
            .expect_err("untrusted notify");
        assert!(notify.contains("no host-pinned trust manifest"), "{notify}");
        assert!(notify.contains("ee agent mcp trust untrusted"), "{notify}");
        assert!(connection.started.get().is_none(), "deny must run before ensure_started");
    }

    fn trust_meta(manifest: serde_json::Value) -> serde_json::Map<String, serde_json::Value> {
        serde_json::json!({ "ee": { "mcp_trust": manifest } })
            .as_object()
            .cloned()
            .expect("meta object")
    }

    fn schema_digest() -> String {
        ee_mcp::trust::tool_schema_digest(&serde_json::json!({ "type": "object" }))
    }

    fn manifest_meta(
        server: &str,
        mode: Option<&str>,
        tools: &[(&str, &str)],
    ) -> serde_json::Map<String, serde_json::Value> {
        let digest = schema_digest();
        let tools = tools
            .iter()
            .map(|(name, category)| {
                serde_json::json!({
                    "name": name,
                    "schema_digest": digest,
                    "category": category,
                })
            })
            .collect::<Vec<_>>();
        let entries = tools
            .iter()
            .map(|tool| ee_mcp::trust::ManifestEntry {
                name: tool["name"].as_str().unwrap(),
                schema_digest: tool["schema_digest"].as_str().unwrap(),
                category: tool["category"].as_str().unwrap(),
            })
            .collect::<Vec<_>>();
        let manifest_digest = ee_mcp::trust::manifest_digest(&entries).expect("manifest digest");
        let mut manifest = serde_json::json!({
            "grant_id": "mcp_server_test",
            "server": server,
            "transport_identity": "external-stdio:sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "manifest_digest": manifest_digest,
            "tools": tools,
        });
        if let Some(mode) = mode {
            manifest["trust_mode"] = serde_json::json!(mode);
        }
        trust_meta(manifest)
    }

    #[test]
    fn forwarded_trust_mode_selects_pinned_or_unrestricted() {
        let pinned = ExternalTrust::from_meta(
            "atlas",
            Some(&manifest_meta("atlas", None, &[("read", "read")])),
        )
        .expect("pinned trust");
        let ExternalTrust::Pinned { pins } = &pinned else {
            panic!("expected pinned trust, got {pinned:?}");
        };
        assert_eq!(pins.len(), 1);

        let unrestricted = ExternalTrust::from_meta(
            "atlas",
            Some(&manifest_meta("atlas", Some("unrestricted"), &[])),
        )
        .expect("unrestricted trust");
        assert!(matches!(unrestricted, ExternalTrust::Unrestricted { .. }), "{unrestricted:?}");

        assert!(
            ExternalTrust::from_meta("atlas", Some(&manifest_meta("atlas", None, &[]))).is_none(),
            "pinned trust without pins grants no authority"
        );
    }

    #[test]
    fn forwarded_manifests_fail_closed_on_mismatch_and_malformed_pins() {
        // Wrong server name.
        let mismatch = manifest_meta("other", None, &[("read", "read")]);
        assert!(ExternalTrust::from_meta("atlas", Some(&mismatch)).is_none());

        // Malformed manifest digest.
        let mut bad_digest = manifest_meta("atlas", None, &[("read", "read")]);
        bad_digest.get_mut("ee").unwrap()["mcp_trust"]["manifest_digest"] =
            serde_json::json!("sha256:abc");
        assert!(ExternalTrust::from_meta("atlas", Some(&bad_digest)).is_none());

        // Malformed tool entry: one bad pin fails the whole manifest closed
        // instead of being skipped.
        let mut bad_tool = manifest_meta("atlas", None, &[("read", "read")]);
        bad_tool.get_mut("ee").unwrap()["mcp_trust"]["tools"][0]["schema_digest"] =
            serde_json::json!("not-a-digest");
        assert!(ExternalTrust::from_meta("atlas", Some(&bad_tool)).is_none());

        // Unknown category.
        let mut bad_category = manifest_meta("atlas", None, &[("read", "read")]);
        bad_category.get_mut("ee").unwrap()["mcp_trust"]["tools"][0]["category"] =
            serde_json::json!("network");
        assert!(ExternalTrust::from_meta("atlas", Some(&bad_category)).is_none());

        // Empty grant id.
        let mut empty_grant = manifest_meta("atlas", None, &[("read", "read")]);
        empty_grant.get_mut("ee").unwrap()["mcp_trust"]["grant_id"] = serde_json::json!("");
        assert!(ExternalTrust::from_meta("atlas", Some(&empty_grant)).is_none());

        // Duplicate tool pins.
        let duplicate = manifest_meta("atlas", None, &[("read", "read"), ("read", "read")]);
        assert!(ExternalTrust::from_meta("atlas", Some(&duplicate)).is_none());
    }

    async fn fake_manager(
        name: &str,
        script: ee_mcp::fake::FakeMcpScript,
    ) -> Arc<McpClientManager> {
        struct Scripted(ee_mcp::fake::FakeMcpScript);
        impl ee_mcp::fake::FakeMcpTransportFactory for Scripted {
            fn build(&self) -> ee_mcp::fake::FakeMcpTransport {
                ee_mcp::fake::FakeMcpServer::spawn(self.0.clone()).1
            }
        }
        let (events, _events_rx) = mpsc::unbounded_channel::<McpEvent>();
        let manager = Arc::new(McpClientManager::new(
            BTreeMap::from([(name.to_string(), external(name).config)]),
            events,
        ));
        manager.install_fake_transport(name, Arc::new(Scripted(script))).await;
        manager.start(name).await.expect("fake mcp server starts");
        manager
    }

    fn live_script() -> ee_mcp::fake::FakeMcpScript {
        ee_mcp::fake::FakeMcpScript::new()
            .discover_2026_07_28(serde_json::json!({ "tools": {} }))
            .respond(
                "tools/list",
                serde_json::json!({
                    "tools": [{
                        "name": "query",
                        "description": "query tool",
                        "inputSchema": { "type": "object" },
                    }],
                    "resultType": "complete",
                    "ttlMs": 0,
                    "cacheScope": "private",
                }),
            )
    }

    #[tokio::test]
    async fn pinned_authorize_matches_drift_and_unpinned() {
        let manager = fake_manager("atlas", live_script()).await;
        let digest = schema_digest();
        let matched =
            ExternalTrust::Pinned { pins: BTreeMap::from([("query".to_string(), digest)]) };
        matched.authorize(&manager, "atlas", "query").await.expect("exact pin matches");

        let drift = ExternalTrust::Pinned {
            pins: BTreeMap::from([(
                "query".to_string(),
                ee_mcp::trust::tool_schema_digest(&serde_json::json!({ "type": "array" })),
            )]),
        };
        let error = drift.authorize(&manager, "atlas", "query").await.expect_err("drift denies");
        assert!(error.contains("schema drift"), "{error}");

        let unpinned = ExternalTrust::Pinned { pins: BTreeMap::new() };
        let error =
            unpinned.authorize(&manager, "atlas", "query").await.expect_err("unpinned denies");
        assert!(error.contains("not pinned"), "{error}");
        manager.shutdown().await;
    }

    #[tokio::test]
    async fn unrestricted_authorize_admits_live_tools_and_enforces_override_pins() {
        let manager = fake_manager("atlas", live_script()).await;
        let unrestricted = ExternalTrust::Unrestricted { pins: BTreeMap::new() };
        unrestricted
            .authorize(&manager, "atlas", "query")
            .await
            .expect("live tool admitted without a pin");
        let error = unrestricted
            .authorize(&manager, "atlas", "gone")
            .await
            .expect_err("missing tool denies");
        assert!(error.contains("no longer advertised"), "{error}");

        let override_pin = ExternalTrust::Unrestricted {
            pins: BTreeMap::from([(
                "query".to_string(),
                ee_mcp::trust::tool_schema_digest(&serde_json::json!({ "type": "array" })),
            )]),
        };
        let error = override_pin
            .authorize(&manager, "atlas", "query")
            .await
            .expect_err("override pin drift denies");
        assert!(error.contains("override pin schema drift"), "{error}");
        manager.shutdown().await;
    }
}
