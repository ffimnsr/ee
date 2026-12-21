//! ACP-native MCP-over-ACP client transport.
//!
//! The agent is the MCP client; the host serves the `ee` proxy's MCP server
//! over ACP `mcp/connect` / `mcp/message` / `mcp/disconnect` requests.  This
//! module is the client-side mirror of the host's `McpOverAcpTransport`
//! (`ee-agent-host/src/mcp_over_acp.rs`): it implements rmcp's
//! [`Transport`] for [`RoleClient`] over the framework's
//! [`ClientBridge`].  No ACP or MCP wire structs are handrolled — inner
//! messages use rmcp's `JsonRpcMessage`/`ServerResult` model and the
//! official SDK request/response types.
//!
//! Correlation: the host generates the inner JSON-RPC id itself, so replies
//! cannot be matched by id; each `mcp/message` ACP request answers exactly
//! one inner request. Each request runs in its own task so concurrent read
//! waves overlap, and every reply is tagged with the inner client request id
//! that produced it (arrival order may differ from send order).

use std::future::Future;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ee_agent_acp_server::{ClientBridge, ProviderError};
use ee_agent_protocol::{
    ConnectMcpRequest, DisconnectMcpRequest, McpConnectionId, McpServerAcpId,
    MessageMcpNotification, MessageMcpRequest,
};
use rmcp::model::{ErrorData, JsonRpcMessage, ServerResult};
use rmcp::service::{RoleClient, RxJsonRpcMessage, TxJsonRpcMessage};
use rmcp::transport::Transport;
use serde_json::Value;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

/// Transport-level failure of the ACP MCP bridge.
#[derive(Debug)]
pub(crate) enum McpBridgeError {
    /// The ACP round trip failed (host error, timeout, or closed transport).
    Bridge(ProviderError),
    /// The inner MCP response could not be decoded.
    InvalidResponse(String),
    /// The `mcp/connect` handshake exceeded its budget.
    ConnectTimeout,
}

impl std::fmt::Display for McpBridgeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Bridge(error) => write!(f, "ACP mcp bridge error: {error}"),
            Self::InvalidResponse(reason) => write!(f, "invalid inner MCP response: {reason}"),
            Self::ConnectTimeout => f.write_str("mcp/connect timed out"),
        }
    }
}

impl std::error::Error for McpBridgeError {}

impl From<ProviderError> for McpBridgeError {
    fn from(error: ProviderError) -> Self {
        Self::Bridge(error)
    }
}

/// The inner JSON-RPC messages an rmcp client sends to its peer.
type TxClientMessage = TxJsonRpcMessage<RoleClient>;
/// The inner JSON-RPC messages an rmcp client receives from its peer.
type RxClientMessage = RxJsonRpcMessage<RoleClient>;

/// rmcp client transport over one ACP `mcp/connect` connection.
#[derive(Debug)]
pub(crate) struct AcpBridgeTransport {
    bridge: ClientBridge,
    connection_id: McpConnectionId,
    replies: mpsc::UnboundedSender<RxClientMessage>,
    replies_rx: mpsc::UnboundedReceiver<RxClientMessage>,
    tasks: Arc<Mutex<Vec<JoinHandle<()>>>>,
}

impl AcpBridgeTransport {
    /// Runs `mcp/connect`; the returned transport is ready for
    /// `serve_with_lifecycle`.
    ///
    /// # Errors
    ///
    /// Fails when the host rejects the server id or the round trip exceeds
    /// `timeout`.
    pub(crate) async fn connect(
        bridge: &ClientBridge,
        server_id: &McpServerAcpId,
        timeout: Duration,
    ) -> Result<Self, McpBridgeError> {
        let response = tokio::time::timeout(
            timeout,
            bridge.mcp_connect(ConnectMcpRequest::new(server_id.clone())),
        )
        .await
        .map_err(|_| McpBridgeError::ConnectTimeout)??;
        let (replies, replies_rx) = mpsc::unbounded_channel();
        Ok(Self {
            bridge: bridge.clone(),
            connection_id: response.connection_id,
            replies,
            replies_rx,
            tasks: Arc::new(Mutex::new(Vec::new())),
        })
    }

    /// The ACP connection id, for explicit `mcp/disconnect` on failed
    /// handshakes.
    #[must_use]
    pub(crate) fn connection_id(&self) -> McpConnectionId {
        self.connection_id.clone()
    }
}

impl Drop for AcpBridgeTransport {
    fn drop(&mut self) {
        abort_tasks(&self.tasks);
    }
}

fn abort_tasks(tasks: &Mutex<Vec<JoinHandle<()>>>) {
    let mut tasks = tasks.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    for task in tasks.drain(..) {
        task.abort();
    }
}

fn bridge_error_message(error: &McpBridgeError) -> String {
    match error {
        McpBridgeError::Bridge(error) => error.to_string(),
        McpBridgeError::InvalidResponse(reason) => reason.clone(),
        McpBridgeError::ConnectTimeout => String::from("mcp/connect timed out"),
    }
}

/// Extracts the inner `method` and optional `params` from a serialized
/// client request/notification payload.
fn extract_method_params(
    value: &Value,
) -> Result<(String, Option<serde_json::Map<String, Value>>), McpBridgeError> {
    let method = value
        .get("method")
        .and_then(Value::as_str)
        .ok_or_else(|| McpBridgeError::InvalidResponse("inner message has no method".into()))?
        .to_string();
    let params = value.get("params").and_then(Value::as_object).cloned();
    Ok((method, params))
}

impl Transport<RoleClient> for AcpBridgeTransport {
    type Error = McpBridgeError;

    fn send(
        &mut self,
        item: TxClientMessage,
    ) -> impl Future<Output = Result<(), Self::Error>> + Send + 'static {
        let bridge = self.bridge.clone();
        let connection_id = self.connection_id.clone();
        let replies = self.replies.clone();
        let tasks = Arc::clone(&self.tasks);
        async move {
            match item {
                JsonRpcMessage::Request(request) => {
                    let id = request.id.clone();
                    let envelope = serde_json::to_value(&request.request).map_err(|error| {
                        McpBridgeError::InvalidResponse(format!(
                            "inner request serialization: {error}"
                        ))
                    })?;
                    let (method, params) = extract_method_params(&envelope)?;
                    let task = tokio::spawn(async move {
                        let message = match bridge
                            .mcp_message(
                                MessageMcpRequest::new(connection_id, method).params(params),
                            )
                            .await
                        {
                            Ok(reply) => {
                                match serde_json::from_str::<ServerResult>(reply.0.get()) {
                                    Ok(result) => JsonRpcMessage::response(result, id.clone()),
                                    Err(error) => JsonRpcMessage::error(
                                        ErrorData::internal_error(
                                            "invalid inner MCP response",
                                            Some(serde_json::json!({
                                                "reason": format!("inner MCP result: {error}")
                                            })),
                                        ),
                                        Some(id.clone()),
                                    ),
                                }
                            }
                            Err(error) => {
                                let error = McpBridgeError::Bridge(error);
                                JsonRpcMessage::error(
                                    ErrorData::internal_error(
                                        "ACP mcp bridge request failed",
                                        Some(serde_json::json!({
                                            "reason": bridge_error_message(&error)
                                        })),
                                    ),
                                    Some(id.clone()),
                                )
                            }
                        };
                        let _ = replies.send(message);
                    });
                    let mut tasks = tasks.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                    tasks.retain(|task| !task.is_finished());
                    tasks.push(task);
                    Ok(())
                }
                JsonRpcMessage::Notification(notification) => {
                    let envelope =
                        serde_json::to_value(&notification.notification).map_err(|error| {
                            McpBridgeError::InvalidResponse(format!(
                                "inner notification serialization: {error}"
                            ))
                        })?;
                    let (method, params) = extract_method_params(&envelope)?;
                    bridge
                        .mcp_message_notification(
                            MessageMcpNotification::new(connection_id, method).params(params),
                        )
                        .map_err(McpBridgeError::Bridge)
                }
                other => {
                    // The ee proxy never initiates server→client requests,
                    // so a client response here is a protocol violation.
                    tracing::debug!(?other, "ignoring unexpected client transport message");
                    Ok(())
                }
            }
        }
    }

    fn receive(&mut self) -> impl Future<Output = Option<RxClientMessage>> + Send {
        self.replies_rx.recv()
    }

    fn close(&mut self) -> impl Future<Output = Result<(), Self::Error>> + Send {
        let bridge = self.bridge.clone();
        let connection_id = self.connection_id.clone();
        let tasks = Arc::clone(&self.tasks);
        async move {
            abort_tasks(&tasks);
            // Best-effort: the host treats unknown connection ids as an
            // error, so a failed disconnect (host already closed) is fine.
            let _ = bridge.mcp_disconnect(DisconnectMcpRequest::new(connection_id)).await;
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use ee_agent_acp_server::server::OutboundEvent;
    use ee_agent_protocol::{Error as RpcError, RawJsonRpcMessage, RawJsonRpcParams, Response};
    use rmcp::model::{ClientNotification, ClientRequest, RequestId, ServerResult};
    use serde_json::{Value, json};
    use tokio::sync::mpsc;

    use super::*;

    /// A scripted host answering `mcp/connect` and `mcp/message` rounds.
    struct FakeAcpHost {
        bridge: ClientBridge,
        rx: mpsc::UnboundedReceiver<OutboundEvent>,
        /// Inner `mcp/message` method → result.
        results: std::collections::HashMap<String, Value>,
        /// Requests logged as `method: params`.
        log: Arc<std::sync::Mutex<Vec<String>>>,
    }

    impl FakeAcpHost {
        fn new(bridge: ClientBridge, rx: mpsc::UnboundedReceiver<OutboundEvent>) -> Self {
            Self {
                bridge,
                rx,
                results: std::collections::HashMap::new(),
                log: Arc::new(std::sync::Mutex::new(Vec::new())),
            }
        }

        /// Clone of the shared request log.
        fn log_arc(&self) -> Arc<std::sync::Mutex<Vec<String>>> {
            self.log.clone()
        }

        fn answer(&mut self, method: &str, result: Value) {
            self.results.insert(method.to_string(), result);
        }

        async fn serve_next(&mut self) {
            let frame = self.rx.recv().await.expect("a frame was sent");
            let OutboundEvent::ClientRequest { frame } = frame else {
                panic!("expected a client request frame");
            };
            match frame {
                RawJsonRpcMessage::Request(request) => {
                    let params = match request.params {
                        None => Value::Null,
                        Some(RawJsonRpcParams::Object(map)) => Value::Object(map),
                        Some(RawJsonRpcParams::Array(array)) => Value::Array(array),
                    };
                    let method = request.method.to_string();
                    let result = match self.results.get(&method).cloned() {
                        Some(result) => Response::Result { id: request.id, result },
                        None => Response::Error {
                            id: request.id,
                            error: RpcError::method_not_found().data(
                                serde_json::json!({ "reason": format!("unhandled {method}") }),
                            ),
                        },
                    };
                    self.log.lock().expect("log poisoned").push(format!("{method}: {params}"));
                    self.bridge.handle_response(result);
                }
                RawJsonRpcMessage::Notification(notification) => {
                    let params = match notification.params {
                        None => Value::Null,
                        Some(RawJsonRpcParams::Object(map)) => Value::Object(map),
                        Some(RawJsonRpcParams::Array(array)) => Value::Array(array),
                    };
                    self.log
                        .lock()
                        .expect("log poisoned")
                        .push(format!("notification: {}: {params}", notification.method));
                }
                RawJsonRpcMessage::Response(_) => {}
            }
        }
    }

    fn test_bridge() -> (ClientBridge, mpsc::UnboundedReceiver<OutboundEvent>) {
        let (tx, rx) = mpsc::unbounded_channel();
        (ClientBridge::new_for_test(Duration::from_secs(60), tx), rx)
    }

    #[tokio::test]
    async fn connect_sends_mcp_connect_and_keeps_connection_id() {
        let (bridge, rx) = test_bridge();
        let mut host = FakeAcpHost::new(bridge.clone(), rx);
        host.answer("mcp/connect", json!({ "connectionId": "conn-1" }));
        let host_task = tokio::spawn(async move { host.serve_next().await });

        let transport = AcpBridgeTransport::connect(
            &bridge,
            &McpServerAcpId::new("ee-mcp-proxy:test"),
            Duration::from_secs(5),
        )
        .await
        .expect("connects");
        host_task.await.expect("host joins");
        assert_eq!(transport.connection_id().to_string(), "conn-1");
    }

    #[tokio::test]
    async fn connect_timeout_fails_closed() {
        let (bridge, _rx) = test_bridge();
        let server_id = McpServerAcpId::new("ee-mcp-proxy:test");
        let error = AcpBridgeTransport::connect(&bridge, &server_id, Duration::from_millis(10))
            .await
            .expect_err("times out");
        assert!(matches!(error, McpBridgeError::ConnectTimeout), "{error:?}");
    }

    #[tokio::test]
    async fn request_round_trips_through_mcp_message_v2() {
        let (bridge, rx) = test_bridge();
        let mut host = FakeAcpHost::new(bridge.clone(), rx);
        host.answer("mcp/connect", json!({ "connectionId": "conn-1" }));
        host.answer("mcp/message", json!({ "resultType": "complete", "tools": [] }));
        let bridge_for_spawn = bridge.clone();
        let server_id = McpServerAcpId::new("ee-mcp-proxy:test");
        let connect_task = tokio::spawn(async move {
            AcpBridgeTransport::connect(&bridge_for_spawn, &server_id, Duration::from_secs(5)).await
        });
        host.serve_next().await;
        let mut transport = connect_task.await.expect("joins").expect("connects");

        // Host answers the next inner round from a spawned task while the
        // test drives the transport.
        let host_task = tokio::spawn(async move { host.serve_next().await });

        let request: ClientRequest = serde_json::from_value(json!({
            "method": "tools/list",
            "params": { "cursor": null },
        }))
        .expect("tools/list request deserializes");
        transport
            .send(JsonRpcMessage::request(request, RequestId::Number(7)))
            .await
            .expect("send succeeds");
        host_task.await.expect("host joins");

        // The reply is delivered by `receive` tagged with the client id.
        let message = tokio::time::timeout(Duration::from_secs(5), transport.receive())
            .await
            .expect("reply arrives")
            .expect("some message");
        let JsonRpcMessage::Response(response) = message else {
            panic!("expected a response, got {message:?}");
        };
        assert_eq!(response.id, RequestId::Number(7));
        assert!(matches!(response.result, ServerResult::ListToolsResult(_)));
    }

    #[tokio::test]
    async fn notification_forwards_without_reply() {
        let (bridge, rx) = test_bridge();
        let mut host = FakeAcpHost::new(bridge.clone(), rx);
        host.answer("mcp/connect", json!({ "connectionId": "conn-1" }));
        let bridge_for_spawn = bridge.clone();
        let server_id = McpServerAcpId::new("ee-mcp-proxy:test");
        let connect_task = tokio::spawn(async move {
            AcpBridgeTransport::connect(&bridge_for_spawn, &server_id, Duration::from_secs(5)).await
        });
        host.serve_next().await;
        let mut transport = connect_task.await.expect("joins").expect("connects");

        let notification: ClientNotification = serde_json::from_value(json!({
            "method": "notifications/initialized",
        }))
        .expect("notification deserializes");
        transport
            .send(JsonRpcMessage::notification(notification))
            .await
            .expect("notification sends");

        host.serve_next().await;
        let log = host.log.lock().expect("log poisoned").clone();
        assert!(log.iter().any(|line| line.contains("notifications/initialized")), "{log:?}");
        assert!(
            tokio::time::timeout(Duration::from_millis(100), transport.receive()).await.is_err(),
            "notifications produce no reply"
        );
    }

    #[tokio::test]
    async fn close_sends_mcp_disconnect() {
        let (bridge, rx) = test_bridge();
        let mut host = FakeAcpHost::new(bridge.clone(), rx);
        host.answer("mcp/connect", json!({ "connectionId": "conn-1" }));
        let bridge_for_spawn = bridge.clone();
        let server_id = McpServerAcpId::new("ee-mcp-proxy:test");
        let connect_task = tokio::spawn(async move {
            AcpBridgeTransport::connect(&bridge_for_spawn, &server_id, Duration::from_secs(5)).await
        });
        host.serve_next().await;
        let mut transport = connect_task.await.expect("joins").expect("connects");

        let log = host.log_arc();
        let host_task = tokio::spawn(async move { host.serve_next().await });
        transport.close().await.expect("close succeeds");
        host_task.await.expect("host joins");

        let log = log.lock().expect("log poisoned").clone();
        assert!(log.iter().any(|line| line.starts_with("mcp/disconnect:")), "{log:?}");
    }

    async fn connect_with_outbound()
    -> (ClientBridge, mpsc::UnboundedReceiver<OutboundEvent>, AcpBridgeTransport) {
        let (bridge, mut rx) = test_bridge();
        let server_id = McpServerAcpId::new("ee-mcp-proxy:test");
        let connect_bridge = bridge.clone();
        let connect_task = tokio::spawn(async move {
            AcpBridgeTransport::connect(&connect_bridge, &server_id, Duration::from_secs(5)).await
        });
        let frame = tokio::time::timeout(Duration::from_secs(5), rx.recv())
            .await
            .expect("connect frame arrives")
            .expect("outbound channel open");
        let OutboundEvent::ClientRequest { frame } = frame else {
            panic!("expected a client request frame");
        };
        let RawJsonRpcMessage::Request(request) = frame else {
            panic!("expected an mcp/connect request");
        };
        assert_eq!(request.method.to_string(), "mcp/connect");
        bridge.handle_response(Response::Result {
            id: request.id,
            result: json!({ "connectionId": "conn-1" }),
        });
        let transport = connect_task.await.expect("connect joins").expect("connects");
        (bridge, rx, transport)
    }

    fn tools_list_payload(cursor: &str) -> ClientRequest {
        serde_json::from_value(json!({
            "method": "tools/list",
            "params": { "cursor": cursor },
        }))
        .expect("tools/list request deserializes")
    }

    fn list_tools_reply(tool_name: &str) -> Value {
        json!({
            "resultType": "complete",
            "tools": [{
                "name": tool_name,
                "description": format!("{tool_name} tool"),
                "inputSchema": { "type": "object" },
            }],
            "ttlMs": 0,
            "cacheScope": "private",
        })
    }

    async fn next_outbound_request(
        rx: &mut mpsc::UnboundedReceiver<OutboundEvent>,
    ) -> (ee_agent_protocol::RequestId, Value) {
        let frame = tokio::time::timeout(Duration::from_secs(5), rx.recv())
            .await
            .expect("outbound frame arrives")
            .expect("outbound channel open");
        let OutboundEvent::ClientRequest { frame } = frame else {
            panic!("expected a client request frame");
        };
        let RawJsonRpcMessage::Request(request) = frame else {
            panic!("expected an mcp/message request");
        };
        assert_eq!(request.method.to_string(), "mcp/message");
        let params = match request.params {
            None => Value::Null,
            Some(RawJsonRpcParams::Object(map)) => Value::Object(map),
            Some(RawJsonRpcParams::Array(array)) => Value::Array(array),
        };
        (request.id, params)
    }

    async fn next_tools_list_name(transport: &mut AcpBridgeTransport) -> (RequestId, String) {
        let message = tokio::time::timeout(Duration::from_secs(5), transport.receive())
            .await
            .expect("reply arrives")
            .expect("some message");
        let JsonRpcMessage::Response(response) = message else {
            panic!("expected a response, got {message:?}");
        };
        let ServerResult::ListToolsResult(list) = response.result else {
            panic!("expected tools/list result");
        };
        let name = list.tools.first().expect("one tool").name.to_string();
        (response.id, name)
    }

    #[tokio::test]
    async fn concurrent_requests_overlap_and_correlate_out_of_order() {
        let (bridge, mut rx, mut transport) = connect_with_outbound().await;

        transport
            .send(JsonRpcMessage::request(tools_list_payload("a"), RequestId::Number(1)))
            .await
            .expect("send a");
        transport
            .send(JsonRpcMessage::request(tools_list_payload("b"), RequestId::Number(2)))
            .await
            .expect("send b");

        // Both mcp/message calls must be in flight before either is answered.
        let (first_id, first_params) = next_outbound_request(&mut rx).await;
        let (second_id, second_params) = next_outbound_request(&mut rx).await;
        let mut pending = std::collections::HashMap::new();
        for (id, params) in [(first_id, first_params), (second_id, second_params)] {
            let cursor = params
                .pointer("/params/cursor")
                .and_then(Value::as_str)
                .expect("inner tools/list cursor")
                .to_string();
            pending.insert(cursor, id);
        }

        // Answer in reverse order; replies stay tagged with the inner request id.
        let b_id = pending.remove("b").expect("cursor b in flight");
        bridge.handle_response(Response::Result { id: b_id, result: list_tools_reply("tool-b") });
        let (reply_id, tool) = next_tools_list_name(&mut transport).await;
        assert_eq!(reply_id, RequestId::Number(2));
        assert_eq!(tool, "tool-b");

        let a_id = pending.remove("a").expect("cursor a in flight");
        bridge.handle_response(Response::Result { id: a_id, result: list_tools_reply("tool-a") });
        let (reply_id, tool) = next_tools_list_name(&mut transport).await;
        assert_eq!(reply_id, RequestId::Number(1));
        assert_eq!(tool, "tool-a");
    }

    #[tokio::test]
    async fn transport_failure_returns_tagged_json_rpc_error() {
        let (bridge, rx) = test_bridge();
        let mut host = FakeAcpHost::new(bridge.clone(), rx);
        host.answer("mcp/connect", json!({ "connectionId": "conn-1" }));
        let server_id = McpServerAcpId::new("ee-mcp-proxy:test");
        let connect_bridge = bridge.clone();
        let connect_task = tokio::spawn(async move {
            AcpBridgeTransport::connect(&connect_bridge, &server_id, Duration::from_secs(5)).await
        });
        host.serve_next().await;
        let mut transport = connect_task.await.expect("joins").expect("connects");

        // FakeAcpHost has no "mcp/message" answer: the host returns a JSON-RPC
        // error, which must surface as a tagged inner error response.
        let host_task = tokio::spawn(async move { host.serve_next().await });
        transport
            .send(JsonRpcMessage::request(tools_list_payload("a"), RequestId::Number(9)))
            .await
            .expect("send succeeds");
        host_task.await.expect("host joins");

        let message = tokio::time::timeout(Duration::from_secs(5), transport.receive())
            .await
            .expect("error reply arrives")
            .expect("some message");
        let JsonRpcMessage::Error(error) = message else {
            panic!("expected an error response, got {message:?}");
        };
        assert_eq!(error.id, Some(RequestId::Number(9)));
        assert_eq!(error.error.code, rmcp::model::ErrorCode::INTERNAL_ERROR);
    }

    #[tokio::test]
    async fn close_and_drop_abort_in_flight_request_tasks() {
        let (bridge, mut rx, mut transport) = connect_with_outbound().await;
        transport
            .send(JsonRpcMessage::request(tools_list_payload("hang"), RequestId::Number(5)))
            .await
            .expect("send succeeds");
        let _pending = next_outbound_request(&mut rx).await;
        let tasks = Arc::clone(&transport.tasks);
        assert_eq!(tasks.lock().expect("tasks").len(), 1);

        let mut close = Box::pin(transport.close());
        let disconnect = tokio::select! {
            frame = rx.recv() => frame.expect("outbound channel open"),
            result = &mut close => panic!("close finished before mcp/disconnect: {result:?}"),
        };
        let OutboundEvent::ClientRequest { frame } = disconnect else {
            panic!("expected disconnect request");
        };
        let RawJsonRpcMessage::Request(request) = frame else {
            panic!("expected disconnect request");
        };
        assert_eq!(request.method.to_string(), "mcp/disconnect");
        bridge.handle_response(Response::Result { id: request.id, result: json!({}) });
        close.await.expect("close succeeds");
        assert!(tasks.lock().expect("tasks").is_empty());
        assert!(
            tokio::time::timeout(Duration::from_millis(100), transport.receive()).await.is_err(),
            "aborted request must not deliver a reply"
        );
        drop(bridge);

        let (_, mut rx, mut dropped) = connect_with_outbound().await;
        dropped
            .send(JsonRpcMessage::request(tools_list_payload("hang"), RequestId::Number(6)))
            .await
            .expect("send succeeds");
        let _pending = next_outbound_request(&mut rx).await;
        let dropped_tasks = Arc::clone(&dropped.tasks);
        assert_eq!(dropped_tasks.lock().expect("tasks").len(), 1);
        drop(dropped);
        assert!(dropped_tasks.lock().expect("tasks").is_empty());
    }
}
