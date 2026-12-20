use std::path::PathBuf;
use std::time::Duration;

use ee_agent_protocol::McpServerAcpId;
use serde_json::{Value, json};
use tokio::sync::watch;

use super::super::resolve::policy_filters_all;
use super::super::transport::stdio_cwd;
use super::*;
use crate::destructive_policy::SideEffectSubclass;
use crate::policy::PolicyEngine;
use crate::tools::SideEffectClass;

fn acp_descriptor() -> McpServerDescriptor {
    McpServerDescriptor::from_wire(ee_agent_protocol::ee_proxy_acp_entry(McpServerAcpId::new(
        "ee-mcp-proxy:test",
    )))
    .expect("descriptor validates")
}

fn test_bridge() -> ClientBridge {
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    ClientBridge::new_for_test(Duration::from_secs(60), tx)
}

fn manager_with(
    descriptors: Vec<McpServerDescriptor>,
) -> (McpSessionManager, watch::Receiver<bool>) {
    let (_cancel_tx, cancel) = watch::channel(false);
    let manager = McpSessionManager::new(
        descriptors,
        test_bridge(),
        cancel.clone(),
        McpToolPolicy::default(),
    );
    (manager, cancel)
}

fn tool(name: &str, schema: Value) -> rmcp::model::Tool {
    serde_json::from_value(json!({
        "name": name,
        "description": format!("tool {name}"),
        "inputSchema": schema,
    }))
    .expect("tool deserializes")
}

#[test]
fn tool_definitions_carry_classification_and_schema() {
    let policy = McpToolPolicy::default();
    let resolved = resolve_mcp_tool(
        "ee",
        &tool("ee_workspace_roots", json!({"type": "object"})),
        &policy,
        None,
    )
    .expect("resolves");
    let info = resolved.into_info();
    let definition = info.to_definition();
    assert_eq!(definition.name, "ee_workspace_roots");
    assert_eq!(definition.side_effect_class, SideEffectClass::Read);
    assert_eq!(definition.side_effect_subclass, None);
}

#[test]
fn unknown_external_tools_get_conservative_definition() {
    let policy = McpToolPolicy::default();
    let resolved =
        resolve_mcp_tool("external", &tool("write.file", json!({"type": "object"})), &policy, None)
            .expect("resolves");
    let definition = resolved.into_info().to_definition();
    assert_eq!(definition.name, "mcp_external_write_file");
    assert_eq!(definition.side_effect_class, SideEffectClass::Write);
    assert_eq!(
        definition.side_effect_subclass,
        Some(SideEffectSubclass::Overwrite),
        "unknown tools keep the conservative destructive subclass"
    );
}

#[test]
fn web_context_tools_get_extended_round_trip_timeout() {
    let (manager, _cancel) = manager_with(Vec::new());
    let arguments = serde_json::Map::new();
    for name in ["ee_web_search", "ee_fetch_url", "ee_browser_run_json"] {
        assert_eq!(
            manager.call_timeout(name, &arguments),
            crate::config::DEFAULT_WEB_CONTEXT_TIMEOUT,
            "{name}"
        );
    }
    assert_eq!(manager.call_timeout("ee_workspace_roots", &arguments), manager.timeout);

    let (_cancel_tx, cancel) = watch::channel(false);
    let policy = McpToolPolicy { request_timeout_ms: 150_000, ..McpToolPolicy::default() };
    let raised = McpSessionManager::new(Vec::new(), test_bridge(), cancel, policy);
    assert_eq!(
        raised.call_timeout("ee_fetch_url", &arguments),
        Duration::from_millis(150_000),
        "configured manager timeout above the web floor must win"
    );
}

#[test]
fn invalid_schemas_fail_closed_per_tool() {
    let policy = McpToolPolicy::default();
    let error = resolve_mcp_tool(
        "ee",
        &tool("ee_list_directory", json!({ "type": "array" })),
        &policy,
        None,
    )
    .expect_err("array schema rejected");
    assert!(error.contains("must be \"object\""), "{error}");
}

#[test]
fn normalize_call_tool_result_maps_is_error_to_failure() {
    let mut result = rmcp::model::CallToolResult::default();
    result.content = vec![rmcp::model::ContentBlock::text("boom")];
    result.is_error = Some(true);
    let normalized = normalize_call_tool_result("ee_x", result);
    assert!(!normalized.success);
    assert_eq!(normalized.error_kind, Some(ToolErrorKind::Backend));
    assert!(normalized.text_output.contains("boom"));
}

#[test]
fn normalize_call_tool_result_keeps_text_and_structured_output() {
    let mut result = rmcp::model::CallToolResult::default();
    result.content = vec![rmcp::model::ContentBlock::text("text")];
    result.structured_content = Some(json!({ "roots": [] }));
    let normalized = normalize_call_tool_result("ee_x", result);
    assert!(normalized.success);
    assert_eq!(normalized.text_output, "text");
    assert_eq!(normalized.structured_output, Some(json!({ "roots": [] })));
}

#[test]
fn normalize_call_tool_result_empty_success_stays_successful() {
    let normalized = normalize_call_tool_result("ee_x", rmcp::model::CallToolResult::default());
    assert!(normalized.success);
    assert!(normalized.text_output.contains("completed"));
}

#[test]
fn policy_filters_all_detects_full_policy_denial() {
    let engine = PolicyEngine::default(); // reads only
    let policy = McpToolPolicy::default();
    let write =
        resolve_mcp_tool("external", &tool("write", json!({"type": "object"})), &policy, None)
            .expect("resolves")
            .into_info()
            .to_definition();
    let read = resolve_mcp_tool(
        "ee",
        &tool("ee_workspace_roots", json!({"type": "object"})),
        &policy,
        None,
    )
    .expect("resolves")
    .into_info()
    .to_definition();
    assert!(policy_filters_all(&engine, std::slice::from_ref(&write)));
    assert!(!policy_filters_all(&engine, std::slice::from_ref(&read)));
    assert!(!policy_filters_all(&engine, &[read, write]));
    assert!(!policy_filters_all(&engine, &[]), "no tools is not a policy filter");
}

#[test]
fn stdio_discovery_failure_appends_redacted_stderr_tail() {
    let stdio = McpServerStdio::new("srv", PathBuf::from("/bin/server"))
        .env(vec![ee_agent_protocol::EnvVariable::new("API_TOKEN", "sekrit-value")]);
    let diagnostics = Arc::new(StdMutex::new(ee_mcp::transport::BoundedDiagnostics::new(4_096)));
    diagnostics.lock().expect("diagnostics poisoned").push(b"fatal: bad config sekrit-value\n");

    let error = with_stdio_stderr(
        McpDiscoveryError::Protocol("handshake failed".into()),
        &diagnostics,
        &stdio,
    );
    let text = error.to_string();
    assert!(text.contains("handshake failed"), "{text}");
    assert!(text.contains("stderr:"), "{text}");
    assert!(text.contains("fatal: bad config"), "{text}");
    assert!(!text.contains("sekrit-value"), "env value leaked: {text}");
}

#[test]
fn stdio_cwd_comes_from_meta_extension() {
    let mut stdio = McpServerStdio::new("srv", PathBuf::from("/bin/server"));
    stdio.meta = Some(
        serde_json::from_value(json!({
            "ee": { "cwd": "/work" },
        }))
        .expect("meta parses"),
    );
    assert_eq!(stdio_cwd(&stdio), Some(PathBuf::from("/work")));
}

#[tokio::test]
async fn unknown_tool_call_fails_closed_without_transport() {
    let (manager, _cancel) = manager_with(vec![acp_descriptor()]);
    let result = manager.call_tool("nope", json!({})).await;
    assert!(!result.success);
    assert_eq!(result.error_kind, Some(ToolErrorKind::Backend));
}

#[tokio::test]
async fn cancelled_turn_aborts_discovery_with_diagnostic() {
    let (cancel_tx, cancel) = watch::channel(true);
    let _ = cancel_tx;
    let manager = McpSessionManager::new(
        vec![acp_descriptor()],
        test_bridge(),
        cancel,
        McpToolPolicy::default(),
    );
    let diagnostics = manager.discover_all().await;
    assert!(diagnostics.iter().any(|d| d.message.contains("cancelled")), "{diagnostics:?}");
    assert!(manager.tool_definitions().is_empty(), "no tools after cancellation");
}

#[tokio::test]
async fn shutdown_is_idempotent() {
    let (manager, _cancel) = manager_with(vec![acp_descriptor()]);
    manager.shutdown().await;
    manager.shutdown().await;
    assert!(manager.tool_definitions().is_empty());
}
