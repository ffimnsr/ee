//! Session-scoped MCP client manager.
//!
//! [`McpSessionManager`] connects the session's advertised MCP servers and
//! keeps those connections alive across prompt turns: ACP-native servers
//! through the framework's [`ClientBridge`] (`mcp/connect`/`mcp/message`/
//! `mcp/disconnect`), stdio servers through an rmcp child-process transport.
//! Every connect, discover, `tools/list`, and `tools/call` round is bounded by
//! the configured timeout and observes the current prompt's cancellation
//! watch. Connections close when the session itself closes.
//!
//! Discovery is fail closed per server: a server that cannot connect, cannot
//! initialize, fails `tools/list`, exposes an invalid schema, or collides on
//! a sanitized name contributes no tools and yields a bounded, secret-free
//! diagnostic. Ready connections are refreshed in place on later turns, so a
//! healthy server is never respawned. Tool calls map `CallToolResult` into
//! [`ToolResult`] — including MCP `isError` results, which become failed tool
//! results without crashing the turn.
//!
//! Trust contract (see `ISSUES.md` "External MCP Server Trust"): this module
//! only transports and discovers. Authority over an external tool comes from a
//! host-local grant pinned to the workspace, server id, canonical transport
//! fingerprint, exact tool name, schema digest, and category. Workspace trust
//! is the outer gate. `--all-tools` trust pins the exact advertised tool list at
//! grant time and never expands to future tools. Trust is not a sandbox: the
//! external server process/endpoint stays outside ee's process boundary.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex as StdMutex, RwLock as StdRwLock};
use std::time::Duration;

use ee_agent_acp_server::ClientBridge;
use ee_agent_protocol::{DisconnectMcpRequest, McpConnectionId, McpServerAcpId, McpServerStdio};
use rmcp::model::CallToolRequestParams;
use rmcp::service::{RoleClient, RunningService};
use serde_json::Value;
use tokio::sync::{Mutex, watch};

use crate::tools::{ToolDefinition, ToolErrorKind, ToolResult};

use super::acp_transport::AcpBridgeTransport;
use super::descriptor::{McpServerDescriptor, McpTransportKind};
use super::names::DisplayNameAllocator;
use super::policy::McpToolPolicy;
use super::resolve::{McpToolInfo, ResolvedMcpTool, normalize_call_tool_result, resolve_mcp_tool};
use super::transport::{OrchestratorClientHandler, cancelled_watch, serve_client, spawn_stdio};

/// Host-side ceiling for `ee_terminal_wait_long`'s explicit wait.
const TERMINAL_WAIT_LONG_MAX_MS: u64 = 5 * 60 * 1_000;
/// Slack above the tool's own wait deadline so the proxy can answer with its
/// bounded `completed: false` result before the manager cancels the call.
const TERMINAL_WAIT_LONG_SLACK: Duration = Duration::from_secs(5);

/// One bounded, secret-free discovery diagnostic surfaced to the user.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct McpDiscoveryDiagnostic {
    /// The affected server's wire name (never a secret).
    pub server_id: String,
    /// Bounded message; never contains env/header values.
    pub message: String,
}

/// Dispatch target of one model-facing MCP tool name.
#[derive(Debug, Clone)]
struct McpDispatchTarget {
    connection: usize,
    original_name: String,
}

/// One live MCP connection (or a failed/skipped one).
pub(super) struct McpConnection {
    pub(super) descriptor: McpServerDescriptor,
    /// The running rmcp client service; `None` before connect, after
    /// shutdown, or when discovery failed.
    pub(super) running: Arc<Mutex<Option<RunningService<RoleClient, OrchestratorClientHandler>>>>,
    /// The ACP connection id, when the server is ACP-native and
    /// `mcp/connect` succeeded; used for an explicit `mcp/disconnect` when
    /// the handshake fails before a service exists.
    acp: StdMutex<Option<McpConnectionId>>,
    tools: StdMutex<Vec<McpToolInfo>>,
    /// Server-supplied instructions from the initialize handshake.
    instructions: StdMutex<Option<String>>,
}

/// Why a server's discovery failed (bounded, secret-free).
enum McpDiscoveryError {
    Bridge(String),
    Timeout(String),
    Protocol(String),
    Invalid(String),
}

impl std::fmt::Display for McpDiscoveryError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Bridge(reason) => write!(f, "connection failed: {reason}"),
            Self::Timeout(what) => write!(f, "{what} timed out"),
            Self::Protocol(reason) => write!(f, "protocol error: {reason}"),
            Self::Invalid(reason) => write!(f, "invalid server: {reason}"),
        }
    }
}

/// Session-scoped MCP client manager.
///
/// The manager is long-lived: it owns every MCP connection of one session
/// across prompt turns. [`McpSessionManager::discover_all`] connects and lists
/// tools (fail closed per server), refreshes ready connections without
/// respawning their processes, [`McpSessionManager::call_tool`] executes model
/// tool intents, and [`McpSessionManager::shutdown`] closes every connection
/// when the session itself ends.
pub(crate) struct McpSessionManager {
    bridge: StdRwLock<ClientBridge>,
    cancel: StdRwLock<watch::Receiver<bool>>,
    policy: McpToolPolicy,
    pub(super) timeout: Duration,
    pub(super) connections: Vec<McpConnection>,
    dispatch: StdMutex<HashMap<String, McpDispatchTarget>>,
    shutdown: AtomicBool,
    #[cfg(feature = "test-utils")]
    fake_stdio: Arc<Mutex<HashMap<String, Arc<dyn ee_mcp::fake::FakeMcpTransportFactory>>>>,
}

impl McpSessionManager {
    /// Creates a manager for the session's descriptors.
    #[must_use]
    pub(crate) fn new(
        descriptors: Vec<McpServerDescriptor>,
        bridge: ClientBridge,
        cancel: watch::Receiver<bool>,
        policy: McpToolPolicy,
    ) -> Self {
        let timeout = Duration::from_millis(policy.request_timeout_ms.max(1));
        let connections = descriptors
            .into_iter()
            .map(|descriptor| McpConnection {
                descriptor,
                running: Arc::new(Mutex::new(None)),
                acp: StdMutex::new(None),
                tools: StdMutex::new(Vec::new()),
                instructions: StdMutex::new(None),
            })
            .collect();
        Self {
            bridge: StdRwLock::new(bridge),
            cancel: StdRwLock::new(cancel),
            policy,
            timeout,
            connections,
            dispatch: StdMutex::new(HashMap::new()),
            shutdown: AtomicBool::new(false),
            #[cfg(feature = "test-utils")]
            fake_stdio: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    /// Updates the per-turn client bridge and cancellation watch used by
    /// future reconnects and calls. Long-lived connections stay open.
    pub(crate) fn set_turn(&self, bridge: ClientBridge, cancel: watch::Receiver<bool>) {
        *self.bridge.write().expect("mcp bridge poisoned") = bridge;
        *self.cancel.write().expect("mcp cancel poisoned") = cancel;
    }

    /// Test-only: routes `server_id`'s stdio spawn through an in-process
    /// fake transport (deterministic, network-free).
    #[cfg(all(test, feature = "test-utils"))]
    pub(crate) async fn install_fake_stdio(
        &self,
        server_id: &str,
        factory: Arc<dyn ee_mcp::fake::FakeMcpTransportFactory>,
    ) {
        self.fake_stdio.lock().await.insert(server_id.to_string(), factory);
    }

    /// Whether any MCP server was configured for the session.
    #[must_use]
    pub(crate) fn has_servers(&self) -> bool {
        !self.connections.is_empty()
    }

    /// Whether the turn was cancelled.
    fn is_cancelled(&self) -> bool {
        *self.cancel.read().expect("mcp cancel poisoned").borrow()
    }

    /// Whether `index` already has a live service from an earlier turn.
    async fn connection_ready(&self, index: usize) -> bool {
        let guard = self.connections[index].running.lock().await;
        guard.as_ref().is_some_and(|running| !running.is_closed())
    }

    /// Connects every configured server, lists its tools, and resolves
    /// display names. Long-lived connections are refreshed in place; only
    /// missing or closed connections are (re)established. Fail closed per
    /// server: each failure yields a bounded diagnostic and contributes no
    /// tools.
    ///
    /// Cancellation is observed before each server and aborts discovery.
    pub(crate) async fn discover_all(&self) -> Vec<McpDiscoveryDiagnostic> {
        if self.shutdown.load(Ordering::SeqCst) {
            return vec![McpDiscoveryDiagnostic {
                server_id: "mcp".to_string(),
                message: "MCP manager is closed for this session".into(),
            }];
        }
        let mut diagnostics = Vec::new();
        let mut allocator = DisplayNameAllocator::new();
        for index in 0..self.connections.len() {
            if self.is_cancelled() {
                diagnostics.push(McpDiscoveryDiagnostic {
                    server_id: self.connections[index].descriptor.name.clone(),
                    message: "MCP discovery cancelled before this server connected".into(),
                });
                break;
            }
            let name = self.connections[index].descriptor.name.clone();
            if let Some(reason) = &self.connections[index].descriptor.trust_diagnostic {
                diagnostics.push(McpDiscoveryDiagnostic {
                    server_id: name.clone(),
                    message: format!("mcp trust manifest ignored for server {:?}: {reason}", name),
                });
            }
            let ready = self.connection_ready(index).await;
            let outcome = if ready {
                // Keep the process and its server state; refresh the tool
                // surface for the new turn.
                self.list_tools(index, &name).await
            } else {
                self.clear_connection(index).await;
                self.discover_one(index).await
            };
            match outcome {
                Ok(tools) => {
                    if let Some(trust) = self.connections[index].descriptor.trust.as_ref() {
                        let discovered = tools
                            .iter()
                            .map(|tool| (tool.original_name.as_str(), tool.schema_digest.as_str()))
                            .collect::<std::collections::BTreeMap<_, _>>();
                        for message in trust.drift_diagnostics(&discovered) {
                            diagnostics.push(McpDiscoveryDiagnostic {
                                server_id: name.clone(),
                                message: format!(
                                    "mcp trust manifest ignored for server {:?}: {message}",
                                    name
                                ),
                            });
                        }
                    }
                    let mut accepted = Vec::with_capacity(tools.len());
                    for tool in tools {
                        match allocator.try_reserve(&tool.display_name, &name, &tool.original_name)
                        {
                            Ok(()) => accepted.push(tool.into_info()),
                            Err(error) => diagnostics.push(McpDiscoveryDiagnostic {
                                server_id: name.clone(),
                                message: error,
                            }),
                        }
                    }
                    *self.connections[index].tools.lock().expect("mcp tools poisoned") = accepted;
                }
                Err(error) => {
                    self.clear_connection(index).await;
                    diagnostics.push(McpDiscoveryDiagnostic {
                        server_id: name.clone(),
                        message: format!("mcp server {:?} unavailable: {error}", name),
                    });
                }
            }
        }
        self.rebuild_dispatch();
        diagnostics
    }

    /// Drops a connection's service, tools, and instructions before a
    /// reconnect or after a failed refresh.
    async fn clear_connection(&self, index: usize) {
        let running = self.connections[index].running.lock().await.take();
        let had_service = running.is_some();
        if let Some(mut running) = running {
            let _ =
                tokio::time::timeout(self.timeout, running.close_with_timeout(self.timeout)).await;
        }
        let connection_id = self.connections[index].acp.lock().expect("mcp acp id poisoned").take();
        // Service cleanup already disconnects ACP servers; the explicit call
        // only covers handshakes that failed before a service existed.
        if !had_service && let Some(connection_id) = connection_id {
            self.disconnect_acp(&connection_id).await;
        }
        self.connections[index].tools.lock().expect("mcp tools poisoned").clear();
        *self.connections[index].instructions.lock().expect("mcp instructions poisoned") = None;
    }

    /// Registers display names of all discovered tools in the dispatch map.
    fn rebuild_dispatch(&self) {
        let mut dispatch = HashMap::new();
        for (index, connection) in self.connections.iter().enumerate() {
            for tool in connection.tools.lock().expect("mcp tools poisoned").iter() {
                dispatch.insert(
                    tool.display_name.clone(),
                    McpDispatchTarget {
                        connection: index,
                        original_name: tool.original_name.clone(),
                    },
                );
            }
        }
        *self.dispatch.lock().expect("dispatch poisoned") = dispatch;
    }

    /// Connects one server and lists its tools (raw, unresolved names).
    async fn discover_one(&self, index: usize) -> Result<Vec<ResolvedMcpTool>, McpDiscoveryError> {
        let descriptor = self.connections[index].descriptor.clone();
        match descriptor.kind {
            McpTransportKind::Acp { server_id } => {
                self.discover_acp(index, &descriptor.name, &server_id).await
            }
            McpTransportKind::Stdio(stdio) => {
                self.discover_stdio(index, &descriptor.name, &stdio).await
            }
            McpTransportKind::Http(http) => {
                self.discover_http(index, &descriptor.name, &http).await
            }
        }
    }

    async fn discover_acp(
        &self,
        index: usize,
        name: &str,
        server_id: &McpServerAcpId,
    ) -> Result<Vec<ResolvedMcpTool>, McpDiscoveryError> {
        let bridge = self.bridge.read().expect("mcp bridge poisoned").clone();
        let transport = tokio::time::timeout(
            self.timeout,
            AcpBridgeTransport::connect(&bridge, server_id, self.timeout),
        )
        .await
        .map_err(|_| McpDiscoveryError::Timeout("mcp/connect".into()))?
        .map_err(|error| McpDiscoveryError::Bridge(error.to_string()))?;
        let connection_id = transport.connection_id();
        let running = match tokio::time::timeout(self.timeout, serve_client(transport)).await {
            Ok(Ok(running)) => running,
            Ok(Err(error)) => {
                self.disconnect_acp(&connection_id).await;
                return Err(McpDiscoveryError::Protocol(format!(
                    "initialize for mcp server {name:?} failed: {error}"
                )));
            }
            Err(_) => {
                self.disconnect_acp(&connection_id).await;
                return Err(McpDiscoveryError::Timeout(format!(
                    "initialize for mcp server {name:?}"
                )));
            }
        };
        *self.connections[index].running.lock().await = Some(running);
        *self.connections[index].acp.lock().expect("mcp acp id poisoned") = Some(connection_id);
        self.capture_instructions(index).await;
        self.list_tools(index, name).await
    }

    /// Sends an explicit `mcp/disconnect` when the handshake failed before a
    /// service existed; best-effort and bounded.
    async fn disconnect_acp(&self, connection_id: &McpConnectionId) {
        let bridge = self.bridge.read().expect("mcp bridge poisoned").clone();
        let _ = tokio::time::timeout(
            self.timeout,
            bridge.mcp_disconnect(DisconnectMcpRequest::new(connection_id.clone())),
        )
        .await;
    }

    async fn discover_stdio(
        &self,
        index: usize,
        name: &str,
        stdio: &McpServerStdio,
    ) -> Result<Vec<ResolvedMcpTool>, McpDiscoveryError> {
        #[cfg(feature = "test-utils")]
        {
            let fake = { self.fake_stdio.lock().await.get(name).cloned() };
            if let Some(factory) = fake {
                let transport = factory.build();
                let running = tokio::time::timeout(self.timeout, serve_client(transport))
                    .await
                    .map_err(|_| {
                        McpDiscoveryError::Timeout(format!("initialize for mcp server {name:?}"))
                    })?
                    .map_err(|error| {
                        McpDiscoveryError::Protocol(format!(
                            "initialize for mcp server {name:?} failed: {error}"
                        ))
                    })?;
                *self.connections[index].running.lock().await = Some(running);
                self.capture_instructions(index).await;
                return self.list_tools(index, name).await;
            }
        }
        let (transport, diagnostics) =
            spawn_stdio(stdio, name).map_err(McpDiscoveryError::Invalid)?;
        let outcome = async {
            let running = tokio::time::timeout(self.timeout, serve_client(transport))
                .await
                .map_err(|_| {
                    McpDiscoveryError::Timeout(format!("initialize for mcp server {name:?}"))
                })?
                .map_err(|error| {
                    McpDiscoveryError::Protocol(format!(
                        "initialize for mcp server {name:?} failed: {error}"
                    ))
                })?;
            *self.connections[index].running.lock().await = Some(running);
            self.capture_instructions(index).await;
            self.list_tools(index, name).await
        }
        .await;
        outcome.map_err(|error| with_stdio_stderr(error, &diagnostics, stdio))
    }

    async fn discover_http(
        &self,
        index: usize,
        name: &str,
        http: &ee_agent_protocol::McpServerHttp,
    ) -> Result<Vec<ResolvedMcpTool>, McpDiscoveryError> {
        #[cfg(feature = "test-utils")]
        {
            let fake = { self.fake_stdio.lock().await.get(name).cloned() };
            if let Some(factory) = fake {
                let transport = factory.build();
                let running = tokio::time::timeout(self.timeout, serve_client(transport))
                    .await
                    .map_err(|_| {
                        McpDiscoveryError::Timeout(format!("initialize for mcp server {name:?}"))
                    })?
                    .map_err(|error| {
                        McpDiscoveryError::Protocol(format!(
                            "initialize for mcp server {name:?} failed: {error}"
                        ))
                    })?;
                *self.connections[index].running.lock().await = Some(running);
                self.capture_instructions(index).await;
                return self.list_tools(index, name).await;
            }
        }
        let config = ee_mcp::McpServerConfig {
            id: name.to_string(),
            kind: ee_mcp::McpServerKind::StreamableHttp(ee_mcp::StreamableHttpConfig {
                url: http.url.clone(),
                headers: http
                    .headers
                    .iter()
                    .map(|header| (header.name.clone(), header.value.clone()))
                    .collect(),
            }),
            timeout_ms: self.timeout.as_millis().min(u64::MAX as u128) as u64,
        };
        let transport = ee_mcp::transport::build_http_transport(&config)
            .map_err(|error| McpDiscoveryError::Invalid(error.to_string()))?;
        let running = tokio::time::timeout(self.timeout, serve_client(transport))
            .await
            .map_err(|_| McpDiscoveryError::Timeout(format!("initialize for mcp server {name:?}")))?
            .map_err(|error| {
                McpDiscoveryError::Protocol(format!(
                    "initialize for mcp server {name:?} failed: {error}; {}",
                    ee_mcp::HTTP_SSE_GUIDANCE
                ))
            })?;
        *self.connections[index].running.lock().await = Some(running);
        self.capture_instructions(index).await;
        self.list_tools(index, name).await
    }

    /// Stores the server-supplied instructions from the initialize handshake.
    /// The handshake has already completed, so this is a read of peer info and
    /// never another round trip.
    async fn capture_instructions(&self, index: usize) {
        let instructions = {
            let guard = self.connections[index].running.lock().await;
            guard
                .as_ref()
                .and_then(|running| running.peer_info())
                .and_then(|info| info.instructions.clone())
        };
        *self.connections[index].instructions.lock().expect("mcp instructions poisoned") =
            instructions;
    }

    /// Runs `tools/list` (paginated) and converts the tools.
    async fn list_tools(
        &self,
        index: usize,
        name: &str,
    ) -> Result<Vec<ResolvedMcpTool>, McpDiscoveryError> {
        // Discovery is single-threaded per connection, so the guard may be
        // held across the list round.
        let mut guard = self.connections[index].running.lock().await;
        let Some(running) = guard.as_mut() else {
            return Err(McpDiscoveryError::Bridge("connection not established".into()));
        };
        let tools = tokio::time::timeout(self.timeout, running.list_all_tools())
            .await
            .map_err(|_| McpDiscoveryError::Timeout(format!("tools/list for mcp server {name:?}")))?
            .map_err(|error| {
                McpDiscoveryError::Protocol(format!(
                    "tools/list for mcp server {name:?} failed: {error}"
                ))
            })?;
        drop(guard);
        let mut resolved = Vec::new();
        for tool in tools {
            match resolve_mcp_tool(
                name,
                &tool,
                &self.policy,
                self.connections[index].descriptor.trust.as_ref(),
            ) {
                Ok(tool) => resolved.push(tool),
                Err(reason) => {
                    tracing::debug!(server = name, tool = %tool.name, reason, "skipping MCP tool");
                }
            }
        }
        Ok(resolved)
    }

    /// Tool definitions of every successfully discovered MCP tool, sorted by
    /// display name for deterministic model requests.
    #[must_use]
    pub(crate) fn tool_definitions(&self) -> Vec<ToolDefinition> {
        let mut definitions: Vec<ToolDefinition> = self
            .connections
            .iter()
            .flat_map(|connection| {
                connection
                    .tools
                    .lock()
                    .expect("mcp tools poisoned")
                    .iter()
                    .map(McpToolInfo::to_definition)
                    .collect::<Vec<_>>()
            })
            .collect();
        definitions.sort_by(|a, b| a.name.cmp(&b.name));
        definitions
    }

    /// Server names and the instructions each supplied during initialize.
    ///
    /// Returned in session order; the prompt layer owns redaction, bounding,
    /// and trust labeling.
    #[must_use]
    pub(crate) fn server_instructions(&self) -> Vec<(String, String)> {
        self.connections
            .iter()
            .filter_map(|connection| {
                let instructions =
                    connection.instructions.lock().expect("mcp instructions poisoned");
                let instructions = instructions.as_ref()?.trim();
                (!instructions.is_empty())
                    .then(|| (connection.descriptor.name.clone(), instructions.to_string()))
            })
            .collect()
    }

    /// Executes one model tool intent through MCP `tools/call`.
    ///
    /// Maps MCP `isError` results to failed [`ToolResult`]s without crashing
    /// the turn, and bounds the round trip by the configured timeout and the
    /// prompt's cancellation watch.
    pub(crate) async fn call_tool(&self, display_name: &str, arguments: Value) -> ToolResult {
        let target = {
            let dispatch = self.dispatch.lock().expect("dispatch poisoned");
            dispatch.get(display_name).cloned()
        };
        let Some(target) = target else {
            return ToolResult::failure(
                ToolErrorKind::Backend,
                format!("unknown MCP tool {display_name:?}"),
            );
        };
        if self.shutdown.load(Ordering::SeqCst) {
            return ToolResult::failure(
                ToolErrorKind::Backend,
                format!("MCP tool {display_name:?} called after session close"),
            );
        }
        if self.is_cancelled() {
            return ToolResult::failure(ToolErrorKind::Cancelled, "turn cancelled before MCP call");
        }
        let Ok(arguments) = serde_json::from_value::<serde_json::Map<String, Value>>(arguments)
        else {
            return ToolResult::failure(
                ToolErrorKind::InvalidArguments,
                "MCP tool arguments must be a JSON object",
            );
        };
        let original_name = target.original_name.clone();
        let timeout = self.call_timeout(&original_name, &arguments);
        let params = CallToolRequestParams::new(original_name).with_arguments(arguments);
        let cancel = self.cancel.read().expect("mcp cancel poisoned").clone();
        // Clone the peer handle and release the connection mutex before awaiting
        // so independent read-only calls on the same connection overlap. Shutdown
        // still closes the service; in-flight calls then fail cleanly.
        let peer = {
            let guard = self.connections[target.connection].running.lock().await;
            let Some(running) = guard.as_ref() else {
                return ToolResult::failure(
                    ToolErrorKind::Backend,
                    format!("MCP connection for {display_name:?} is not ready"),
                );
            };
            running.peer().clone()
        };
        let outcome = tokio::select! {
            result = peer.call_tool_once(params) => result,
            () = cancelled_watch(&cancel) => {
                return ToolResult::failure(ToolErrorKind::Cancelled, "turn cancelled during MCP call");
            }
            () = tokio::time::sleep(timeout) => {
                return ToolResult::failure(
                    ToolErrorKind::Timeout,
                    format!("MCP call {display_name:?} timed out after {timeout:?}"),
                );
            }
        };
        match outcome {
            Ok(rmcp::model::CallToolResponse::Complete(result)) => {
                normalize_call_tool_result(&target.original_name, result)
            }
            Ok(_) => ToolResult::failure(
                ToolErrorKind::Backend,
                format!("MCP call {display_name:?} returned an unsupported response"),
            ),
            Err(error) => ToolResult::failure(
                ToolErrorKind::Backend,
                format!("MCP call {display_name:?} failed: {error}"),
            ),
        }
    }

    /// Per-call round-trip bound: the configured manager timeout unless a
    /// bounded `ee_terminal_wait_long` request or a web-context/Browser Run
    /// tool needs longer than the base transport timeout.
    fn call_timeout(
        &self,
        original_name: &str,
        arguments: &serde_json::Map<String, Value>,
    ) -> Duration {
        if original_name == "ee_terminal_wait_long"
            && let Some(timeout_ms) = arguments.get("timeout_ms").and_then(Value::as_u64)
        {
            let wait = Duration::from_millis(timeout_ms.min(TERMINAL_WAIT_LONG_MAX_MS))
                .saturating_add(TERMINAL_WAIT_LONG_SLACK);
            return self.timeout.max(wait);
        }
        if crate::config::web_context_tool_name(original_name) {
            return self.timeout.max(crate::config::DEFAULT_WEB_CONTEXT_TIMEOUT);
        }
        self.timeout
    }

    /// Closes every connection: cancels the client services (whose cleanup
    /// disconnects ACP servers and kills stdio children) and sends explicit
    /// `mcp/disconnect` for ACP servers whose handshake failed. Idempotent and
    /// safe to call from any thread; run it when the session itself ends.
    pub(crate) async fn shutdown(&self) {
        if self.shutdown.swap(true, Ordering::SeqCst) {
            return;
        }
        for connection in &self.connections {
            let running = connection.running.lock().await.take();
            match running {
                Some(mut running) => {
                    // Service cleanup calls transport.close(), which sends
                    // `mcp/disconnect` for ACP servers.
                    let _ = tokio::time::timeout(
                        self.timeout,
                        running.close_with_timeout(self.timeout),
                    )
                    .await;
                }
                None => {
                    let connection_id = connection.acp.lock().expect("mcp acp id poisoned").take();
                    if let Some(connection_id) = connection_id {
                        self.disconnect_acp(&connection_id).await;
                    }
                }
            }
            connection.tools.lock().expect("mcp tools poisoned").clear();
            *connection.instructions.lock().expect("mcp instructions poisoned") = None;
        }
        self.dispatch.lock().expect("dispatch poisoned").clear();
    }
}

/// Appends a bounded, redacted stderr tail to a stdio discovery failure.
fn with_stdio_stderr(
    error: McpDiscoveryError,
    diagnostics: &Arc<StdMutex<ee_mcp::transport::BoundedDiagnostics>>,
    stdio: &McpServerStdio,
) -> McpDiscoveryError {
    let text = diagnostics.lock().expect("diagnostics poisoned").as_string();
    let mut text = text.trim().to_string();
    if text.is_empty() {
        return error;
    }
    for variable in stdio.env.iter().filter(|variable| variable.value.len() >= 4) {
        text = text.replace(variable.value.as_str(), "[redacted]");
    }
    const STDERR_TAIL_BYTES: usize = 2_048;
    if text.len() > STDERR_TAIL_BYTES {
        let mut start = text.len() - STDERR_TAIL_BYTES;
        while start < text.len() && !text.is_char_boundary(start) {
            start += 1;
        }
        text = text[start..].to_string();
    }
    let suffix = format!("; stderr: {text}");
    match error {
        McpDiscoveryError::Bridge(message) => McpDiscoveryError::Bridge(message + &suffix),
        McpDiscoveryError::Timeout(message) => McpDiscoveryError::Timeout(message + &suffix),
        McpDiscoveryError::Protocol(message) => McpDiscoveryError::Protocol(message + &suffix),
        McpDiscoveryError::Invalid(message) => McpDiscoveryError::Invalid(message + &suffix),
    }
}

#[cfg(test)]
#[path = "manager_tests.rs"]
mod tests;

/// Deterministic fake-server tests: fake ACP MCP host (scripted `mcp/*`
/// responder) and fake stdio server (`ee_mcp::fake` line actor).  No network,
/// no subprocesses.
#[cfg(all(feature = "test-utils", test))]
#[path = "fake_tests.rs"]
mod fake_server_tests;

#[cfg(all(feature = "test-utils", test))]
#[path = "fake_trust_tests.rs"]
mod fake_trust_tests;

#[cfg(all(feature = "test-utils", test))]
#[path = "concurrency_tests.rs"]
mod concurrency_tests;
