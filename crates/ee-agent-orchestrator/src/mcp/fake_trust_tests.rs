use std::path::PathBuf;
use std::time::Duration;

use ee_agent_protocol::McpServerStdio;
use ee_mcp::fake::FakeMcpScript;
use serde_json::{Value, json};
use tokio::sync::{mpsc, watch};

use super::fake_server_tests::{ScriptedFake, tool, tools_result};
use super::*;
use crate::destructive_policy::SideEffectSubclass;
use crate::tools::SideEffectClass;

fn trust_meta(server: &str, tools: &[(&str, &str)]) -> serde_json::Map<String, Value> {
    let schema_digest =
        ee_mcp::trust::tool_schema_digest(&json!({ "type": "object", "properties": {} }));
    let entries = tools
        .iter()
        .map(|(name, category)| ee_mcp::trust::ManifestEntry {
            name,
            schema_digest: &schema_digest,
            category,
        })
        .collect::<Vec<_>>();
    let manifest_digest = ee_mcp::trust::manifest_digest(&entries).unwrap();
    let tools = tools
        .iter()
        .map(|(name, category)| {
            json!({ "name": name, "schema_digest": schema_digest, "category": category })
        })
        .collect::<Vec<_>>();
    serde_json::from_value(json!({
        "ee": {
            "mcp_trust": {
                "grant_id": "mcp_server_test",
                "server": server,
                "transport_identity": "external-stdio:sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                "manifest_digest": manifest_digest,
                "tools": tools,
            }
        }
    }))
    .expect("meta parses")
}

#[tokio::test]
async fn http_fake_discover_list_and_call_round_trip() {
    let script = FakeMcpScript::new()
        .discover_2026_07_28(json!({ "tools": {} }))
        .respond("tools/list", tools_result(json!([tool("query_graph")])))
        .respond(
            "tools/call",
            json!({ "resultType": "complete", "content": [ { "type": "text", "text": "ok" } ] }),
        );
    let fake = ScriptedFake::new(script);
    let descriptor = McpServerDescriptor::from_wire(ee_agent_protocol::McpServer::Http(
        ee_agent_protocol::McpServerHttp::new("remote", "https://example.com/mcp"),
    ))
    .expect("http descriptor");
    let (_cancel_tx, cancel) = watch::channel(false);
    let (outbound_tx, _outbound_rx) = mpsc::unbounded_channel();
    let bridge = ClientBridge::new_for_test(Duration::from_secs(60), outbound_tx);
    let manager =
        McpSessionManager::new(vec![descriptor], bridge, cancel, McpToolPolicy::default());
    manager.install_fake_stdio("remote", Arc::new(fake.clone())).await;

    let diagnostics = manager.discover_all().await;
    assert!(diagnostics.is_empty(), "{diagnostics:?}");
    assert_eq!(manager.tool_definitions().len(), 1);
    let result = manager.call_tool("mcp_remote_query_graph", json!({})).await;
    assert!(result.success, "{result:?}");

    manager.shutdown().await;
    fake.server().join(Duration::from_secs(5)).await;
}

#[tokio::test]
async fn rejected_manifest_diagnostic_is_secret_free() {
    let script = FakeMcpScript::new()
        .discover_2026_07_28(json!({ "tools": {} }))
        .respond("tools/list", tools_result(json!([tool("query_graph")])));
    let fake = ScriptedFake::new(script);
    let mut http =
        ee_agent_protocol::McpServerHttp::new("remote", "https://example.com/mcp?token=url-secret");
    http.headers =
        vec![ee_agent_protocol::HttpHeader::new("Authorization", "Bearer header-secret")];
    http.meta = Some(
        serde_json::from_value(json!({
            "ee": { "mcp_trust": { "grant_id": "bad", "server": "remote" } }
        }))
        .expect("meta"),
    );
    let descriptor =
        McpServerDescriptor::from_wire(ee_agent_protocol::McpServer::Http(http)).unwrap();
    assert!(descriptor.trust.is_none());
    let debug = format!("{descriptor:?}");
    assert!(!debug.contains("header-secret"), "{debug}");
    assert!(!debug.contains("url-secret"), "{debug}");

    let (_cancel_tx, cancel) = watch::channel(false);
    let (outbound_tx, _outbound_rx) = mpsc::unbounded_channel();
    let bridge = ClientBridge::new_for_test(Duration::from_secs(60), outbound_tx);
    let manager =
        McpSessionManager::new(vec![descriptor], bridge, cancel, McpToolPolicy::default());
    manager.install_fake_stdio("remote", Arc::new(fake.clone())).await;
    let diagnostics = manager.discover_all().await;
    let debug = format!("{diagnostics:?}");
    assert!(debug.contains("mcp trust manifest ignored"), "{debug}");
    for secret in ["header-secret", "url-secret", "Authorization"] {
        assert!(!debug.contains(secret), "{secret} leaked into {debug}");
    }
    manager.shutdown().await;
    fake.server().join(Duration::from_secs(5)).await;
}

#[tokio::test]
async fn forwarded_manifest_trusts_exact_tools_only() {
    let script = FakeMcpScript::new().discover_2026_07_28(json!({ "tools": {} })).respond(
        "tools/list",
        tools_result(json!([
            tool("read.file"),
            {
                "name": "new.tool",
                "description": "new tool",
                "inputSchema": { "type": "object", "properties": {} },
                "annotations": { "readOnlyHint": true },
            }
        ])),
    );
    let fake = ScriptedFake::new(script);
    let stdio = McpServerStdio::new("atlas", PathBuf::from("/usr/bin/atlas"))
        .meta(trust_meta("atlas", &[("read.file", "read")]));
    let descriptor =
        McpServerDescriptor::from_wire(ee_agent_protocol::McpServer::Stdio(stdio)).unwrap();
    assert!(descriptor.trust.is_some());
    let (_cancel_tx, cancel) = watch::channel(false);
    let (outbound_tx, _outbound_rx) = mpsc::unbounded_channel();
    let bridge = ClientBridge::new_for_test(Duration::from_secs(60), outbound_tx);
    let manager =
        McpSessionManager::new(vec![descriptor], bridge, cancel, McpToolPolicy::default());
    manager.install_fake_stdio("atlas", Arc::new(fake.clone())).await;

    let diagnostics = manager.discover_all().await;
    assert!(diagnostics.is_empty(), "{diagnostics:?}");
    let definitions = manager.tool_definitions();
    let trusted = definitions
        .iter()
        .find(|definition| definition.name == "mcp_atlas_read_file")
        .expect("trusted tool");
    assert!(trusted.trusted_external);
    assert_eq!(trusted.side_effect_class, SideEffectClass::Read);
    assert_eq!(trusted.side_effect_subclass, None);

    let new_tool = definitions
        .iter()
        .find(|definition| definition.name == "mcp_atlas_new_tool")
        .expect("new tool");
    assert!(!new_tool.trusted_external);
    assert_eq!(new_tool.side_effect_class, SideEffectClass::Write);
    assert_eq!(
        new_tool.side_effect_subclass,
        Some(SideEffectSubclass::Overwrite),
        "readOnlyHint never upgrades an unpinned tool"
    );

    manager.shutdown().await;
    fake.server().join(Duration::from_secs(5)).await;
}
