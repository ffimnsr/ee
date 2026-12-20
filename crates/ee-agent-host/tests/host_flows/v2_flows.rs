//! Host-flow tests for the v2 client surface.
//!
//! The v2 mode (`AgentConnectionOptions.protocol_version = V2`) pins the
//! connection to the draft v2 wire: v2-shaped initialize, the v2 prompt
//! lifecycle (acknowledgment + idle state update), v2 session requests, and
//! the removed v1 methods failing closed.

use super::*;
use ee_agent_protocol::{MessageId, ToolCallId};

/// A scripted agent answering the v2 handshake and a v2 session/new.
pub(super) fn v2_base_script() -> FakeAgentScript {
    FakeAgentScript::new()
        .wait_for("initialize")
        .respond(json!({
            "protocolVersion": 2,
            "info": { "name": "fake-agent-v2", "title": "Fake v2 Agent", "version": "1.0.0" },
            "capabilities": { "session": { "mcp": { "stdio": {}, "acp": {} } } },
            "authMethods": [],
        }))
        .wait_for("session/new")
        .respond(json!({ "sessionId": "s1", "configOptions": [] }))
}

/// A v2 agent that only offers stdio MCP (no `session.mcp.acp`).
pub(super) fn v2_no_acp_script() -> FakeAgentScript {
    FakeAgentScript::new()
        .wait_for("initialize")
        .respond(json!({
            "protocolVersion": 2,
            "info": { "name": "fake-agent-v2", "version": "1.0.0" },
            "capabilities": { "session": { "mcp": { "stdio": {} } } },
            "authMethods": [],
        }))
        .wait_for("session/new")
        .respond(json!({ "sessionId": "s1", "configOptions": [] }))
}

/// Spawns a host connection in v2 mode.
pub(super) async fn spawn_host_v2(
    script: FakeAgentScript,
    handler: Arc<dyn ee_agent_host::ClientRequestHandler>,
) -> (FakeAgent, TestHost) {
    spawn_host_v2_with_proxy(script, handler, true).await
}

/// Spawns a host connection in v2 mode with an explicit proxy arming flag.
pub(super) async fn spawn_host_v2_with_proxy(
    script: FakeAgentScript,
    handler: Arc<dyn ee_agent_host::ClientRequestHandler>,
    ee_proxy_enabled: bool,
) -> (FakeAgent, TestHost) {
    let (fake, transport) = FakeAgent::spawn(script);
    let (events_tx, events_rx) = mpsc::unbounded_channel();
    let options = AgentConnectionOptions {
        handshake_timeout: TEST_TIMEOUT,
        request_timeout: TEST_TIMEOUT,
        protocol: ee_agent_host::ProtocolPreference::V2,
        ee_proxy_enabled,
        ..Default::default()
    };
    let connection = AgentConnection::connect_with_transport(
        "fake".into(),
        handler,
        events_tx,
        options,
        transport,
    )
    .expect("connect over fake transport");
    (fake, TestHost { connection, events: events_rx })
}

/// A v2-shaped `session/update` notification for `session_id`.
pub(super) fn v2_session_update(session_id: &str, update: Value) -> Value {
    wire::session_update(session_id, update)
}

/// A v2 command-subject permission request (agent-owned execution).
fn v2_command_permission_request(session_id: &str, id: i64, command: &str, cwd: &str) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": "session/request_permission",
        "params": {
            "sessionId": session_id,
            "title": "Run this command?",
            "subject": {
                "type": "command",
                "command": command,
                "cwd": cwd,
            },
            "options": [
                { "optionId": "allow_once", "name": "Allow once", "kind": "allow_once" },
                { "optionId": "reject_once", "name": "Reject", "kind": "reject_once" },
            ],
        },
    })
}

/// A v2-shaped `session/request_permission` request.
fn v2_permission_request(session_id: &str, id: i64) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": "session/request_permission",
        "params": {
            "sessionId": session_id,
            "title": "Run the setup script?",
            "subject": {
                "type": "tool_call",
                "toolCall": {
                    "toolCallId": "call_1",
                    "title": "Execute setup",
                    "kind": "execute",
                    "status": "pending",
                },
            },
            "options": [
                { "optionId": "allow_once", "name": "Allow once", "kind": "allow_once" },
            ],
        },
    })
}

/// v2 handshake: the host sends the v2-shaped initialize (role-agnostic
/// `info`/`capabilities`, no v1 client fields) and stores the agent's
/// session-nested capabilities in the v1-shaped state consumers read.
#[tokio::test]
async fn v2_handshake_with_v2_agent_succeeds() {
    let script = FakeAgentScript::new().wait_for("initialize").respond(json!({
        "protocolVersion": 2,
        "info": { "name": "fake-agent-v2", "version": "1.0.0" },
        "capabilities": {
            "session": {
                "prompt": { "image": {} },
                "mcp": { "stdio": {}, "http": {} },
            },
            "_meta": { "ee": { "mentions": true } },
        },
        "authMethods": [],
    }));
    let (fake, host) = spawn_host_v2(script, Arc::new(DenyAllHandler)).await;

    let connection = &host.connection;
    connection.wait_ready().await.expect("v2 handshake succeeds");

    let initialize = fake.requests_by_method("initialize").pop().expect("initialize sent");
    assert_eq!(initialize["params"]["protocolVersion"], 2);
    assert_eq!(initialize["params"]["info"]["name"], "ee");
    assert!(
        initialize["params"].get("clientCapabilities").is_none(),
        "v1 clientCapabilities must not be sent on v2: {initialize}"
    );
    let capabilities =
        initialize["params"].get("capabilities").expect("v2 client capabilities are sent");
    assert!(
        capabilities.get("fs").is_none() && capabilities.get("terminal").is_none(),
        "v2 removed fs/terminal client capabilities: {capabilities}"
    );

    assert_eq!(connection.negotiated_protocol_version(), Some(ProtocolVersion::V2));
    let capabilities = connection.agent_capabilities().expect("capabilities stored");
    assert!(capabilities.prompt_capabilities.image, "v2 prompt image carried over");
    assert!(capabilities.mcp_capabilities.http, "v2 mcp http carried over");
    assert!(!capabilities.load_session, "v2 never advertises session/load");
    assert_eq!(
        capabilities
            .meta
            .as_ref()
            .and_then(|meta| meta.get("ee"))
            .and_then(|ee| ee.get("mentions")),
        Some(&json!(true)),
        "provider capability _meta survives the v2 handshake"
    );
    // v2 baseline: list/resume/close are always supported when `session` is
    // advertised — no marker probes.
    assert!(connection.supports_session_list());
    assert!(connection.supports_session_resume());
    assert!(connection.supports_session_close());
    assert!(connection.agent_info().is_some_and(|info| info.name == "fake-agent-v2"));

    host.close().await;
    fake.join(TEST_TIMEOUT).await;
}

/// v2 capabilities and auth: the removed client fs/terminal surfaces stay
/// unadvertised, elicitation advertises only the modes the handler
/// implements, and a non-empty agent `authMethods` list maps to the v1-shaped
/// logout capability.
#[tokio::test]
async fn v2_advertises_only_supported_client_capabilities_and_maps_auth_logout() {
    let script = FakeAgentScript::new().wait_for("initialize").respond(json!({
        "protocolVersion": 2,
        "info": { "name": "fake-agent-v2", "version": "1.0.0" },
        "capabilities": { "session": {} },
        "authMethods": [{ "type": "agent", "methodId": "device", "name": "Device auth" }],
    }));
    let handler = Arc::new(RecordingHandler::new(HandlerCapabilities::all()));
    let (fake, host) = spawn_host_v2(script, handler).await;
    host.connection.wait_ready().await.expect("v2 handshake succeeds");

    let initialize = fake.requests_by_method("initialize").pop().expect("initialize sent");
    let capabilities = &initialize["params"]["capabilities"];
    assert_eq!(
        capabilities.get("elicitation"),
        Some(&json!({ "form": {}, "url": {} })),
        "v2 advertises the elicitation modes the handler implements"
    );
    assert!(capabilities.get("fs").is_none());
    assert!(capabilities.get("terminal").is_none());

    assert!(host.connection.supports_logout(), "v2 authMethods imply logout");
    assert!(host.connection.supports_load_session(), "v2 resume covers session loading");
    assert!(host.connection.supports_session_list());
    assert!(host.connection.supports_session_resume());
    assert!(host.connection.supports_session_close());

    host.close().await;
    fake.join(TEST_TIMEOUT).await;
}

/// v2 mode with a v1-answering agent fails the handshake: the SDK pins one
/// wire surface per connection, so a v1 answer cannot be honored in place.
#[tokio::test]
async fn v2_mode_with_v1_agent_fails_closed() {
    let script = FakeAgentScript::new()
        .wait_for("initialize")
        .respond(json!({ "protocolVersion": 1, "agentCapabilities": {} }));
    let (fake, host) = spawn_host_v2(script, Arc::new(DenyAllHandler)).await;

    let error = host.connection.wait_ready().await.unwrap_err();
    let AgentError::Rpc(rpc_error) = &error else {
        panic!("expected a handshake rejection, got {error:?}");
    };
    assert!(
        rpc_error
            .data
            .as_ref()
            .and_then(|data| data.as_str())
            .is_some_and(|data| data.contains("negotiated 1"),),
        "SDK version guard must reject the v1 answer: {rpc_error:?}"
    );

    host.close().await;
    fake.join(TEST_TIMEOUT).await;
}

/// v2 session/new carries the transport `type` discriminator on mcp servers
/// and the response flows back into the v1-shaped host API (no `modes`).
#[tokio::test]
async fn v2_session_new_sends_v2_wire_and_creates_thread() {
    let script = FakeAgentScript::new()
        .wait_for("initialize")
        .respond(json!({
            "protocolVersion": 2,
            "info": { "name": "fake-agent-v2", "version": "1.0.0" },
            "capabilities": { "session": {} },
            "authMethods": [],
        }))
        .wait_for("session/new")
        .respond(json!({ "sessionId": "s1", "configOptions": [] }));
    let (fake, host) = spawn_host_v2(script, Arc::new(DenyAllHandler)).await;
    let connection = host.connection.clone();
    connection.wait_ready().await.expect("handshake succeeds");

    let thread = connection
        .new_session(
            vec![PathBuf::from("/work")],
            vec![ee_agent_protocol::McpServer::Stdio(ee_agent_protocol::McpServerStdio::new(
                "fs",
                "/usr/local/bin/mcp-fs",
            ))],
            Some(ee_agent_protocol::McpServerStdio::new("ee", "/usr/local/bin/ee")),
        )
        .await
        .expect("v2 session/new succeeds");
    assert_eq!(thread.session_id(), &SessionId::new("s1"));

    let new_session = fake.requests_by_method("session/new").pop().expect("session/new sent");
    assert_eq!(new_session["params"]["mcpServers"][0]["type"], "stdio");
    assert_eq!(new_session["params"]["mcpServers"][0]["name"], "fs");
    assert_eq!(new_session["params"]["mcpServers"][0]["command"], "/usr/local/bin/mcp-fs");

    host.close().await;
    fake.join(TEST_TIMEOUT).await;
}

/// v2 prompt lifecycle: the response is an acknowledgment carrying the
/// agent-owned `messageId`; the turn keeps running and only ends when the
/// idle `state_update` with a stop reason arrives.  Streamed chunks reduce
/// into the v1-shaped session state.
#[tokio::test]
async fn v2_prompt_ends_turn_on_idle_state_update() {
    let script = v2_base_script()
        .wait_for("session/prompt")
        .respond(json!({ "messageId": "msg_user-1" }))
        .emit(v2_session_update(
            "s1",
            json!({
                "sessionUpdate": "agent_message_chunk",
                "messageId": "m-1",
                "content": { "type": "text", "text": "hello v2" },
            }),
        ))
        .emit(v2_session_update(
            "s1",
            json!({ "sessionUpdate": "state_update", "state": "idle", "stopReason": "end_turn" }),
        ));
    let (fake, mut host) = spawn_host_v2(script, Arc::new(DenyAllHandler)).await;
    let connection = ready_connection(&fake, &host).await;
    let thread =
        connection.new_session(vec![PathBuf::from("/work")], Vec::new(), None).await.unwrap();

    let prompt_thread = thread.clone();
    let prompt = tokio::spawn(async move {
        prompt_thread.send_prompt(vec![ContentBlock::Text(TextContent::new("hi"))]).await
    });
    await_request_count(&fake, "session/prompt", 1).await;

    let mut saw_chunk = false;
    let turn_completed = loop {
        match next_event(&mut host.events).await {
            AgentEvent::SessionUpdate { session_id, update } => {
                assert_eq!(session_id, SessionId::new("s1"));
                if let ee_agent_protocol::SessionUpdate::AgentMessageChunk(chunk) = *update {
                    assert_eq!(chunk.message_id, Some(MessageId::new("m-1")));
                    saw_chunk = true;
                }
            }
            AgentEvent::TurnCompleted { session_id, stop_reason, .. } => {
                assert_eq!(session_id, SessionId::new("s1"));
                break stop_reason;
            }
            AgentEvent::TurnStarted { .. } | AgentEvent::ThreadCreated { .. } => continue,
            AgentEvent::ConnectionStateChanged { .. } => continue,
            other => panic!("unexpected event: {other:?}"),
        }
    };
    assert!(saw_chunk, "v2 agent chunk must be reduced before the turn ends");
    assert_eq!(turn_completed, StopReason::EndTurn);

    // The prompt future resolves with the same stop reason.
    let response = prompt.await.expect("prompt task").expect("turn completes");
    assert_eq!(response.stop_reason, StopReason::EndTurn);
    // The ack's messageId never reaches the v1-typed response shape; the
    // only post-turn event is the host's own evidence summary.
    match host.events.try_recv() {
        Ok(AgentEvent::TurnEvidenceUpdated { .. }) => {}
        Ok(leftover) => panic!("unexpected leftover event after the turn: {leftover:?}"),
        Err(_) => {}
    }

    host.close().await;
    fake.join(TEST_TIMEOUT).await;
}

/// v2 `tool_call_update` with a programmatic `name` reaches the reduced
/// state: v1 carries `name` on both create and update, so concrete names map
/// directly (the v2 `name: null` clear is lossy in v1, which treats `None` as
/// omission).
#[tokio::test]
async fn v2_tool_call_name_surfaces_in_snapshot() {
    let script = v2_base_script()
        .wait_for("session/prompt")
        .respond(json!({ "messageId": "msg_user-1" }))
        .emit(v2_session_update(
            "s1",
            json!({
                "sessionUpdate": "tool_call_update",
                "toolCallId": "call_1",
                "title": "Run tests",
                "name": "test_runner",
                "kind": "execute",
                "status": "in_progress",
            }),
        ))
        .emit(v2_session_update(
            "s1",
            json!({ "sessionUpdate": "state_update", "state": "idle", "stopReason": "end_turn" }),
        ));
    let (fake, host) = spawn_host_v2(script, Arc::new(DenyAllHandler)).await;
    let connection = ready_connection(&fake, &host).await;
    let thread =
        connection.new_session(vec![PathBuf::from("/work")], Vec::new(), None).await.unwrap();

    let response = thread
        .send_prompt(vec![ContentBlock::Text(TextContent::new("hi"))])
        .await
        .expect("turn completes");
    assert_eq!(response.stop_reason, StopReason::EndTurn);

    let tool_call = &thread.snapshot().tool_calls["call_1"];
    assert_eq!(tool_call.name.as_deref(), Some("test_runner"));
    assert_eq!(tool_call.title, "Run tests");
    assert_eq!(tool_call.status, ee_agent_protocol::ToolCallStatus::InProgress);

    host.close().await;
    fake.join(TEST_TIMEOUT).await;
}

/// Host-initiated cancellation stays local on v2: `session/cancel` is sent
/// and the prompt resolves with `AgentError::Cancelled` without waiting for an
/// idle update (the agent may never answer).
#[tokio::test]
async fn v2_cancel_resolves_locally_without_idle_update() {
    let script = v2_base_script()
        .wait_for("session/prompt")
        .respond(json!({ "messageId": "msg_user-1" }))
        .wait_for("session/cancel");
    let (fake, mut host) = spawn_host_v2(script, Arc::new(DenyAllHandler)).await;
    let connection = ready_connection(&fake, &host).await;
    let thread =
        connection.new_session(vec![PathBuf::from("/work")], Vec::new(), None).await.unwrap();

    let prompt_thread = thread.clone();
    let prompt = tokio::spawn(async move {
        prompt_thread.send_prompt(vec![ContentBlock::Text(TextContent::new("hi"))]).await
    });
    await_request_count(&fake, "session/prompt", 1).await;

    thread.cancel().await.expect("cancel succeeds");
    let error = prompt.await.expect("prompt task").unwrap_err();
    assert!(matches!(error, AgentError::Cancelled));
    assert!(fake.log_contains("\"method\":\"session/cancel\""));

    // The only events that follow are the host's own lifecycle events (the
    // v1-shaped TurnCancelled plus setup events still queued); no agent
    // session update or second completion may surface.
    let drain = tokio::time::timeout(Duration::from_millis(200), async {
        let mut saw_turn_cancelled = false;
        loop {
            match tokio::time::timeout(Duration::from_millis(50), host.events.recv()).await {
                Ok(Some(AgentEvent::TurnCancelled { .. })) => saw_turn_cancelled = true,
                Ok(Some(AgentEvent::TurnStarted { .. }))
                | Ok(Some(AgentEvent::ThreadCreated { .. }))
                | Ok(Some(AgentEvent::ConnectionStateChanged { .. }))
                | Ok(Some(AgentEvent::TurnEvidenceUpdated { .. })) => {}
                Ok(Some(AgentEvent::TurnCompleted { .. }))
                | Ok(Some(AgentEvent::TurnFailed { .. }))
                | Ok(Some(AgentEvent::SessionUpdate { .. })) => {
                    panic!("agent update surfaced after local cancel")
                }
                Ok(Some(other)) => panic!("unexpected event after local cancel: {other:?}"),
                Ok(None) => break,
                Err(_) => break,
            }
        }
        saw_turn_cancelled
    })
    .await
    .expect("event drain finishes");
    assert!(drain, "host must surface TurnCancelled after a local cancel");

    host.close().await;
    fake.join(TEST_TIMEOUT).await;
}

/// An agent-led cancellation on v2 resolves the turn as a completed prompt
/// whose `stop_reason` is `cancelled` (the v2 idle update, not a local error),
/// and no `session/cancel` is sent by the host.
#[tokio::test]
async fn v2_idle_cancelled_resolves_turn_with_cancelled_stop_reason() {
    let script = v2_base_script()
        .wait_for("session/prompt")
        .respond(json!({ "messageId": "msg_user-1" }))
        .emit(v2_session_update(
            "s1",
            json!({ "sessionUpdate": "state_update", "state": "idle", "stopReason": "cancelled" }),
        ));
    let (fake, mut host) = spawn_host_v2(script, Arc::new(DenyAllHandler)).await;
    let connection = ready_connection(&fake, &host).await;
    let thread =
        connection.new_session(vec![PathBuf::from("/work")], Vec::new(), None).await.unwrap();

    let prompt_thread = thread.clone();
    let prompt = tokio::spawn(async move {
        prompt_thread.send_prompt(vec![ContentBlock::Text(TextContent::new("hi"))]).await
    });
    await_request_count(&fake, "session/prompt", 1).await;

    let response = prompt.await.expect("prompt task").expect("idle-cancelled completes the turn");
    assert_eq!(response.stop_reason, StopReason::Cancelled);
    let turn_completed = loop {
        match next_event(&mut host.events).await {
            AgentEvent::TurnCompleted { session_id, stop_reason, .. } => {
                assert_eq!(session_id, SessionId::new("s1"));
                break stop_reason;
            }
            AgentEvent::TurnStarted { .. }
            | AgentEvent::ThreadCreated { .. }
            | AgentEvent::ConnectionStateChanged { .. } => continue,
            other => panic!("unexpected event: {other:?}"),
        }
    };
    assert_eq!(turn_completed, StopReason::Cancelled);
    assert!(!fake.log_contains("\"method\":\"session/cancel\""));

    host.close().await;
    fake.join(TEST_TIMEOUT).await;
}

/// A v2 agent with no mode surface must not receive the removed
/// `session/set_mode`; the agent default is authoritative.
#[tokio::test]
async fn v2_ensure_mode_skips_when_no_mode_surface_is_advertised() {
    let script = FakeAgentScript::new()
        .wait_for("initialize")
        .respond(json!({
            "protocolVersion": 2,
            "info": { "name": "fake-agent-v2", "version": "1.0.0" },
            "capabilities": { "session": {} },
            "authMethods": [],
        }))
        .wait_for("session/new")
        .respond(json!({ "sessionId": "s1", "configOptions": [] }));
    let (fake, host) = spawn_host_v2(script, Arc::new(DenyAllHandler)).await;
    let connection = ready_connection(&fake, &host).await;
    let thread = connection
        .new_session(
            vec![PathBuf::from("/work")],
            Vec::new(),
            Some(ee_agent_protocol::McpServerStdio::new("ee", "/usr/local/bin/ee")),
        )
        .await
        .expect("v2 session/new succeeds");

    thread
        .ensure_mode(SessionModeId::new("ask"))
        .await
        .expect("mode-less v2 session skips set_mode");
    assert!(fake.requests_by_method("session/set_mode").is_empty());
    assert!(fake.requests_by_method("session/set_config_option").is_empty());

    host.close().await;
    fake.join(TEST_TIMEOUT).await;
}

/// v2 keeps `session/set_config_option`; the request goes out with the v2
/// typed value (`type: "id"`) and the response returns to the host API.
#[tokio::test]
async fn v2_set_config_option_sends_config_id_and_value_on_v2_wire() {
    let script = FakeAgentScript::new()
        .wait_for("initialize")
        .respond(json!({
            "protocolVersion": 2,
            "info": { "name": "fake-agent-v2", "version": "1.0.0" },
            "capabilities": { "session": {} },
            "authMethods": [],
        }))
        .wait_for("session/new")
        .respond(json!({
            "sessionId": "s1",
            "configOptions": [
                {
                    "configId": "model",
                    "name": "Model",
                    "category": "mode",
                    "type": "select",
                    "options": [
                        { "value": "fast", "name": "Fast" },
                        { "value": "slow", "name": "Slow" },
                    ],
                    "currentValue": "fast",
                },
            ],
        }))
        .wait_for("session/set_config_option")
        .respond(json!({
            "configOptions": [
                {
                    "configId": "model",
                    "name": "Model",
                    "category": "mode",
                    "type": "select",
                    "options": [
                        { "value": "fast", "name": "Fast" },
                        { "value": "slow", "name": "Slow" },
                    ],
                    "currentValue": "slow",
                },
            ],
        }));
    let (fake, host) = spawn_host_v2(script, Arc::new(DenyAllHandler)).await;
    let connection = ready_connection(&fake, &host).await;
    let thread = connection
        .new_session(
            vec![PathBuf::from("/work")],
            Vec::new(),
            Some(ee_agent_protocol::McpServerStdio::new("ee", "/usr/local/bin/ee")),
        )
        .await
        .unwrap();
    let options = thread.config_options();
    assert_eq!(options.len(), 1, "v2 configOptions must reach the v1 state");
    assert_eq!(options[0].id, ee_agent_protocol::SessionConfigId::new("model"));
    assert_eq!(
        options[0].category,
        Some(ee_agent_protocol::SessionConfigOptionCategory::Mode),
        "mode-like state renders from configOptions on v2"
    );

    thread
        .set_config_option(
            ee_agent_protocol::SessionConfigId::new("model"),
            ee_agent_protocol::SessionConfigOptionValue::value_id(
                ee_agent_protocol::SessionConfigValueId::new("slow"),
            ),
        )
        .await
        .expect("set_config_option succeeds on v2");

    let request = fake.requests_by_method("session/set_config_option").pop().expect("request sent");
    assert_eq!(request["params"]["configId"], "model");
    assert_eq!(request["params"]["type"], "id");
    assert_eq!(request["params"]["value"], "slow");
    let ee_agent_protocol::SessionConfigKind::Select(select) = &thread.config_options()[0].kind
    else {
        panic!("model stays a select option");
    };
    assert_eq!(
        select.current_value.0.as_ref(),
        "slow",
        "v2 response config options must convert back to the v1 state"
    );

    host.close().await;
    fake.join(TEST_TIMEOUT).await;
}

/// v2 `load_session` maps to `session/resume` with `replayFrom: start` and
/// preserves the requested MCP servers.
#[tokio::test]
async fn v2_load_session_maps_to_resume_from_start() {
    let script = FakeAgentScript::new()
        .wait_for("initialize")
        .respond(json!({
            "protocolVersion": 2,
            "info": { "name": "fake-agent-v2", "version": "1.0.0" },
            "capabilities": { "session": {} },
            "authMethods": [],
        }))
        .wait_for("session/resume")
        .respond(json!({ "configOptions": [] }));
    let (fake, host) = spawn_host_v2(script, Arc::new(DenyAllHandler)).await;
    let connection = ready_connection(&fake, &host).await;

    let thread = connection
        .load_session(
            SessionId::new("s1"),
            PathBuf::from("/work"),
            Vec::new(),
            vec![ee_agent_protocol::McpServer::Stdio(ee_agent_protocol::McpServerStdio::new(
                "fs",
                "/usr/local/bin/mcp-fs",
            ))],
            Some(
                ee_agent_protocol::McpServerStdio::new("ee", "/usr/bin/ee")
                    .args(vec!["--mcp-proxy".into()]),
            ),
        )
        .await
        .expect("v2 load maps to resume");
    assert_eq!(thread.session_id(), &SessionId::new("s1"));

    let request = fake.requests_by_method("session/resume").pop().expect("resume sent");
    assert_eq!(request["params"]["replayFrom"]["type"], "start");
    assert_eq!(request["params"]["mcpServers"][0]["type"], "stdio");
    assert_eq!(request["params"]["mcpServers"][0]["name"], "fs");
    assert!(fake.requests_by_method("session/load").is_empty());

    host.close().await;
    fake.join(TEST_TIMEOUT).await;
}

/// v2 list/delete/lifecycle requests use the v2 typed wire shapes and map
/// back into the v1 host API.
#[tokio::test]
async fn v2_session_list_and_delete_use_v2_wire() {
    let script = FakeAgentScript::new()
        .wait_for("initialize")
        .respond(json!({
            "protocolVersion": 2,
            "info": { "name": "fake-agent-v2", "version": "1.0.0" },
            "capabilities": { "session": { "delete": {} } },
            "authMethods": [],
        }))
        .wait_for("session/list")
        .respond(json!({
            "sessions": [{
                "sessionId": "s1",
                "cwd": "/work",
                "title": "Session one",
                "updatedAt": "2026-01-01T00:00:00Z",
            }],
            "nextCursor": "page-2",
        }))
        .wait_for("session/delete")
        .respond(json!({}))
        .wait_for("session/close")
        .respond(json!({}));
    let (fake, host) = spawn_host_v2(script, Arc::new(DenyAllHandler)).await;
    let connection = ready_connection(&fake, &host).await;

    let listed = connection
        .list_sessions(Some(PathBuf::from("/work")), Some(String::from("page-1")))
        .await
        .expect("v2 list succeeds");
    assert_eq!(listed.sessions.len(), 1);
    assert_eq!(listed.sessions[0].session_id, SessionId::new("s1"));
    assert_eq!(listed.sessions[0].title.as_deref(), Some("Session one"));
    assert_eq!(listed.next_cursor.as_deref(), Some("page-2"));
    let list_request = fake.requests_by_method("session/list").pop().expect("list sent");
    assert_eq!(list_request["params"]["cwd"], "/work");
    assert_eq!(list_request["params"]["cursor"], "page-1");

    connection.delete_session(SessionId::new("s1")).await.expect("v2 delete succeeds");
    let delete_request = fake.requests_by_method("session/delete").pop().expect("delete sent");
    assert_eq!(delete_request["params"]["sessionId"], "s1");

    connection.close_session(SessionId::new("s1")).await.expect("v2 close succeeds");
    let close_request = fake.requests_by_method("session/close").pop().expect("close sent");
    assert_eq!(close_request["params"]["sessionId"], "s1");

    host.close().await;
    fake.join(TEST_TIMEOUT).await;
}

/// v2 `session/fork` carries the parent id, roots, and MCP entries on the v2
/// wire and registers the returned child session as a thread.
#[tokio::test]
async fn v2_session_fork_uses_v2_wire_and_registers_child_thread() {
    let script = FakeAgentScript::new()
        .wait_for("initialize")
        .respond(json!({
            "protocolVersion": 2,
            "info": { "name": "fake-agent-v2", "version": "1.0.0" },
            "capabilities": { "session": { "fork": {} } },
            "authMethods": [],
        }))
        .wait_for("session/new")
        .respond(json!({ "sessionId": "s1", "configOptions": [] }))
        .wait_for("session/fork")
        .respond(json!({ "sessionId": "s2", "configOptions": [] }));
    let (fake, host) = spawn_host_v2(script, Arc::new(DenyAllHandler)).await;
    let connection = ready_connection(&fake, &host).await;
    let fallback = ee_agent_protocol::McpServerStdio::new("ee", "/usr/local/bin/ee");
    connection
        .new_session(vec![PathBuf::from("/work")], Vec::new(), Some(fallback.clone()))
        .await
        .expect("parent session starts");

    assert!(connection.supports_session_fork(), "v2 session.fork marker maps to v1 state");
    let child = connection
        .fork_session(
            SessionId::new("s1"),
            vec![PathBuf::from("/work")],
            Vec::new(),
            Some(fallback),
        )
        .await
        .expect("v2 fork succeeds");
    assert_eq!(child.session_id(), &SessionId::new("s2"));

    let fork_request = fake.requests_by_method("session/fork").pop().expect("fork sent");
    assert_eq!(fork_request["params"]["sessionId"], "s1");
    assert_eq!(fork_request["params"]["cwd"], "/work");
    assert_eq!(
        fork_request["params"]["mcpServers"][0]["name"], "ee",
        "the stdio fallback is forwarded with the v2 transport discriminator"
    );

    host.close().await;
    fake.join(TEST_TIMEOUT).await;
}

/// v2 authentication uses `auth/login` and `auth/logout`, not the v1
/// `authenticate`/`logout` methods.
#[tokio::test]
async fn v2_auth_uses_login_and_logout_methods() {
    let script = FakeAgentScript::new()
        .wait_for("initialize")
        .respond(json!({
            "protocolVersion": 2,
            "info": { "name": "fake-agent-v2", "version": "1.0.0" },
            "capabilities": { "session": {} },
            "authMethods": [{ "type": "agent", "methodId": "device", "name": "Device" }],
        }))
        .wait_for("auth/login")
        .respond(json!({}))
        .wait_for("auth/logout")
        .respond(json!({}));
    let (fake, host) = spawn_host_v2(script, Arc::new(DenyAllHandler)).await;
    let connection = ready_connection(&fake, &host).await;

    connection
        .authenticate(ee_agent_protocol::AuthMethodId::new("device"))
        .await
        .expect("v2 login succeeds");
    assert_eq!(fake.requests_by_method("auth/login")[0]["params"]["methodId"], "device");
    assert!(fake.requests_by_method("authenticate").is_empty());

    connection.logout().await.expect("v2 logout succeeds");
    assert!(fake.requests_by_method("authenticate").is_empty());
    assert_eq!(fake.requests_by_method("auth/logout").len(), 1);

    host.close().await;
    fake.join(TEST_TIMEOUT).await;
}

/// v2 removed the v1 `session/set_mode` surface; the thread fails closed.
/// (`session/load` is mapped to `session/resume`, so resume support is
/// present and covered above.)
#[tokio::test]
async fn v2_set_mode_fails_closed_while_resume_capability_is_present() {
    let script = v2_base_script();
    let (fake, host) = spawn_host_v2(script, Arc::new(DenyAllHandler)).await;
    let connection = ready_connection(&fake, &host).await;
    let thread =
        connection.new_session(vec![PathBuf::from("/work")], Vec::new(), None).await.unwrap();

    assert!(connection.supports_load_session(), "v2 session/resume is the load-session equivalent");

    // session/set_mode is removed in v2; the thread falls back to the error.
    let error = thread.set_mode(SessionModeId::new("ask")).await.expect_err("set_mode must fail");
    assert!(matches!(error, AgentError::CapabilityUnsupported { .. }));

    host.close().await;
    fake.join(TEST_TIMEOUT).await;
}

/// v2 `session/request_permission` flows through the same broker: the
/// tool-call subject is translated to the v1-shaped broker state and the
/// selected outcome returns on the v2 wire.
#[tokio::test]
async fn v2_permission_request_flows_through_broker() {
    let script = v2_base_script()
        .wait_for("session/prompt")
        .emit(v2_permission_request("s1", 42))
        .wait_for_response(42)
        .respond(json!({ "messageId": "msg_user-1" }))
        .emit(v2_session_update(
            "s1",
            json!({ "sessionUpdate": "state_update", "state": "idle", "stopReason": "end_turn" }),
        ));
    let (fake, mut host) = spawn_host_v2(script, Arc::new(DenyAllHandler)).await;
    let connection = ready_connection(&fake, &host).await;
    let thread =
        connection.new_session(vec![PathBuf::from("/work")], Vec::new(), None).await.unwrap();

    let prompt_thread = thread.clone();
    let prompt = tokio::spawn(async move {
        prompt_thread.send_prompt(vec![ContentBlock::Text(TextContent::new("hi"))]).await
    });

    let request_id = loop {
        match next_event(&mut host.events).await {
            AgentEvent::PermissionRequested { session_id, request } => {
                assert_eq!(session_id, SessionId::new("s1"));
                assert_eq!(request.tool_call.fields.title.as_deref(), Some("Execute setup"));
                assert_eq!(request.tool_call.tool_call_id, ToolCallId::new("call_1"));
                assert_eq!(request.options.len(), 1);
                break request.request_id;
            }
            _ => continue,
        }
    };
    let outcome = RequestPermissionOutcome::Selected(SelectedPermissionOutcome::new("allow_once"));
    assert!(thread.respond_permission(request_id, outcome.clone()));

    let response = prompt.await.expect("prompt task").expect("turn completes");
    assert_eq!(response.stop_reason, StopReason::EndTurn);
    assert!(fake.log_contains("\"outcome\":\"selected\""));

    host.close().await;
    fake.join(TEST_TIMEOUT).await;
}

/// A v2 command subject keeps the raw command and cwd on the permission
/// event, so the editor can classify it against workspace trust.
#[tokio::test]
async fn v2_command_permission_carries_typed_command() {
    let script = v2_base_script()
        .wait_for("session/prompt")
        .emit(v2_command_permission_request("s1", 44, "mk lf", "/work"))
        .wait_for_response(44)
        .respond(json!({ "messageId": "msg_user-1" }))
        .emit(v2_session_update(
            "s1",
            json!({ "sessionUpdate": "state_update", "state": "idle", "stopReason": "end_turn" }),
        ));
    let (fake, mut host) = spawn_host_v2(script, Arc::new(DenyAllHandler)).await;
    let connection = ready_connection(&fake, &host).await;
    let thread =
        connection.new_session(vec![PathBuf::from("/work")], Vec::new(), None).await.unwrap();

    let prompt_thread = thread.clone();
    let prompt = tokio::spawn(async move {
        prompt_thread.send_prompt(vec![ContentBlock::Text(TextContent::new("hi"))]).await
    });

    let request_id = loop {
        match next_event(&mut host.events).await {
            AgentEvent::PermissionRequested { request, .. } => {
                assert_eq!(
                    request.command,
                    Some(ee_agent_host::events::PermissionCommand {
                        command: String::from("mk lf"),
                        cwd: PathBuf::from("/work"),
                    })
                );
                break request.request_id;
            }
            _ => continue,
        }
    };
    let outcome = RequestPermissionOutcome::Selected(SelectedPermissionOutcome::new("allow_once"));
    assert!(thread.respond_permission(request_id, outcome));

    let response = prompt.await.expect("prompt task").expect("turn completes");
    assert_eq!(response.stop_reason, StopReason::EndTurn);

    host.close().await;
    fake.join(TEST_TIMEOUT).await;
}
