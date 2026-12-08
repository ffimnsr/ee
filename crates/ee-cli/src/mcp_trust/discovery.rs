//! External MCP server discovery for trust grants.
//!
//! Starts exactly one configured server with [`ee_mcp::McpClientManager`] on a
//! bounded current-thread runtime, lists its tools once, and always shuts the
//! manager down.  Discovery never persists anything and never prints secret
//! values: tool names, schema digests, annotation classes, and hints only.
//!
//! Workspace trust is the outer gate and is enforced by the CLI command
//! before this module runs.  Both stdio and Streamable HTTP are supported;
//! SSE is not a config shape ee accepts.

use std::path::Path;
use std::time::Duration;

use ee_mcp::McpClientManager;

use crate::mcp_resolver::{ResolvedMcpServer, mcp_client_config, resolve_mcp_values};

/// Hard cap on one external grant's pinned tools (matches the store/manifest
/// cap in `ee_mcp::trust`).
pub(crate) const MAX_DISCOVERED_TOOLS: usize = ee_mcp::trust::MAX_MANIFEST_TOOLS;

/// How long one discovery round may take before it fails closed.
const DISCOVERY_TIMEOUT: Duration = Duration::from_secs(60);

/// Inferred external transport.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ExternalTransportKind {
    Stdio,
    StreamableHttp,
}

impl ExternalTransportKind {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Stdio => "stdio",
            Self::StreamableHttp => "streamable_http",
        }
    }
}

/// Display and default-classification MCP tool annotations.
///
/// Hints feed the deterministic `classify_tool_annotations` helper, which
/// only chooses a proposed grant category. They never authorize an ungranted
/// server and never imply `execute`.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize)]
pub(crate) struct ToolAnnotationsInfo {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub read_only_hint: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub destructive_hint: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub idempotent_hint: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub open_world_hint: Option<bool>,
}

/// One exact advertised tool.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub(crate) struct DiscoveredTool {
    pub name: String,
    pub description: Option<String>,
    pub schema_digest: String,
    pub annotations: ToolAnnotationsInfo,
    /// Annotation-derived trust class (`read`/`write_create`/`write_modify`/
    /// `delete`/`any`). Display and grant default; never authority by itself.
    pub suggested_category: &'static str,
}

/// One resolved external server and its advertised tools.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DiscoveredServer {
    pub id: String,
    pub transport: ExternalTransportKind,
    pub transport_identity: String,
    pub tools: Vec<DiscoveredTool>,
}

/// Test-only discovery hooks. Production uses the defaults.
#[derive(Default)]
pub(crate) struct DiscoveryEnv {
    /// Optional OS sandbox for the discovered stdio server.
    pub(crate) sandbox: Option<std::sync::Arc<ee_sandbox::SandboxSpec>>,
    #[cfg(test)]
    pub(crate) fake_transport: Option<std::sync::Arc<dyn ee_mcp::fake::FakeMcpTransportFactory>>,
}

/// Resolves one configured server and discovers its tools.
///
/// The caller must have verified workspace trust first.  Missing config,
/// unresolved secret references, connect/handshake failures, and oversized
/// tool lists all fail closed with a secret-free message.
pub(crate) fn discover_server(
    workspace: &Path,
    server_id: &str,
) -> Result<DiscoveredServer, String> {
    let config = crate::config::load_config(Some(workspace));
    let settings = config
        .mcp
        .servers
        .get(server_id)
        .cloned()
        .ok_or_else(|| configured_servers_error(server_id, &config.mcp.servers))?;
    let workspace_refs = crate::workspace_trust::workspace_secret_policy(workspace);
    let store = if crate::secrets::resolve::mcp_server_has_references(&settings) {
        Some(crate::secrets::SecretStore::default().map_err(|error| {
            format!("secrets store unavailable for mcp server {server_id:?}: {error}")
        })?)
    } else {
        None
    };
    let resolved = resolve_mcp_values(server_id, &settings, store.as_ref(), workspace_refs)?;
    let sandbox = discovery_sandbox(workspace, &settings, &config.agents.sandbox.agent_process)?;
    discover_resolved(
        &resolved,
        &DiscoveryEnv {
            sandbox,
            #[cfg(test)]
            fake_transport: None,
        },
    )
}

/// Applies the agent-process containment policy to a stdio discovery spawn.
/// Returns `None` for HTTP servers, sandbox-off config, or explicit `warn`
/// degradation; returns an error when a required sandbox cannot be built.
fn discovery_sandbox(
    workspace: &Path,
    settings: &crate::config::McpServerSettings,
    sandbox: &crate::config::AgentProcessSandboxSettings,
) -> Result<Option<std::sync::Arc<ee_sandbox::SandboxSpec>>, String> {
    if sandbox.mode == crate::config::AgentProcessSandboxMode::Off {
        return Ok(None);
    }
    let crate::config::McpServerSettings::Stdio { cwd, .. } = settings else {
        return Ok(None);
    };
    if !ee_sandbox::cached_probe().available
        && sandbox.on_unavailable == crate::config::SandboxUnavailable::Warn
    {
        eprintln!(
            "ee: warning: agents.sandbox.agent_process backend is unavailable; mcp discovery runs unsandboxed"
        );
        return Ok(None);
    }
    // `deny`/`prompt` keep the spec below so discovery fails closed with the
    // probe detail.
    let policy = crate::agent_launch::agent_process_sandbox_policy(sandbox);
    let cwd = cwd.clone().unwrap_or_else(|| workspace.to_path_buf());
    match policy.spec_for(workspace, &cwd) {
        Ok(spec) => Ok(Some(std::sync::Arc::new(spec))),
        Err(error) if sandbox.on_unavailable == crate::config::SandboxUnavailable::Warn => {
            eprintln!(
                "ee: warning: mcp discovery cannot apply agents.sandbox.agent_process: {error}; running it unsandboxed"
            );
            Ok(None)
        }
        Err(error) => Err(format!(
            "agents.sandbox.agent_process cannot contain mcp server discovery: {error}"
        )),
    }
}

/// Discovery for an already-resolved server (the production path calls this
/// after config and secret resolution; tests call it directly).
pub(crate) fn discover_resolved(
    server: &ResolvedMcpServer,
    env: &DiscoveryEnv,
) -> Result<DiscoveredServer, String> {
    let (transport, transport_identity) = transport_identity(server);
    let mut config = mcp_client_config(server)?;
    if let (ee_mcp::McpServerKind::Stdio(stdio), Some(sandbox)) =
        (&mut config.kind, env.sandbox.as_ref())
    {
        stdio.sandbox = Some(sandbox.clone());
    }
    let server_id = server.id.clone();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|error| format!("cannot start mcp discovery runtime: {error}"))?;

    let outcome = runtime.block_on(async {
        let (events_tx, _events_rx) = tokio::sync::mpsc::unbounded_channel();
        let manager = McpClientManager::new(
            std::collections::BTreeMap::from([(server_id.clone(), config)]),
            events_tx,
        );
        #[cfg(test)]
        if let Some(fake) = &env.fake_transport {
            manager.install_fake_transport(&server_id, fake.clone()).await;
        }
        #[cfg(not(test))]
        let _ = env;
        let result = tokio::time::timeout(DISCOVERY_TIMEOUT, async {
            manager
                .start(&server_id)
                .await
                .map_err(|error| format!("cannot start mcp server {server_id:?}: {error}"))?;
            manager
                .list_tools(&server_id)
                .await
                .map_err(|error| format!("tools/list for mcp server {server_id:?} failed: {error}"))
        })
        .await
        .map_err(|_| format!("mcp server {server_id:?} discovery timed out"))?;
        manager.shutdown().await;
        result
    })?;

    if outcome.len() > MAX_DISCOVERED_TOOLS {
        return Err(format!(
            "mcp server {server_id:?} advertises {} tools; external grants are capped at {MAX_DISCOVERED_TOOLS}",
            outcome.len()
        ));
    }

    let mut tools = Vec::with_capacity(outcome.len());
    for entry in outcome {
        let tool = entry.tool;
        let schema = serde_json::Value::Object((*tool.input_schema).clone());
        let annotations =
            tool.annotations.as_ref().map_or_else(ToolAnnotationsInfo::default, |a| {
                ToolAnnotationsInfo {
                    read_only_hint: a.read_only_hint,
                    destructive_hint: a.destructive_hint,
                    idempotent_hint: a.idempotent_hint,
                    open_world_hint: a.open_world_hint,
                }
            });
        tools.push(DiscoveredTool {
            name: tool.name.to_string(),
            description: tool.description.as_ref().map(|text| bound_text(text, 512)),
            schema_digest: ee_mcp::trust::tool_schema_digest(&schema),
            suggested_category: ee_mcp::trust::classify_tool_annotations(
                annotations.read_only_hint,
                annotations.destructive_hint,
                annotations.idempotent_hint,
            )
            .as_str(),
            annotations,
        });
    }
    tools.sort_by(|left, right| left.name.cmp(&right.name));
    Ok(DiscoveredServer { id: server_id, transport, transport_identity, tools })
}

fn transport_identity(server: &ResolvedMcpServer) -> (ExternalTransportKind, String) {
    let identity = crate::mcp_resolver::external_transport_identity(server);
    match &server.settings {
        crate::config::McpServerSettings::Stdio { .. } => (ExternalTransportKind::Stdio, identity),
        crate::config::McpServerSettings::StreamableHttp { .. } => {
            (ExternalTransportKind::StreamableHttp, identity)
        }
    }
}

fn configured_servers_error(
    server_id: &str,
    servers: &std::collections::BTreeMap<String, crate::config::McpServerSettings>,
) -> String {
    let mut configured = servers.keys().cloned().collect::<Vec<_>>();
    configured.sort();
    if configured.is_empty() {
        return format!(
            "unknown mcp server {server_id:?}; no [mcp.servers] entries are configured"
        );
    }
    format!("unknown mcp server {server_id:?}; configured servers: {}", configured.join(", "))
}

fn bound_text(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_string();
    }
    let mut bounded = text.chars().take(max_chars).collect::<String>();
    bounded.push('…');
    bounded
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::sync::{Arc, Mutex};

    use ee_mcp::fake::{FakeMcpScript, FakeMcpServer, FakeMcpTransport, FakeMcpTransportFactory};
    use serde_json::json;

    use super::*;
    use crate::config::ConfigLayerKind;
    use crate::config::{ConfigSecretValue, McpServerSettings};
    use crate::mcp_resolver::ResolvedMcpServer;

    #[derive(Clone)]
    struct ScriptedFake {
        script: FakeMcpScript,
        handle: Arc<Mutex<Option<FakeMcpServer>>>,
    }

    impl ScriptedFake {
        fn new(script: FakeMcpScript) -> Self {
            Self { script, handle: Arc::new(Mutex::new(None)) }
        }

        fn server(&self) -> FakeMcpServer {
            self.handle
                .lock()
                .expect("fake handle poisoned")
                .clone()
                .expect("fake server not spawned yet")
        }
    }

    impl FakeMcpTransportFactory for ScriptedFake {
        fn build(&self) -> FakeMcpTransport {
            let (server, transport) = FakeMcpServer::spawn(self.script.clone());
            *self.handle.lock().expect("fake handle poisoned") = Some(server);
            transport
        }
    }

    fn wait_fake(fake: &ScriptedFake) {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("join runtime");
        runtime.block_on(fake.server().join(Duration::from_secs(5)));
    }

    fn tools_result(tools: serde_json::Value) -> serde_json::Value {
        json!({
            "tools": tools,
            "resultType": "complete",
            "ttlMs": 0,
            "cacheScope": "private",
        })
    }

    fn script(tools: serde_json::Value) -> FakeMcpScript {
        FakeMcpScript::new()
            .discover_2026_07_28(json!({ "tools": {} }))
            .respond("tools/list", tools_result(tools))
    }

    fn resolved_stdio() -> ResolvedMcpServer {
        ResolvedMcpServer {
            id: "atlas".to_string(),
            settings: McpServerSettings::Stdio {
                command: "/usr/bin/atlas".to_string(),
                args: vec!["--serve".to_string()],
                env: BTreeMap::from([(
                    "ATLAS_TOKEN".to_string(),
                    ConfigSecretValue::new(ConfigLayerKind::UserXdg, "sekrit-value"),
                )]),
                cwd: Some(std::path::PathBuf::from("/work")),
            },
            env: BTreeMap::from([("ATLAS_TOKEN".to_string(), "sekrit-value".to_string())]),
            headers: BTreeMap::new(),
            secrets: vec!["sekrit-value".to_string()],
        }
    }

    fn resolved_http() -> ResolvedMcpServer {
        ResolvedMcpServer {
            id: "remote-atlas".to_string(),
            settings: McpServerSettings::StreamableHttp {
                url: "https://example.com/mcp?token=sekrit-url".to_string(),
                headers: BTreeMap::from([(
                    "Authorization".to_string(),
                    ConfigSecretValue::new(ConfigLayerKind::UserXdg, "Bearer sekrit-value"),
                )]),
                timeout_ms: 30_000,
            },
            env: BTreeMap::new(),
            headers: BTreeMap::from([(
                "Authorization".to_string(),
                "Bearer sekrit-value".to_string(),
            )]),
            secrets: vec!["sekrit-value".to_string()],
        }
    }

    #[test]
    fn stdio_discovery_returns_sorted_exact_tools_and_annotations() {
        let fake = ScriptedFake::new(script(json!([
            {
                "name": "query_graph",
                "description": "query the graph",
                "inputSchema": { "type": "object", "properties": { "query": { "type": "string" } } },
                "annotations": { "readOnlyHint": true, "openWorldHint": false },
            },
            {
                "name": "save_note",
                "inputSchema": { "type": "object" },
            }
        ])));
        let env = DiscoveryEnv { sandbox: None, fake_transport: Some(Arc::new(fake.clone())) };
        let server = discover_resolved(&resolved_stdio(), &env).expect("discovery succeeds");
        assert_eq!(server.id, "atlas");
        assert_eq!(server.transport, ExternalTransportKind::Stdio);
        assert!(server.transport_identity.starts_with("external-stdio:sha256:"));
        assert_eq!(server.tools.len(), 2);
        assert_eq!(server.tools[0].name, "query_graph");
        assert_eq!(server.tools[1].name, "save_note");
        assert_eq!(server.tools[0].annotations.read_only_hint, Some(true));
        assert_eq!(server.tools[0].annotations.open_world_hint, Some(false));
        assert_eq!(server.tools[1].annotations, ToolAnnotationsInfo::default());
        assert_eq!(
            server.tools[0].schema_digest,
            ee_mcp::trust::tool_schema_digest(&json!({
                "type": "object",
                "properties": { "query": { "type": "string" } },
            }))
        );
        let debug = format!("{server:?}");
        assert!(!debug.contains("sekrit"), "secrets never enter discovery output: {debug}");
        wait_fake(&fake);
    }

    #[test]
    fn http_discovery_uses_the_http_fingerprint_without_leaking_url_or_headers() {
        let fake = ScriptedFake::new(script(json!([
            { "name": "query_graph", "inputSchema": { "type": "object" } }
        ])));
        let env = DiscoveryEnv { sandbox: None, fake_transport: Some(Arc::new(fake.clone())) };
        let server = discover_resolved(&resolved_http(), &env).expect("discovery succeeds");
        assert_eq!(server.transport, ExternalTransportKind::StreamableHttp);
        assert!(server.transport_identity.starts_with("external-http:sha256:"));
        let debug = format!("{server:?}");
        for secret in ["sekrit-url", "sekrit-value", "Authorization"] {
            assert!(!debug.contains(secret), "{secret} leaked into {debug}");
        }
        wait_fake(&fake);
    }

    #[test]
    fn fingerprint_changes_when_transport_config_changes() {
        let first = resolved_stdio();
        let base = transport_identity(&first);
        let mut second = first.clone();
        if let McpServerSettings::Stdio { args, .. } = &mut second.settings {
            args.push("--other".to_string());
        }
        assert_ne!(base, transport_identity(&second));

        let mut third = first.clone();
        if let McpServerSettings::Stdio { env, .. } = &mut third.settings {
            env.insert(
                "EXTRA".to_string(),
                ConfigSecretValue::new(ConfigLayerKind::UserXdg, "value"),
            );
        }
        third.env.insert("EXTRA".to_string(), "value".to_string());
        assert_ne!(base, transport_identity(&third));

        let http = transport_identity(&resolved_http());
        assert!(http.1.starts_with("external-http:sha256:"));
    }

    #[test]
    fn oversized_tool_lists_fail_closed() {
        let tools = (0..=MAX_DISCOVERED_TOOLS)
            .map(|index| json!({ "name": format!("tool_{index}"), "inputSchema": { "type": "object" } }))
            .collect::<Vec<_>>();
        let fake = ScriptedFake::new(script(json!(tools)));
        let env = DiscoveryEnv { sandbox: None, fake_transport: Some(Arc::new(fake)) };
        let error = discover_resolved(&resolved_stdio(), &env).expect_err("oversized list fails");
        assert!(error.contains("capped at"), "{error}");
    }
}
