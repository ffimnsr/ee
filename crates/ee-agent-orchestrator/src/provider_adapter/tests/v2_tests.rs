//! Provider-adapter tests: ACP v2 client-tool routing.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use ee_agent_acp_server::UpdateSink;
use ee_agent_acp_server::server::OutboundEvent;
use ee_agent_protocol::{
    ContentBlock, McpServerAcpId, ProtocolVersion, RawJsonRpcMessage, RawJsonRpcParams, Response,
    TextContent,
};
use serde_json::{Value, json};
use tokio::sync::{mpsc, oneshot, watch};

use super::*;
use crate::test_support::FakeModel;

fn ee_tool(name: &str) -> Value {
    json!({
        "name": name,
        "description": format!("{name} tool"),
        "inputSchema": { "type": "object", "properties": {} },
    })
}

fn mcp_host_result(
    method: &str,
    params: &Value,
    tools: &Value,
    calls: &Mutex<Vec<String>>,
) -> Option<Value> {
    match method {
        "mcp/connect" => Some(json!({ "connectionId": "conn-1" })),
        "mcp/disconnect" => Some(json!({})),
        "mcp/message" => {
            let inner = params.get("method").and_then(Value::as_str).unwrap_or_default();
            match inner {
                "server/discover" => Some(json!({
                    "resultType": "complete",
                    "supportedVersions": ["2026-07-28"],
                    "capabilities": { "tools": {} },
                    "ttlMs": 0,
                    "cacheScope": "private",
                })),
                "tools/list" => Some(json!({
                    "tools": tools,
                    "resultType": "complete",
                    "ttlMs": 0,
                    "cacheScope": "private",
                })),
                "tools/call" => {
                    let name = params
                        .pointer("/params/name")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string();
                    calls.lock().expect("calls poisoned").push(name.clone());
                    Some(match name.as_str() {
                        "ee_write_text_file" => json!({
                            "resultType": "complete",
                            "content": [{ "type": "text", "text": "wrote file" }],
                        }),
                        "ee_terminal_create" => json!({
                            "resultType": "complete",
                            "content": [{ "type": "text", "text": "term-cargo" }],
                        }),
                        "ee_terminal_wait_long" => json!({
                            "resultType": "complete",
                            "content": [{ "type": "text", "text": "done" }],
                            "structuredContent": {
                                "completed": true,
                                "exitStatus": { "exitCode": 0 },
                            },
                        }),
                        "ee_terminal_output" => json!({
                            "resultType": "complete",
                            "content": [{ "type": "text", "text": "cargo ok" }],
                            "structuredContent": { "output": "cargo ok", "truncated": false },
                        }),
                        "ee_terminal_kill" => json!({
                            "resultType": "complete",
                            "content": [{ "type": "text", "text": "killed" }],
                        }),
                        "ee_terminal_release" => json!({
                            "resultType": "complete",
                            "content": [{ "type": "text", "text": "released" }],
                        }),
                        other => panic!("unexpected MCP tool call {other:?}"),
                    })
                }
                other => panic!("unexpected inner MCP method {other:?}"),
            }
        }
        other => panic!("unexpected client request {other:?}"),
    }
}

async fn run_mcp_host(
    mut rx: mpsc::UnboundedReceiver<OutboundEvent>,
    bridge: ee_agent_acp_server::ClientBridge,
    tools: Value,
    calls: Arc<Mutex<Vec<String>>>,
    mut stop: oneshot::Receiver<()>,
) {
    loop {
        tokio::select! {
            _ = &mut stop => break,
            event = rx.recv() => {
                let Some(event) = event else { break };
                let OutboundEvent::ClientRequest { frame } = event else { continue };
                let RawJsonRpcMessage::Request(request) = frame else { continue };
                let params = match request.params {
                    None => Value::Null,
                    Some(RawJsonRpcParams::Object(map)) => Value::Object(map),
                    Some(RawJsonRpcParams::Array(array)) => Value::Array(array),
                };
                let method = request.method.to_string();
                let result = mcp_host_result(&method, &params, &tools, &calls)
                    .unwrap_or_else(|| panic!("unexpected client request {method:?}: {params}"));
                bridge.handle_response(Response::Result { id: request.id, result });
            }
        }
    }
}

#[tokio::test]
async fn provider_prompt_on_v2_hides_native_client_tools_and_exposes_mcp_terminal_tools() {
    let model = Arc::new(FakeModel::new(vec![ModelResponse::new().text("done").completed()]));
    let policy = PolicyEngine::new(
        crate::policy::ToolPolicy {
            allow_write: true,
            allow_execute: true,
            allow_delegate: true,
            ..crate::policy::ToolPolicy::default()
        }
        .allow_side_effect_subclass(crate::destructive_policy::SideEffectSubclass::Overwrite),
    );
    let provider = OrchestratorProvider::with_policy(
        OrchestratorProviderConfig::default(),
        model.clone(),
        policy,
    );

    let (tx, rx) = mpsc::unbounded_channel();
    let bridge =
        ee_agent_acp_server::ClientBridge::new_for_test(Duration::from_secs(5), tx.clone());
    bridge.pin_protocol_version_for_test(ProtocolVersion::V2);
    let tools = json!(
        [
            "ee_read_text_file",
            "ee_write_text_file",
            "ee_terminal_create",
            "ee_terminal_output",
            "ee_terminal_output_since",
            "ee_terminal_wait",
            "ee_terminal_wait_long",
            "ee_terminal_kill",
            "ee_terminal_release",
            "ee_terminal_open",
            "ee_terminal_list",
            "ee_terminal_input",
            "ee_terminal_resize",
            "ee_terminal_screen",
            "ee_terminal_wait_activity",
            "ee_search_files",
            "ee_search_text_regex",
        ]
        .into_iter()
        .map(ee_tool)
        .collect::<Vec<_>>()
    );
    let (stop_tx, stop_rx) = oneshot::channel();
    let calls = Arc::new(Mutex::new(Vec::new()));
    let host = tokio::spawn(run_mcp_host(rx, bridge.clone(), tools, calls.clone(), stop_rx));

    let workspace = tempfile::tempdir().expect("temp workspace");
    let mut new_ctx = NewSessionContext::new(workspace.path());
    new_ctx.mcp_servers =
        vec![ee_agent_protocol::ee_proxy_acp_entry(McpServerAcpId::new("ee-mcp-proxy:v2-test"))];
    let init = provider.new_session(new_ctx).await.expect("session starts");
    let session_id = init.session_id;
    provider
        .set_mode(SetModeContext::new(session_id.clone(), ee_agent_protocol::WRITE_MODE_ID))
        .await
        .expect("write mode applies");

    let sink = UpdateSink::new_for_test(session_id.clone(), tx.clone());
    let prompt_ctx = PromptContext::new(
        session_id.clone(),
        vec![ContentBlock::Text(TextContent::new("inspect the project"))],
    );
    let (_cancel_tx, cancel_rx) = watch::channel(false);
    provider.prompt(prompt_ctx, sink, bridge, cancel_rx).await.expect("prompt completes");

    let requests = model.requests();
    let request = requests.first().expect("model request recorded");
    let names: Vec<&str> = request.tools.iter().map(|tool| tool.name.as_str()).collect();
    for hidden in [
        "read_file",
        "write_file",
        "create_terminal",
        "terminal_output",
        "wait_for_terminal_exit",
        "kill_terminal",
        "release_terminal",
        "cargo_check",
    ] {
        assert!(!names.contains(&hidden), "v2 advertised removed native tool {hidden}: {names:?}");
    }
    for expected in [
        "ee_read_text_file",
        "ee_write_text_file",
        "ee_terminal_create",
        "ee_terminal_wait_long",
        "ee_terminal_output",
        "ee_terminal_kill",
        "ee_terminal_release",
        "ee_terminal_open",
        "ee_terminal_list",
        "ee_terminal_input",
        "ee_terminal_resize",
        "ee_terminal_screen",
        "ee_terminal_wait_activity",
    ] {
        assert!(names.contains(&expected), "v2 missing MCP tool {expected}: {names:?}");
    }
    let transcript = request
        .transcript
        .iter()
        .map(crate::model::ModelMessage::text_content)
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        transcript.contains("Start commands with `ee_terminal_create`"),
        "v2 prompt must carry MCP terminal guidance"
    );
    assert!(
        transcript.contains("Interactive PTY sessions persist across turns"),
        "v2 prompt must carry interactive PTY guidance"
    );
    assert!(
        transcript.contains("never validation evidence"),
        "v2 prompt must forbid treating interactive PTY output as validation"
    );
    assert!(
        !transcript.contains("Run shell commands through `create_terminal`"),
        "v2 prompt must not carry native terminal guidance"
    );

    provider.close_session(session_id).await.expect("session closes");
    let _ = stop_tx.send(());
    let _ = host.await;
}

#[tokio::test]
async fn provider_v2_post_write_validation_uses_mcp_terminal_tools() {
    let workspace = tempfile::tempdir().expect("temp workspace");
    let file_path = workspace.path().join("src/lib.rs");
    std::fs::create_dir_all(file_path.parent().expect("parent")).expect("create src dir");
    let model = Arc::new(FakeModel::new(vec![
        ModelResponse::new().tool_intents(vec![crate::tools::ToolIntent::new(
            "tc-1",
            "ee_write_text_file",
            json!({ "path": file_path.display().to_string(), "content": "fn main() {}" }),
        )]),
        ModelResponse::new().text("done").completed(),
    ]));
    let policy = PolicyEngine::new(
        crate::policy::ToolPolicy {
            allow_write: true,
            allow_execute: true,
            allow_delegate: true,
            ..crate::policy::ToolPolicy::default()
        }
        .allow_side_effect_subclass(crate::destructive_policy::SideEffectSubclass::Overwrite),
    );
    let mut provider_config = OrchestratorProviderConfig::default();
    provider_config.orchestrator.recovery = crate::config::RecoveryConfig::memory_only();
    let provider = OrchestratorProvider::with_policy(provider_config, model.clone(), policy);

    let (tx, rx) = mpsc::unbounded_channel();
    let bridge =
        ee_agent_acp_server::ClientBridge::new_for_test(Duration::from_secs(5), tx.clone());
    bridge.pin_protocol_version_for_test(ProtocolVersion::V2);
    let tools = json!(
        [
            "ee_write_text_file",
            "ee_terminal_create",
            "ee_terminal_output",
            "ee_terminal_output_since",
            "ee_terminal_wait",
            "ee_terminal_wait_long",
            "ee_terminal_kill",
            "ee_terminal_release",
            "ee_terminal_open",
            "ee_terminal_list",
            "ee_terminal_input",
            "ee_terminal_resize",
            "ee_terminal_screen",
            "ee_terminal_wait_activity",
        ]
        .into_iter()
        .map(ee_tool)
        .collect::<Vec<_>>()
    );
    let calls = Arc::new(Mutex::new(Vec::new()));
    let (stop_tx, stop_rx) = oneshot::channel();
    let host = tokio::spawn(run_mcp_host(rx, bridge.clone(), tools, calls.clone(), stop_rx));

    let mut new_ctx = NewSessionContext::new(workspace.path());
    new_ctx.mcp_servers = vec![ee_agent_protocol::ee_proxy_acp_entry(McpServerAcpId::new(
        "ee-mcp-proxy:v2-validation",
    ))];
    let init = provider.new_session(new_ctx).await.expect("session starts");
    let session_id = init.session_id;
    provider
        .set_mode(SetModeContext::new(session_id.clone(), ee_agent_protocol::WRITE_MODE_ID))
        .await
        .expect("write mode applies");
    let sink = UpdateSink::new_for_test(session_id.clone(), tx.clone());
    let prompt_ctx = PromptContext::new(
        session_id.clone(),
        vec![ContentBlock::Text(TextContent::new("write a Rust file"))],
    );
    let (_cancel_tx, cancel_rx) = watch::channel(false);
    provider.prompt(prompt_ctx, sink, bridge, cancel_rx).await.expect("prompt completes");

    assert!(model.requests().len() >= 2, "tool turn plus final model response");
    let runtime = provider.session_runtime(session_id.0.as_ref()).expect("live session runtime");
    assert!(
        runtime.event_snapshot().iter().any(|event| matches!(
            event,
            crate::events::OrchestratorEvent::ToolFinished {
                tool_name,
                success: true,
                ..
            } if tool_name == "cargo_check"
        )),
        "v2 post-write validation must run and pass cargo_check"
    );
    let calls = calls.lock().expect("calls poisoned").clone();
    for expected in [
        "ee_write_text_file",
        "ee_terminal_create",
        "ee_terminal_wait_long",
        "ee_terminal_output",
        "ee_terminal_release",
    ] {
        assert!(calls.contains(&expected.to_string()), "missing MCP call {expected}: {calls:?}");
    }

    provider.close_session(session_id).await.expect("session closes");
    let _ = stop_tx.send(());
    let _ = host.await;
}
