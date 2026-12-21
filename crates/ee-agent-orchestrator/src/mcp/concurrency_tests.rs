//! End-to-end MCP-over-ACP concurrency tests driven through `ParallelToolRunner`.
use std::collections::HashMap;
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;

use ee_agent_acp_server::server::OutboundEvent;
use ee_agent_acp_server::{ClientBridge, UpdateSink};
use ee_agent_protocol::{
    Error as RpcError, RawJsonRpcMessage, RawJsonRpcParams, RequestId as RpcRequestId, Response,
    SessionId,
};
use serde_json::{Value, json};
use tokio::sync::{Notify, mpsc, oneshot, watch};

use super::*;
use crate::budget::BudgetTracker;
use crate::config::OrchestratorConfig;
use crate::events::EventRecorder;
use crate::mcp::McpBackedTool;
use crate::parallel_tools::ParallelToolRunner;
use crate::policy::PolicyEngine;
use crate::tasks::{TaskId, TaskNode};
use crate::tools::{ServerTool, ToolExecutor, ToolIntent, ToolRegistry};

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

fn read_tool() -> Value {
    json!({
        "name": "ee_read_text_file",
        "description": "read text file",
        "inputSchema": {
            "type": "object",
            "properties": { "path": { "type": "string" } },
        },
    })
}

fn tool_call_reply(path: &str) -> Value {
    json!({
        "resultType": "complete",
        "content": [{ "type": "text", "text": format!("content:{path}") }],
    })
}

/// Scripted ACP host that holds `tools/call` mcp/message responses until both
/// parallel read calls are in flight, then answers them in reverse order.
struct ConcurrentAcpHost {
    bridge: ClientBridge,
    rx: mpsc::UnboundedReceiver<OutboundEvent>,
    pending_calls: HashMap<String, RpcRequestId>,
    max_in_flight: usize,
    response_order: Vec<String>,
    hang_calls: bool,
    call_delay: Option<Duration>,
    disconnect_seen: bool,
    call_started: Arc<Notify>,
    log: Arc<StdMutex<Vec<String>>>,
}

impl ConcurrentAcpHost {
    fn new(
        bridge: ClientBridge,
        rx: mpsc::UnboundedReceiver<OutboundEvent>,
        hang_calls: bool,
    ) -> Self {
        Self {
            bridge,
            rx,
            pending_calls: HashMap::new(),
            max_in_flight: 0,
            response_order: Vec::new(),
            hang_calls,
            call_delay: None,
            disconnect_seen: false,
            call_started: Arc::new(Notify::new()),
            log: Arc::new(StdMutex::new(Vec::new())),
        }
    }

    fn with_call_delay(mut self, delay: Duration) -> Self {
        self.call_delay = Some(delay);
        self
    }

    fn respond(&self, id: RpcRequestId, result: Value) {
        self.bridge.handle_response(Response::Result { id, result });
    }

    fn respond_error(&self, id: RpcRequestId, code: i32, message: &str) {
        self.bridge.handle_response(Response::Error {
            id,
            error: RpcError::new(code, message.to_string()),
        });
    }

    fn handle(&mut self, frame: OutboundEvent) {
        let OutboundEvent::ClientRequest { frame } = frame else {
            return;
        };
        let RawJsonRpcMessage::Request(request) = frame else {
            return;
        };
        let params = match request.params {
            None => Value::Null,
            Some(RawJsonRpcParams::Object(map)) => Value::Object(map),
            Some(RawJsonRpcParams::Array(array)) => Value::Array(array),
        };
        let method = request.method.to_string();
        self.log.lock().expect("log poisoned").push(format!("{method}: {params}"));
        match method.as_str() {
            "mcp/connect" => self.respond(request.id, json!({ "connectionId": "conn-concurrent" })),
            "mcp/disconnect" => {
                self.disconnect_seen = true;
                self.respond(request.id, json!({}));
            }
            "mcp/message" => self.handle_message(request.id, &params),
            _ => self.respond_error(request.id, -32601, &format!("unhandled method {method}")),
        }
    }

    fn handle_message(&mut self, outer_id: RpcRequestId, params: &Value) {
        let inner_method = params.get("method").and_then(Value::as_str).unwrap_or_default();
        match inner_method {
            "server/discover" => self.respond(outer_id, discover_result()),
            "tools/list" => self.respond(outer_id, tools_result(json!([read_tool()]))),
            "tools/call" => {
                let path = params
                    .pointer("/params/arguments/path")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                if let Some(delay) = self.call_delay {
                    let bridge = self.bridge.clone();
                    tokio::spawn(async move {
                        tokio::time::sleep(delay).await;
                        bridge.handle_response(Response::Result {
                            id: outer_id,
                            result: tool_call_reply(&path),
                        });
                    });
                    return;
                }
                self.pending_calls.insert(path, outer_id);
                self.max_in_flight = self.max_in_flight.max(self.pending_calls.len());
                self.call_started.notify_one();
                if self.hang_calls || self.pending_calls.len() < 2 {
                    return;
                }
                // Answer the fast/second path first to prove out-of-order
                // response correlation at the transport and tool-runner layers.
                let preferred = String::from("/abs/work/b.rs");
                if let Some(id) = self.pending_calls.remove(&preferred) {
                    self.response_order.push(preferred.clone());
                    self.respond(id, tool_call_reply(&preferred));
                }
                let remaining: Vec<(String, RpcRequestId)> = self.pending_calls.drain().collect();
                for (path, id) in remaining {
                    self.response_order.push(path.clone());
                    self.respond(id, tool_call_reply(&path));
                }
            }
            other => self.respond_error(outer_id, -32601, &format!("unhandled {other}")),
        }
    }

    async fn run(&mut self, mut stop: oneshot::Receiver<()>) {
        loop {
            tokio::select! {
                _ = &mut stop => break,
                frame = self.rx.recv() => {
                    let Some(frame) = frame else { break };
                    self.handle(frame);
                }
            }
        }
    }
}

fn descriptor() -> McpServerDescriptor {
    McpServerDescriptor::from_wire(ee_agent_protocol::ee_proxy_acp_entry(McpServerAcpId::new(
        "ee-mcp-proxy:test",
    )))
    .expect("descriptor validates")
}

fn parallel_harness(
    manager: Arc<McpSessionManager>,
) -> (
    ParallelToolRunner,
    Vec<ToolIntent>,
    UpdateSink,
    ClientBridge,
    TaskNode,
    mpsc::UnboundedReceiver<ee_agent_acp_server::server::OutboundEvent>,
) {
    let config = OrchestratorConfig::default();
    let tools = Arc::new(StdMutex::new(ToolRegistry::new()));
    for definition in manager.tool_definitions() {
        let tool: Arc<dyn ServerTool> = Arc::new(McpBackedTool::new(definition, manager.clone()));
        tools.lock().expect("registry poisoned").register(tool).expect("register MCP tool");
    }
    let executor = ToolExecutor::new(
        config.clone(),
        tools.clone(),
        Arc::new(StdMutex::new(BudgetTracker::new(&config))),
        PolicyEngine::default(),
        0,
        EventRecorder::new(),
    );
    let runner = ParallelToolRunner::new(executor, tools, 4, EventRecorder::new());
    let (sink_tx, sink_rx) = mpsc::unbounded_channel();
    let sink = UpdateSink::new_for_test(SessionId::new("s-1"), sink_tx.clone());
    let client = ClientBridge::new_for_test(Duration::from_secs(5), sink_tx);
    let task = TaskNode::new(TaskId::new("task-1"), "t", "d");
    let intents = vec![
        ToolIntent::new("tc-a", "ee_read_text_file", json!({ "path": "/abs/work/a.rs" })),
        ToolIntent::new("tc-b", "ee_read_text_file", json!({ "path": "/abs/work/b.rs" })),
    ];
    (runner, intents, sink, client, task, sink_rx)
}

#[tokio::test]
async fn parallel_read_wave_over_acp_transport_overlaps_and_correlates_out_of_order() {
    let (outbound_tx, outbound_rx) = mpsc::unbounded_channel();
    let bridge = ClientBridge::new_for_test(Duration::from_secs(60), outbound_tx);
    let host = ConcurrentAcpHost::new(bridge.clone(), outbound_rx, false);
    let (stop_tx, stop_rx) = oneshot::channel();
    let host_task = tokio::spawn(async move {
        let mut host = host;
        host.run(stop_rx).await;
        host
    });
    let (_cancel_tx, cancel) = watch::channel(false);
    let policy = McpToolPolicy { request_timeout_ms: 2_000, ..McpToolPolicy::default() };
    let manager =
        Arc::new(McpSessionManager::new(vec![descriptor()], bridge, cancel.clone(), policy));
    let diagnostics = manager.discover_all().await;
    assert!(diagnostics.is_empty(), "{diagnostics:?}");

    let (runner, intents, sink, client, task, _sink_rx) = parallel_harness(manager.clone());
    let results = tokio::time::timeout(
        Duration::from_secs(5),
        runner.run_batch(&intents, &sink, &client, cancel.clone(), &task, &[]),
    )
    .await
    .expect("parallel read wave must not serialize or hang");
    assert_eq!(results.len(), 2);
    for (index, result) in results.iter().enumerate() {
        let result = result.as_ref().expect("tool result");
        assert!(result.success, "slot {index}: {result:?}");
    }
    assert_eq!(
        results[0].as_ref().expect("slot a").text_output,
        "content:/abs/work/a.rs",
        "out-of-order response must correlate back to the first call",
    );
    assert_eq!(
        results[1].as_ref().expect("slot b").text_output,
        "content:/abs/work/b.rs",
        "out-of-order response must correlate back to the second call",
    );

    manager.shutdown().await;
    let _ = stop_tx.send(());
    let host = host_task.await.expect("host joins");
    assert_eq!(host.max_in_flight, 2, "both mcp/message calls must overlap in flight");
    assert_eq!(
        host.response_order,
        vec![String::from("/abs/work/b.rs"), String::from("/abs/work/a.rs")],
        "the host must answer the second call first",
    );
    assert!(host.disconnect_seen, "shutdown must send mcp/disconnect");
}

#[tokio::test(start_paused = true)]
async fn parallel_read_wave_overlaps_host_latency() {
    let (outbound_tx, outbound_rx) = mpsc::unbounded_channel();
    let bridge = ClientBridge::new_for_test(Duration::from_secs(60), outbound_tx);
    let host = ConcurrentAcpHost::new(bridge.clone(), outbound_rx, false)
        .with_call_delay(Duration::from_millis(100));
    let (stop_tx, stop_rx) = oneshot::channel();
    let host_task = tokio::spawn(async move {
        let mut host = host;
        host.run(stop_rx).await;
        host
    });
    let (_cancel_tx, cancel) = watch::channel(false);
    let policy = McpToolPolicy { request_timeout_ms: 2_000, ..McpToolPolicy::default() };
    let manager =
        Arc::new(McpSessionManager::new(vec![descriptor()], bridge, cancel.clone(), policy));
    let diagnostics = manager.discover_all().await;
    assert!(diagnostics.is_empty(), "{diagnostics:?}");

    let (runner, intents, sink, client, task, _sink_rx) = parallel_harness(manager.clone());
    let started = tokio::time::Instant::now();
    let results = tokio::time::timeout(
        Duration::from_secs(1),
        runner.run_batch(&intents, &sink, &client, cancel.clone(), &task, &[]),
    )
    .await
    .expect("parallel read wave completes");
    let elapsed = started.elapsed();
    for (index, result) in results.iter().enumerate() {
        let result = result.as_ref().expect("tool result");
        assert!(result.success, "slot {index}: {result:?}");
    }
    assert!(
        elapsed >= Duration::from_millis(100) && elapsed < Duration::from_millis(150),
        "two parallel reads must pay one 100ms host latency, not 200ms: {elapsed:?}"
    );

    manager.shutdown().await;
    let _ = stop_tx.send(());
    let _ = host_task.await.expect("host joins");
}

#[tokio::test]
async fn read_wave_cancellation_and_disconnect_clean_up_acp_transport() {
    let (outbound_tx, outbound_rx) = mpsc::unbounded_channel();
    let bridge = ClientBridge::new_for_test(Duration::from_secs(60), outbound_tx);
    let host = ConcurrentAcpHost::new(bridge.clone(), outbound_rx, true);
    let started = Arc::clone(&host.call_started);
    let (stop_tx, stop_rx) = oneshot::channel();
    let host_task = tokio::spawn(async move {
        let mut host = host;
        host.run(stop_rx).await;
        host
    });
    let (cancel_tx, cancel) = watch::channel(false);
    let policy = McpToolPolicy { request_timeout_ms: 5_000, ..McpToolPolicy::default() };
    let manager =
        Arc::new(McpSessionManager::new(vec![descriptor()], bridge, cancel.clone(), policy));
    let diagnostics = manager.discover_all().await;
    assert!(diagnostics.is_empty(), "{diagnostics:?}");

    let (runner, intents, sink, client, task, _sink_rx) = parallel_harness(manager.clone());
    let run = runner.run_batch(&intents, &sink, &client, cancel, &task, &[]);
    tokio::pin!(run);
    tokio::select! {
        () = started.notified() => {}
        _ = &mut run => panic!("read wave finished before reaching the ACP host"),
    }
    cancel_tx.send(true).expect("cancel watch open");
    let results = tokio::time::timeout(Duration::from_secs(2), &mut run)
        .await
        .expect("cancellation must stop the in-flight read wave");
    for (index, result) in results.iter().enumerate() {
        assert!(
            matches!(result, Err(crate::error::OrchestratorError::Cancellation)),
            "slot {index} must cancel: {result:?}"
        );
    }

    tokio::time::timeout(Duration::from_secs(3), manager.shutdown())
        .await
        .expect("shutdown must not wait for the unanswered MCP call");
    let _ = stop_tx.send(());
    let host = host_task.await.expect("host joins");
    assert!(host.disconnect_seen, "disconnect must clean up the ACP connection");
}
