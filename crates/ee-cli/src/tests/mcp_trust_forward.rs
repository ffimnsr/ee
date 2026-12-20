//! External MCP trust forwarding into `session/new` entries.
//!
//! These tests use literal config values only (no keychain), a temp state
//! directory, and no agent transport or MCP process.

use ee_agent_protocol::McpServer;

use crate::app::App;
use crate::mcp_resolver::{ResolvedMcpServer, external_transport_identity};
use crate::mcp_trust::McpTrustStore;
use crate::policy::{McpServerGrant, McpServerToolGrant, TrustCategory, WorkspaceIdentity};
use crate::tests::helpers::{CurrentDirGuard, EnvVarGuard};
use crate::workspace_trust::{WorkspaceTrustDecision, WorkspaceTrustStore};

const MCP_TOML: &str = r#"
[mcp.servers.atlas]
transport = "stdio"
command = "atlas-mcp"
args = ["--serve"]
env = { ATLAS_TOKEN = "literal-secret" }

[mcp.servers.remote]
transport = "streamable_http"
url = "https://example.com/mcp?token=url-secret"
headers = { Authorization = "Bearer header-secret" }
"#;

fn tool(name: &str, category: TrustCategory) -> McpServerToolGrant {
    McpServerToolGrant {
        tool: name.to_string(),
        category,
        tool_schema_version: 1,
        unrestricted: false,
        schema_digest: Some(ee_mcp::trust::tool_schema_digest(&serde_json::json!({
            "type": "object",
            "properties": { "query": { "type": "string" } },
        }))),
    }
}

fn grant_for(workspace: WorkspaceIdentity, server: &ResolvedMcpServer) -> McpServerGrant {
    let tools =
        vec![tool("query_graph", TrustCategory::Read), tool("save_note", TrustCategory::Any)];
    let entries = tools
        .iter()
        .map(|pin| ee_mcp::trust::ManifestEntry {
            name: pin.tool.as_str(),
            schema_digest: pin.schema_digest.as_deref().unwrap_or_default(),
            category: pin.category.as_str(),
        })
        .collect::<Vec<_>>();
    let manifest = ee_mcp::trust::manifest_digest(&entries).unwrap();
    McpServerGrant::new_external(
        format!("mcp_server_{}", server.id),
        workspace,
        server.id.clone(),
        external_transport_identity(server),
        "2026-11-26T00:00:00Z".to_string(),
        tools,
        manifest,
    )
    .unwrap()
}

fn trust_meta(entry: &McpServer) -> Option<&serde_json::Value> {
    match entry {
        McpServer::Stdio(stdio) => stdio.meta.as_ref()?.get("ee")?.get("mcp_trust"),
        McpServer::Http(http) => http.meta.as_ref()?.get("ee")?.get("mcp_trust"),
        _ => None,
    }
}

fn trust_diagnostic(entry: &McpServer) -> Option<&str> {
    match entry {
        McpServer::Stdio(stdio) => {
            stdio.meta.as_ref()?.get("ee")?.get("mcp_trust_diagnostic")?.as_str()
        }
        McpServer::Http(http) => {
            http.meta.as_ref()?.get("ee")?.get("mcp_trust_diagnostic")?.as_str()
        }
        _ => None,
    }
}

fn entry<'a>(entries: &'a [McpServer], name: &str) -> &'a McpServer {
    entries
        .iter()
        .find(|entry| match entry {
            McpServer::Stdio(stdio) => stdio.name == name,
            McpServer::Http(http) => http.name == name,
            _ => false,
        })
        .unwrap_or_else(|| panic!("missing forwarded entry {name}"))
}

#[test]
fn session_new_forwarding_attaches_unrestricted_and_drops_on_config_change() {
    let temp = tempfile::tempdir().expect("temp dir");
    let home = tempfile::tempdir().expect("home temp dir");
    let _cwd_lock = crate::config::test_cwd_lock().lock().unwrap();
    let _cwd_restore = CurrentDirGuard::capture();
    std::env::set_current_dir(temp.path()).unwrap();
    let _home_guard = EnvVarGuard::set("HOME", home.path());
    let _xdg_guard = EnvVarGuard::set("XDG_CONFIG_HOME", home.path().join("xdg"));
    std::fs::write(temp.path().join(".ee.toml"), MCP_TOML).unwrap();

    let mut app = App::from_path(None).unwrap();
    let state = temp.path().join("state");
    std::fs::create_dir_all(&state).unwrap();
    app.agents.test_trust_store_base = Some(state.clone());
    let workspace_trust = WorkspaceTrustStore::at(&state, temp.path()).unwrap();
    workspace_trust.set_decision(WorkspaceTrustDecision::Trusted).unwrap();

    let resolved = app.resolve_mcp_servers();
    let store = McpTrustStore::at(&state, temp.path()).unwrap();
    let atlas = resolved.iter().find(|server| server.id == "atlas").expect("atlas resolved");
    let unrestricted = McpServerGrant::new_external_with_mode(
        String::from("mcp_server_atlas"),
        *store.workspace(),
        atlas.id.clone(),
        external_transport_identity(atlas),
        String::from("2026-11-26T00:00:00Z"),
        Vec::new(),
        crate::policy::ExternalGrantOptions {
            manifest_digest: ee_mcp::trust::manifest_digest(&[]).unwrap(),
            trust_mode: ee_mcp::trust::ExternalTrustMode::Unrestricted,
        },
    )
    .expect("unrestricted grant");
    store.add_grant(unrestricted).unwrap();

    let entries = app.mcp_forward_entries("test-agent");
    let manifest = trust_meta(entry(&entries, "atlas")).expect("unrestricted manifest");
    assert_eq!(manifest["trust_mode"], "unrestricted");
    assert_eq!(manifest["tools"], serde_json::json!([]));
    assert!(trust_meta(entry(&entries, "remote")).is_none(), "other servers stay untrusted");

    // Config repoint invalidates the canonical transport fingerprint.
    let repointed = MCP_TOML.replace("command = \"atlas-mcp\"", "command = \"atlas-mcp-v2\"");
    std::fs::write(temp.path().join(".ee.toml"), repointed).unwrap();
    let mut repointed_app = App::from_path(None).unwrap();
    repointed_app.agents.test_trust_store_base = Some(state.clone());
    let entries = repointed_app.mcp_forward_entries("test-agent");
    let atlas_entry = entry(&entries, "atlas");
    assert!(trust_meta(atlas_entry).is_none(), "config repoint must drop unrestricted trust");
    assert!(
        trust_diagnostic(atlas_entry).is_some_and(|text| text.contains("fingerprint")),
        "diagnostic explains the dropped grant"
    );

    // Untrusted workspace drops every workspace-defined server.
    workspace_trust.set_decision(WorkspaceTrustDecision::Untrusted).unwrap();
    let entries = app.mcp_forward_entries("test-agent");
    assert!(
        entries.iter().all(|entry| match entry {
            McpServer::Stdio(stdio) => stdio.name != "atlas",
            McpServer::Http(http) => http.name != "atlas",
            _ => true,
        }),
        "untrusted workspace must not forward the server"
    );
}

#[test]
fn session_new_forwarding_attaches_and_reloads_external_trust() {
    let temp = tempfile::tempdir().expect("temp dir");
    let home = tempfile::tempdir().expect("home temp dir");
    let _cwd_lock = crate::config::test_cwd_lock().lock().unwrap();
    let _cwd_restore = CurrentDirGuard::capture();
    std::env::set_current_dir(temp.path()).unwrap();
    let _home_guard = EnvVarGuard::set("HOME", home.path());
    let _xdg_guard = EnvVarGuard::set("XDG_CONFIG_HOME", home.path().join("xdg"));
    std::fs::write(temp.path().join(".ee.toml"), MCP_TOML).unwrap();

    let mut app = App::from_path(None).unwrap();
    let state = temp.path().join("state");
    std::fs::create_dir_all(&state).unwrap();
    app.agents.test_trust_store_base = Some(state.clone());

    let workspace_trust = WorkspaceTrustStore::at(&state, temp.path()).unwrap();
    workspace_trust.set_decision(WorkspaceTrustDecision::Trusted).unwrap();

    let resolved = app.resolve_mcp_servers();
    assert_eq!(resolved.len(), 2, "literal server config resolves without secrets");
    let store = McpTrustStore::at(&state, temp.path()).unwrap();
    for server in &resolved {
        store.add_grant(grant_for(*store.workspace(), server)).unwrap();
    }

    let entries = app.mcp_forward_entries("test-agent");
    let atlas = trust_meta(entry(&entries, "atlas")).expect("atlas trust manifest");
    assert_eq!(atlas["tools"].as_array().unwrap().len(), 2);
    assert_eq!(atlas["trust_mode"], "pinned");
    let remote = trust_meta(entry(&entries, "remote")).expect("remote trust manifest");
    assert_eq!(remote["tools"].as_array().unwrap().len(), 2);
    for manifest in [atlas, remote] {
        let encoded = manifest.to_string();
        for secret in ["literal-secret", "header-secret", "url-secret"] {
            assert!(!encoded.contains(secret), "{secret} leaked into {encoded}");
        }
    }

    // Config repoint changes the transport fingerprint: no trust follows.
    let repointed = MCP_TOML.replace("command = \"atlas-mcp\"", "command = \"atlas-mcp-v2\"");
    std::fs::write(temp.path().join(".ee.toml"), repointed).unwrap();
    let mut repointed_app = App::from_path(None).unwrap();
    repointed_app.agents.test_trust_store_base = Some(state.clone());
    let entries = repointed_app.mcp_forward_entries("test-agent");
    let atlas_entry = entry(&entries, "atlas");
    assert!(trust_meta(atlas_entry).is_none(), "config repoint must drop trust");
    let diagnostic = trust_diagnostic(atlas_entry).expect("fingerprint mismatch diagnostic");
    assert!(diagnostic.contains("fingerprint"), "{diagnostic}");
    for secret in ["literal-secret", "header-secret", "url-secret"] {
        assert!(!diagnostic.contains(secret), "{secret} leaked into {diagnostic}");
    }

    // Revocation removes the manifest on the next forward (cache reload).
    store.revoke("atlas", None).unwrap();
    let entries = app.mcp_forward_entries("test-agent");
    assert!(trust_meta(entry(&entries, "atlas")).is_none());
    assert!(trust_meta(entry(&entries, "remote")).is_some(), "other grants survive");

    // Untrusting the workspace blocks every workspace-defined MCP server, so
    // it is never resolved or forwarded at all.
    workspace_trust.set_decision(WorkspaceTrustDecision::Untrusted).unwrap();
    let entries = app.mcp_forward_entries("test-agent");
    assert!(
        entries.iter().all(|entry| match entry {
            McpServer::Stdio(stdio) => stdio.name != "remote",
            McpServer::Http(http) => http.name != "remote",
            _ => true,
        }),
        "untrusted workspace must not forward a workspace-defined server"
    );
}
