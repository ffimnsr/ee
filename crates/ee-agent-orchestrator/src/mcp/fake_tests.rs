use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Mutex as StdMutex;
use std::time::Duration;

use ee_agent_acp_server::server::OutboundEvent;
use ee_agent_protocol::{Error as RpcError, RawJsonRpcMessage, RawJsonRpcParams, Response};
use ee_mcp::fake::{FakeMcpScript, FakeMcpServer, FakeMcpTransport, FakeMcpTransportFactory};
use serde_json::{Value, json};
use tokio::sync::{mpsc, oneshot, watch};

use super::*;
use crate::destructive_policy::SideEffectSubclass;
use crate::tools::SideEffectClass;

fn discover_result() -> Value {
    json!({
        "resultType": "complete",
        "supportedVersions": ["2026-07-28"],
        "capabilities": { "tools": {} },
        "ttlMs": 0,
        "cacheScope": "private",
    })
}

fn tools_result(tools: Value) -> Value {
    json!({
        "tools": tools,
        "resultType": "complete",
        "ttlMs": 0,
        "cacheScope": "private",
    })
}

fn tool(name: &str) -> Value {
    json!({ "name": name, "description": format!("{name} tool"), "inputSchema": { "type": "object", "properties": {} } })
}

/// A scripted fake of the host's ACP MCP side (`mcp/connect`,
/// `mcp/message`, `mcp/disconnect`), answering inner MCP requests from a
/// canned map.  Unanswered methods simulate a hanging host.
struct ScriptedAcpHost {
    bridge: ClientBridge,
    rx: mpsc::UnboundedReceiver<OutboundEvent>,
    inner_results: HashMap<String, Value>,
    call_results: HashMap<String, Value>,
    call_delays: HashMap<String, Duration>,
    fail_connect: bool,
    hang_methods: HashSet<String>,
    log: Arc<StdMutex<Vec<String>>>,
}

impl ScriptedAcpHost {
    fn new(bridge: ClientBridge, rx: mpsc::UnboundedReceiver<OutboundEvent>) -> Self {
        Self {
            bridge,
            rx,
            inner_results: HashMap::new(),
            call_results: HashMap::new(),
            call_delays: HashMap::new(),
            fail_connect: false,
            hang_methods: HashSet::new(),
            log: Arc::new(StdMutex::new(Vec::new())),
        }
    }

    fn answer(&mut self, method: &str, result: Value) {
        self.inner_results.insert(method.to_string(), result);
    }

    fn answer_call(&mut self, tool_name: &str, result: Value) {
        self.call_results.insert(tool_name.to_string(), result);
    }

    fn delay_call(&mut self, tool_name: &str, delay: Duration) {
        self.call_delays.insert(tool_name.to_string(), delay);
    }

    fn frame_delay(&self, frame: &OutboundEvent) -> Option<Duration> {
        let OutboundEvent::ClientRequest { frame } = frame else {
            return None;
        };
        let RawJsonRpcMessage::Request(request) = frame else {
            return None;
        };
        if request.method.to_string() != "mcp/message" {
            return None;
        }
        let params = match &request.params {
            None => Value::Null,
            Some(RawJsonRpcParams::Object(map)) => Value::Object(map.clone()),
            Some(RawJsonRpcParams::Array(array)) => Value::Array(array.clone()),
        };
        let tool_name = params.pointer("/params/name").and_then(Value::as_str)?;
        self.call_delays.get(tool_name).copied()
    }

    /// Marks an outer method as never-answered (hanging host).
    fn hang(&mut self, method: &str) {
        self.hang_methods.insert(method.to_string());
    }

    fn handle(&mut self, frame: OutboundEvent) {
        let OutboundEvent::ClientRequest { frame } = frame else {
            return;
        };
        match frame {
            RawJsonRpcMessage::Request(request) => {
                let params = match request.params {
                    None => Value::Null,
                    Some(RawJsonRpcParams::Object(map)) => Value::Object(map),
                    Some(RawJsonRpcParams::Array(array)) => Value::Array(array),
                };
                let method = request.method.to_string();
                let outcome = self.response_for(&method, &params);
                self.log.lock().expect("log poisoned").push(format!("{method}: {params}"));
                match outcome {
                    Some(Ok(result)) => {
                        self.bridge.handle_response(Response::Result { id: request.id, result });
                    }
                    Some(Err((code, message))) => {
                        self.bridge.handle_response(Response::Error {
                            id: request.id,
                            error: RpcError::new(code, message),
                        });
                    }
                    None => {
                        // Unanswered: the host hangs on this request.
                        self.log.lock().expect("log poisoned").push("unanswered".into());
                    }
                }
            }
            RawJsonRpcMessage::Notification(notification) => {
                self.log
                    .lock()
                    .expect("log poisoned")
                    .push(format!("notification: {}", notification.method));
            }
            RawJsonRpcMessage::Response(_) => {}
        }
    }

    fn response_for(&self, method: &str, params: &Value) -> Option<Result<Value, (i32, String)>> {
        let inner_method =
            params.get("method").and_then(Value::as_str).unwrap_or_default().to_string();
        let hang_key = if method == "mcp/message" && !inner_method.is_empty() {
            inner_method.as_str()
        } else {
            method
        };
        if self.hang_methods.contains(hang_key) {
            return None;
        }
        match method {
            "mcp/connect" => {
                if self.fail_connect {
                    Some(Err((-32602, "unknown MCP server id".to_string())))
                } else {
                    Some(Ok(json!({ "connectionId": "conn-1" })))
                }
            }
            "mcp/disconnect" => Some(Ok(json!({}))),
            "mcp/message" => {
                let inner_method = params.get("method").and_then(Value::as_str).unwrap_or_default();
                if inner_method == "tools/call" {
                    let tool_name =
                        params.pointer("/params/name").and_then(Value::as_str).unwrap_or_default();
                    return self.call_results.get(tool_name).cloned().map(Ok);
                }
                self.inner_results.get(inner_method).cloned().map(Ok)
            }
            _ => Some(Ok(json!({}))),
        }
    }

    /// Serves frames until `stop` fires or the outbound channel closes.
    async fn run(&mut self, mut stop: oneshot::Receiver<()>) {
        loop {
            tokio::select! {
                _ = &mut stop => break,
                frame = self.rx.recv() => {
                    let Some(frame) = frame else { break };
                    if let Some(delay) = self.frame_delay(&frame) {
                        tokio::time::sleep(delay).await;
                    }
                    self.handle(frame);
                }
            }
        }
    }
}

/// Fake stdio server factory whose handle is retrievable after connect.
#[derive(Clone)]
struct ScriptedFake {
    script: FakeMcpScript,
    handle: Arc<StdMutex<Option<FakeMcpServer>>>,
}

impl ScriptedFake {
    fn new(script: FakeMcpScript) -> Self {
        Self { script, handle: Arc::new(StdMutex::new(None)) }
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

fn ee_entries() -> (Vec<McpServerDescriptor>, watch::Receiver<bool>) {
    let (_cancel_tx, cancel) = watch::channel(false);
    (
        vec![
            McpServerDescriptor::from_wire(ee_agent_protocol::ee_proxy_acp_entry(
                McpServerAcpId::new("ee-mcp-proxy:test"),
            ))
            .expect("descriptor"),
        ],
        cancel,
    )
}

fn acp_host(answers: &[(&str, Value)], calls: &[(&str, Value)]) -> (ScriptedAcpHost, ClientBridge) {
    let (outbound_tx, outbound_rx) = mpsc::unbounded_channel();
    let bridge = ClientBridge::new_for_test(Duration::from_secs(60), outbound_tx);
    let mut host = ScriptedAcpHost::new(bridge.clone(), outbound_rx);
    for (method, result) in answers {
        host.answer(method, result.clone());
    }
    for (name, result) in calls {
        host.answer_call(name, result.clone());
    }
    (host, bridge)
}

/// Standard ee-proxy ACP host: connect + discover + a tools/list.
fn standard_acp_host(tools: Value) -> (ScriptedAcpHost, ClientBridge) {
    acp_host(&[("server/discover", discover_result()), ("tools/list", tools_result(tools))], &[])
}

async fn spawn_host(host: ScriptedAcpHost) -> (tokio::task::JoinHandle<()>, oneshot::Sender<()>) {
    let (stop_tx, stop_rx) = oneshot::channel();
    let task = tokio::spawn(async move {
        let mut host = host;
        host.run(stop_rx).await;
    });
    (task, stop_tx)
}

async fn stop_host(
    task: tokio::task::JoinHandle<()>,
    stop: oneshot::Sender<()>,
    host_log: Arc<StdMutex<Vec<String>>>,
) -> Vec<String> {
    let _ = stop.send(());
    task.await.expect("host joins");
    host_log.lock().expect("log poisoned").clone()
}

#[tokio::test]
async fn lists_and_reads_mcp_resources() {
    let (descriptors, cancel) = ee_entries();
    let (host, bridge) = acp_host(
        &[
            ("server/discover", discover_result()),
            ("tools/list", tools_result(json!([]))),
            (
                "resources/list",
                json!({
                    "resources": [{ "uri": "file:///a", "name": "A" }],
                    "resultType": "complete",
                    "ttlMs": 0,
                    "cacheScope": "private",
                }),
            ),
            (
                "resources/templates/list",
                json!({
                    "resourceTemplates": [],
                    "resultType": "complete",
                    "ttlMs": 0,
                    "cacheScope": "private",
                }),
            ),
            (
                "resources/read",
                json!({
                    "contents": [{ "uri": "file:///a", "text": "hello" }],
                    "resultType": "complete",
                    "ttlMs": 0,
                    "cacheScope": "private",
                }),
            ),
        ],
        &[],
    );
    let log = host.log.clone();
    let (host_task, stop) = spawn_host(host).await;
    let manager = McpSessionManager::new(descriptors, bridge, cancel, McpToolPolicy::default());
    let diagnostics = manager.discover_all().await;
    assert!(diagnostics.is_empty(), "{diagnostics:?}");

    let listed = manager.list_mcp_resources(None).await.expect("resources list");
    assert_eq!(listed["resources"][0]["uri"], "file:///a", "{listed}");
    let server = listed["resources"][0]["server"].as_str().expect("server name").to_string();
    let read = manager.read_mcp_resource(&server, "file:///a").await.expect("resource read");
    assert!(read.to_string().contains("hello"), "{read}");

    manager.shutdown().await;
    let _ = stop_host(host_task, stop, log).await;
}

#[tokio::test]
async fn lists_and_gets_mcp_prompts_with_arguments() {
    let (descriptors, cancel) = ee_entries();
    let (host, bridge) = acp_host(
        &[
            ("server/discover", discover_result()),
            ("tools/list", tools_result(json!([]))),
            (
                "prompts/list",
                json!({
                    "prompts": [{
                        "name": "greet",
                        "description": "greeting prompt",
                        "arguments": [{ "name": "who", "required": true }],
                    }],
                    "resultType": "complete",
                    "ttlMs": 0,
                    "cacheScope": "private",
                }),
            ),
            (
                "prompts/get",
                json!({
                    "description": "greeting prompt",
                    "messages": [{
                        "role": "user",
                        "content": { "type": "text", "text": "hello ada" },
                    }],
                    "resultType": "complete",
                    "ttlMs": 0,
                    "cacheScope": "private",
                }),
            ),
        ],
        &[],
    );
    let log = host.log.clone();
    let (host_task, stop) = spawn_host(host).await;
    let manager = McpSessionManager::new(descriptors, bridge, cancel, McpToolPolicy::default());
    let diagnostics = manager.discover_all().await;
    assert!(diagnostics.is_empty(), "{diagnostics:?}");

    let listed = manager.list_mcp_prompts(None).await.expect("prompts list");
    assert_eq!(listed["prompts"][0]["name"], "greet", "{listed}");
    let server = listed["prompts"][0]["server"].as_str().expect("server name").to_string();
    let fetched = manager
        .get_mcp_prompt(&server, "greet", Some(json!({ "who": "ada" })))
        .await
        .expect("prompt get");
    assert!(fetched.to_string().contains("hello ada"), "{fetched}");

    manager.shutdown().await;
    let log = stop_host(host_task, stop, log).await;
    assert!(
        log.iter().any(|line| line.contains("prompts/get") && line.contains("\"who\":\"ada\"")),
        "prompt arguments must reach the server: {log:?}"
    );
}

#[tokio::test]
async fn acp_host_discover_list_and_call_round_trip() {
    let (descriptors, cancel) = ee_entries();
    let (mut host, bridge) = standard_acp_host(json!([tool("ee_workspace_roots")]));
    host.answer_call(
        "ee_workspace_roots",
        json!({ "resultType": "complete", "content": [ { "type": "text", "text": "/work" } ], "structuredContent": { "roots": ["/work"] } }),
    );
    let log = host.log.clone();
    let (host_task, stop) = spawn_host(host).await;
    let manager = McpSessionManager::new(descriptors, bridge, cancel, McpToolPolicy::default());

    let diagnostics = manager.discover_all().await;
    assert!(diagnostics.is_empty(), "{diagnostics:?}");
    let definitions = manager.tool_definitions();
    assert_eq!(definitions.len(), 1);
    assert_eq!(definitions[0].name, "ee_workspace_roots");
    assert_eq!(definitions[0].side_effect_class, SideEffectClass::Read);
    assert!(!definitions[0].name.contains('.'));

    let result = manager.call_tool("ee_workspace_roots", json!({})).await;
    assert!(result.success, "{result:?}");
    assert_eq!(result.text_output, "/work");
    assert_eq!(result.structured_output, Some(json!({ "roots": ["/work"] })));

    manager.shutdown().await;
    let log = stop_host(host_task, stop, log).await;
    assert!(
        log.iter().any(|line| line.starts_with("mcp/disconnect:")),
        "shutdown must disconnect: {log:?}"
    );
    assert!(
        log.iter().any(|line| line.contains("tools/call") && line.contains("ee_workspace_roots")),
        "{log:?}"
    );
}

#[tokio::test]
async fn stdio_fake_discover_list_and_call_round_trip() {
    let script = FakeMcpScript::new()
        .discover_2026_07_28(json!({ "tools": {} }))
        .respond("tools/list", tools_result(json!([tool("ee_workspace_roots")])))
        .respond(
            "tools/call",
            json!({ "resultType": "complete", "content": [ { "type": "text", "text": "/work" } ] }),
        );
    let fake = ScriptedFake::new(script);
    let descriptor = McpServerDescriptor::from_wire(ee_agent_protocol::McpServer::Stdio(
        McpServerStdio::new("ee", PathBuf::from("/usr/bin/ee")).args(vec!["--mcp-proxy".into()]),
    ))
    .expect("descriptor");
    let (_cancel_tx, cancel) = watch::channel(false);
    let (outbound_tx, _outbound_rx) = mpsc::unbounded_channel();
    let bridge = ClientBridge::new_for_test(Duration::from_secs(60), outbound_tx);
    let manager =
        McpSessionManager::new(vec![descriptor], bridge, cancel, McpToolPolicy::default());
    manager.install_fake_stdio("ee", Arc::new(fake.clone())).await;

    let diagnostics = manager.discover_all().await;
    assert!(diagnostics.is_empty(), "{diagnostics:?}");
    assert_eq!(manager.tool_definitions().len(), 1);

    let result = manager.call_tool("ee_workspace_roots", json!({})).await;
    assert!(result.success, "{result:?}");
    assert_eq!(result.text_output, "/work");
    assert!(fake.server().log_contains("tools/call"));

    manager.shutdown().await;
    fake.server().join(Duration::from_secs(5)).await;
}

#[tokio::test]
async fn discover_all_reuses_live_stdio_connections_across_turns() {
    let script = FakeMcpScript::new()
        .discover_2026_07_28(json!({ "tools": {} }))
        .respond("tools/list", tools_result(json!([tool("ee_workspace_roots")])));
    let fake = ScriptedFake::new(script);
    let descriptor = McpServerDescriptor::from_wire(ee_agent_protocol::McpServer::Stdio(
        McpServerStdio::new("ee", PathBuf::from("/usr/bin/ee")).args(vec!["--mcp-proxy".into()]),
    ))
    .expect("descriptor");
    let (_cancel_tx, cancel) = watch::channel(false);
    let (outbound_tx, _outbound_rx) = mpsc::unbounded_channel();
    let bridge = ClientBridge::new_for_test(Duration::from_secs(60), outbound_tx);
    let manager =
        McpSessionManager::new(vec![descriptor], bridge.clone(), cancel, McpToolPolicy::default());
    manager.install_fake_stdio("ee", Arc::new(fake.clone())).await;

    let first = manager.discover_all().await;
    assert!(first.is_empty(), "{first:?}");
    let discovers = fake.server().requests_by_method("server/discover").len();
    let lists = fake.server().requests_by_method("tools/list").len();
    assert!(discovers >= 1, "first discovery must handshake");
    assert_eq!(lists, 1);

    // A second prompt turn gets a fresh bridge/cancellation watch but must
    // reuse the live stdio connection instead of spawning a new process.
    let (_next_cancel_tx, next_cancel) = watch::channel(false);
    manager.set_turn(bridge, next_cancel);
    let second = manager.discover_all().await;
    assert!(second.is_empty(), "{second:?}");
    assert_eq!(
        fake.server().requests_by_method("server/discover").len(),
        discovers,
        "a ready connection must not re-handshake"
    );
    assert_eq!(
        fake.server().requests_by_method("tools/list").len(),
        lists + 1,
        "each turn refreshes tools without reconnecting"
    );
    assert_eq!(manager.tool_definitions().len(), 1);

    manager.shutdown().await;
    fake.server().join(Duration::from_secs(5)).await;
}

#[tokio::test]
async fn external_tool_dispatch_uses_the_reversible_original_name() {
    // The model calls the sanitized display name; the wire call must use
    // the original MCP tool name (reversible display → original map).
    let script = FakeMcpScript::new()
        .discover_2026_07_28(json!({ "tools": {} }))
        .respond("tools/list", tools_result(json!([tool("read.file")])))
        .respond(
            "tools/call",
            json!({ "resultType": "complete", "content": [ { "type": "text", "text": "ok" } ] }),
        );
    let fake = ScriptedFake::new(script);
    let descriptor = McpServerDescriptor::from_wire(ee_agent_protocol::McpServer::Stdio(
        McpServerStdio::new("ext.server", PathBuf::from("/bin/ext")),
    ))
    .expect("descriptor");
    let (_cancel_tx, cancel) = watch::channel(false);
    let (outbound_tx, _outbound_rx) = mpsc::unbounded_channel();
    let bridge = ClientBridge::new_for_test(Duration::from_secs(60), outbound_tx);
    let manager =
        McpSessionManager::new(vec![descriptor], bridge, cancel, McpToolPolicy::default());
    manager.install_fake_stdio("ext.server", Arc::new(fake.clone())).await;

    let diagnostics = manager.discover_all().await;
    assert!(diagnostics.is_empty(), "{diagnostics:?}");
    let definitions = manager.tool_definitions();
    assert_eq!(definitions[0].name, "mcp_ext_server_read_file");
    assert!(!definitions[0].name.contains('.'));

    let result = manager.call_tool("mcp_ext_server_read_file", json!({})).await;
    assert!(result.success, "{result:?}");

    // The wire tools/call carried the original name, not the display name.
    let calls = fake.server().requests_by_method("tools/call");
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0]["params"]["name"], "read.file");

    manager.shutdown().await;
    fake.server().join(Duration::from_secs(5)).await;
}

#[tokio::test]
async fn acp_connect_rejected_fails_closed() {
    let (descriptors, cancel) = ee_entries();
    let (mut host, bridge) = acp_host(&[], &[]);
    host.fail_connect = true;
    let log = host.log.clone();
    let (host_task, stop) = spawn_host(host).await;
    let manager = McpSessionManager::new(descriptors, bridge, cancel, McpToolPolicy::default());

    let diagnostics = manager.discover_all().await;
    assert_eq!(diagnostics.len(), 1);
    assert!(diagnostics[0].message.contains("unavailable"), "{diagnostics:?}");
    assert!(manager.tool_definitions().is_empty());

    manager.shutdown().await;
    let _ = stop_host(host_task, stop, log).await;
}

#[tokio::test]
async fn acp_tools_list_failure_fails_closed_and_disconnects() {
    let (descriptors, cancel) = ee_entries();
    let (host, bridge) = acp_host(
        &[("server/discover", discover_result()), ("tools/list", json!({ "error": "boom" }))],
        &[],
    );
    // tools/list answer that is not a valid ListToolsResult fails closed.
    let log = host.log.clone();
    let (host_task, stop) = spawn_host(host).await;
    let manager = McpSessionManager::new(descriptors, bridge, cancel, McpToolPolicy::default());

    let diagnostics = manager.discover_all().await;
    assert_eq!(diagnostics.len(), 1);
    assert!(diagnostics[0].message.contains("tools/list"), "{diagnostics:?}");
    assert!(manager.tool_definitions().is_empty());

    manager.shutdown().await;
    let log = stop_host(host_task, stop, log).await;
    assert!(
        log.iter().any(|line| line.starts_with("mcp/disconnect:")),
        "shutdown must disconnect a connected server: {log:?}"
    );
}

#[tokio::test]
async fn acp_connect_timeout_fails_closed() {
    let (descriptors, cancel) = ee_entries();
    // The host never answers mcp/connect: the connect round must time out.
    let (mut host, bridge) = acp_host(&[], &[]);
    host.hang("mcp/connect");
    let log = host.log.clone();
    let (host_task, stop) = spawn_host(host).await;
    let policy = McpToolPolicy { request_timeout_ms: 100, ..McpToolPolicy::default() };
    let manager = McpSessionManager::new(descriptors, bridge, cancel, policy);

    let diagnostics = manager.discover_all().await;
    assert_eq!(diagnostics.len(), 1);
    assert!(diagnostics[0].message.contains("timed out"), "{diagnostics:?}");

    manager.shutdown().await;
    let _ = stop_host(host_task, stop, log).await;
}

#[tokio::test]
async fn call_tool_is_error_maps_to_failed_result_without_crashing() {
    let (descriptors, cancel) = ee_entries();
    let (mut host, bridge) = standard_acp_host(json!([tool("ee_workspace_roots")]));
    host.answer_call(
        "ee_workspace_roots",
        json!({ "resultType": "complete", "content": [ { "type": "text", "text": "boom" } ], "isError": true }),
    );
    let log = host.log.clone();
    let (host_task, stop) = spawn_host(host).await;
    let manager = McpSessionManager::new(descriptors, bridge, cancel, McpToolPolicy::default());
    manager.discover_all().await;

    let result = manager.call_tool("ee_workspace_roots", json!({})).await;
    assert!(!result.success, "{result:?}");
    assert_eq!(result.error_kind, Some(ToolErrorKind::Backend));
    assert!(result.text_output.contains("boom"));

    manager.shutdown().await;
    let _ = stop_host(host_task, stop, log).await;
}

#[tokio::test]
async fn call_tool_protocol_error_fails_closed_without_crashing() {
    let (descriptors, cancel) = ee_entries();
    let (mut host, bridge) = standard_acp_host(json!([tool("ee_workspace_roots")]));
    // tools/call answers with a JSON-RPC error (protocol-level failure).
    host.answer_call(
        "ee_workspace_roots",
        json!({ "error": { "code": -32000, "message": "boom" } }),
    );
    let log = host.log.clone();
    let (host_task, stop) = spawn_host(host).await;
    let manager = McpSessionManager::new(descriptors, bridge, cancel, McpToolPolicy::default());
    manager.discover_all().await;

    let result = manager.call_tool("ee_workspace_roots", json!({})).await;
    assert!(!result.success, "{result:?}");
    assert_eq!(result.error_kind, Some(ToolErrorKind::Backend));

    manager.shutdown().await;
    let _ = stop_host(host_task, stop, log).await;
}

#[tokio::test]
async fn call_tool_long_terminal_wait_honors_requested_timeout() {
    let (descriptors, cancel) = ee_entries();
    let (mut host, bridge) = standard_acp_host(json!([tool("ee_terminal_wait_long")]));
    host.answer_call(
        "ee_terminal_wait_long",
        json!({
            "resultType": "complete",
            "content": [{ "type": "text", "text": "done" }],
        }),
    );
    host.delay_call("ee_terminal_wait_long", Duration::from_millis(180));
    let log = host.log.clone();
    let (host_task, stop) = spawn_host(host).await;
    let policy = McpToolPolicy { request_timeout_ms: 50, ..McpToolPolicy::default() };
    let manager = McpSessionManager::new(descriptors, bridge, cancel, policy);
    manager.discover_all().await;

    let result = manager
        .call_tool("ee_terminal_wait_long", json!({ "terminal_id": "term-1", "timeout_ms": 400 }))
        .await;
    assert!(result.success, "long wait was cut at the base timeout: {result:?}");
    assert!(result.text_output.contains("done"), "{result:?}");

    manager.shutdown().await;
    let _ = stop_host(host_task, stop, log).await;
}

#[tokio::test]
async fn call_tool_timeout_fails_closed() {
    let (descriptors, cancel) = ee_entries();
    let (mut host, bridge) = standard_acp_host(json!([tool("ee_workspace_roots")]));
    // The host never answers tools/call: the call round must time out.
    host.hang("tools/call");
    let log = host.log.clone();
    let (host_task, stop) = spawn_host(host).await;
    let policy = McpToolPolicy { request_timeout_ms: 100, ..McpToolPolicy::default() };
    let manager = McpSessionManager::new(descriptors, bridge, cancel, policy);
    manager.discover_all().await;

    let result = manager.call_tool("ee_workspace_roots", json!({})).await;
    assert!(!result.success, "{result:?}");
    assert_eq!(result.error_kind, Some(ToolErrorKind::Timeout));

    manager.shutdown().await;
    let _ = stop_host(host_task, stop, log).await;
}

#[tokio::test]
async fn call_tool_cancellation_returns_cancelled_result() {
    let (descriptors, _cancel) = ee_entries();
    let (host, bridge) = standard_acp_host(json!([tool("ee_workspace_roots")]));
    let log = host.log.clone();
    let (host_task, stop) = spawn_host(host).await;
    let (cancel_tx, cancel) = watch::channel(false);
    let manager = McpSessionManager::new(descriptors, bridge, cancel, McpToolPolicy::default());
    manager.discover_all().await;
    // Flip the cancellation watch before the call: it must fail closed.
    cancel_tx.send(true).expect("watch open");

    let result = manager.call_tool("ee_workspace_roots", json!({})).await;
    assert!(!result.success, "{result:?}");
    assert_eq!(result.error_kind, Some(ToolErrorKind::Cancelled));

    manager.shutdown().await;
    let _ = stop_host(host_task, stop, log).await;
}

#[tokio::test]
async fn sanitized_name_collision_skips_second_tool_fail_closed() {
    let script = FakeMcpScript::new()
        .discover_2026_07_28(json!({ "tools": {} }))
        .respond("tools/list", tools_result(json!([tool("x")])));
    let fake_a = ScriptedFake::new(script.clone());
    let fake_b = ScriptedFake::new(script);
    let (_cancel_tx, cancel) = watch::channel(false);
    let (outbound_tx, _outbound_rx) = mpsc::unbounded_channel();
    let bridge = ClientBridge::new_for_test(Duration::from_secs(60), outbound_tx);
    let manager = McpSessionManager::new(
        vec![
            McpServerDescriptor::from_wire(ee_agent_protocol::McpServer::Stdio(
                McpServerStdio::new("a.b", PathBuf::from("/bin/a")),
            ))
            .expect("descriptor"),
            McpServerDescriptor::from_wire(ee_agent_protocol::McpServer::Stdio(
                McpServerStdio::new("a_b", PathBuf::from("/bin/b")),
            ))
            .expect("descriptor"),
        ],
        bridge,
        cancel,
        McpToolPolicy::default(),
    );
    manager.install_fake_stdio("a.b", Arc::new(fake_a.clone())).await;
    manager.install_fake_stdio("a_b", Arc::new(fake_b.clone())).await;

    let diagnostics = manager.discover_all().await;
    assert_eq!(diagnostics.len(), 1, "{diagnostics:?}");
    assert!(diagnostics[0].message.contains("collision"), "{diagnostics:?}");
    assert_eq!(manager.tool_definitions().len(), 1);
    assert_eq!(manager.tool_definitions()[0].name, "mcp_a_b_x");

    manager.shutdown().await;
    fake_a.server().join(Duration::from_secs(5)).await;
    fake_b.server().join(Duration::from_secs(5)).await;
}

#[tokio::test]
async fn discovery_diagnostics_never_contain_stdio_secrets() {
    // A stdio descriptor with a secret env value whose server fails to
    // initialize: the diagnostic must not leak the value.
    let script = FakeMcpScript::new().close();
    let fake = ScriptedFake::new(script);
    let (_cancel_tx, cancel) = watch::channel(false);
    let (outbound_tx, _outbound_rx) = mpsc::unbounded_channel();
    let bridge = ClientBridge::new_for_test(Duration::from_secs(60), outbound_tx);
    let manager = McpSessionManager::new(
        vec![
            McpServerDescriptor::from_wire(ee_agent_protocol::McpServer::Stdio(
                McpServerStdio::new("filesystem", PathBuf::from("/bin/server"))
                    .env(vec![ee_agent_protocol::EnvVariable::new("API_TOKEN", "sekrit-value")]),
            ))
            .expect("descriptor"),
        ],
        bridge,
        cancel,
        McpToolPolicy::default(),
    );
    manager.install_fake_stdio("filesystem", Arc::new(fake.clone())).await;

    let diagnostics = manager.discover_all().await;
    assert!(!diagnostics.is_empty());
    let debug = format!("{diagnostics:?}");
    assert!(!debug.contains("sekrit-value"), "secret leaked into diagnostics: {debug}");
    manager.shutdown().await;
    fake.server().join(Duration::from_secs(5)).await;
}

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
