//! Connection-scoped MCP-over-ACP registry.
use ee_mcp::McpClientManager;

use super::*;

/// One logical MCP connection: the ee proxy serve loop or a host-mediated
/// external server.
pub(super) enum RegistryConnection {
    Proxy(Arc<LogicalConnection>),
    External(Arc<ExternalMcpConnection>),
}

impl RegistryConnection {
    fn close(&self) {
        match self {
            Self::Proxy(connection) => connection.close(),
            Self::External(connection) => connection.close(),
        }
    }
}

///
/// Created for every connection; *armed* (accepting `mcp/connect`) only when
/// the host was configured with the ee proxy enabled.  All state is
/// connection-scoped because the `mcp/*` wire methods carry no session id.
pub(crate) struct McpOverAcpRegistry {
    /// The ACP `McpServer::Acp` server id this connection advertises, when
    /// the ee proxy is enabled for it.
    server_id: Option<McpServerAcpId>,
    connections: Mutex<HashMap<McpConnectionId, Arc<RegistryConnection>>>,
    /// Host-mediated external MCP servers registered by session setup.
    external_servers: Mutex<HashMap<McpServerAcpId, ExternalMcpConfig>>,
    next_connection_id: AtomicU64,
    /// Proxy tool call executor (runs on the host runtime).
    jobs: mpsc::UnboundedSender<ProxyJob>,
    /// Agent stderr capture for the `ee_diagnostics` tool.
    process: Arc<Mutex<Option<AgentProcess>>>,
    /// Active host session threads for this agent connection. MCP wire calls
    /// contain no session id, so evidence retrieval must resolve only through
    /// this connection-owned map.
    threads: Arc<Mutex<HashMap<SessionId, Arc<ThreadShared>>>>,
    agent_id: String,
    proxy_discovery: bool,
    workspace_memory: Arc<WorkspaceMemoryHost>,
    tool_profile: EeProxyToolProfile,
    /// Long-lived external MCP client shared with the editor host, when one
    /// was injected. External servers registered here reuse it.
    external_pool: Mutex<Option<Arc<McpClientManager>>>,
}

impl McpOverAcpRegistry {
    /// Creates the registry; `enabled` arms MCP-over-ACP for this
    /// connection.  The executor task is spawned on the current runtime and
    /// exits when the connection drops the jobs sender.
    pub(crate) fn new(
        enabled: bool,
        agent_id: &str,
        handler: Arc<dyn ClientRequestHandler>,
        process: Arc<Mutex<Option<AgentProcess>>>,
        threads: Arc<Mutex<HashMap<SessionId, Arc<ThreadShared>>>>,
        workspace_memory: Arc<WorkspaceMemoryHost>,
        tool_profile: EeProxyToolProfile,
    ) -> Self {
        let handler_capabilities = handler.capabilities();
        let (jobs_tx, jobs_rx) = mpsc::unbounded_channel();
        if enabled {
            tokio::spawn(proxy_executor(handler, handler_capabilities, jobs_rx));
        } else {
            drop(jobs_rx);
        }
        let server_id = enabled.then(|| McpServerAcpId::new(format!("ee-mcp-proxy:{agent_id}")));
        Self {
            server_id,
            connections: Mutex::new(HashMap::new()),
            external_servers: Mutex::new(HashMap::new()),
            next_connection_id: AtomicU64::new(0),
            jobs: jobs_tx,
            process,
            threads,
            agent_id: agent_id.to_owned(),
            proxy_discovery: handler_capabilities.proxy_discovery,
            workspace_memory,
            tool_profile,
            external_pool: Mutex::new(None),
        }
    }

    /// Wires the shared external MCP client used by future `mcp/connect`
    /// calls. Kept separate so the constructor stays within the argument cap.
    pub(crate) fn with_external_pool(mut self, pool: Option<Arc<McpClientManager>>) -> Self {
        self.external_pool = Mutex::new(pool);
        self
    }

    /// Replaces the shared external MCP client used by future `mcp/connect`
    /// calls on this connection.
    pub(crate) fn set_external_pool(&self, pool: Option<Arc<McpClientManager>>) {
        *self.external_pool.lock().expect("external mcp pool poisoned") = pool;
    }

    /// The advertised ACP server id, when the proxy is armed.
    pub(crate) fn server_id(&self) -> Option<&McpServerAcpId> {
        self.server_id.as_ref()
    }

    /// Whether `server_id` is the ee proxy server this connection hosts.
    pub(super) fn is_our_server(&self, server_id: &McpServerAcpId) -> bool {
        self.server_id.as_ref().is_some_and(|ours| ours == server_id)
    }

    /// Registers (or replaces) one external MCP server for host-mediated
    /// proxying and returns the ACP server id the agent should be given.
    pub(crate) fn register_external_server(
        &self,
        name: &str,
        config: ee_mcp::McpServerConfig,
        trust_meta: Option<&serde_json::Map<String, serde_json::Value>>,
    ) -> McpServerAcpId {
        let server_id = McpServerAcpId::new(format!("ee-external:{}:{}", self.agent_id, name));
        self.external_servers.lock().expect("external mcp servers poisoned").insert(
            server_id.clone(),
            ExternalMcpConfig {
                name: name.to_string(),
                config,
                trust: external::ExternalTrust::from_meta(name, trust_meta),
            },
        );
        server_id
    }

    /// Whether an external server id is registered for mediation.
    fn external_server(&self, server_id: &McpServerAcpId) -> Option<ExternalMcpConfig> {
        let servers = self.external_servers.lock().expect("external mcp servers poisoned");
        let config = servers.get(server_id)?;
        Some(ExternalMcpConfig {
            name: config.name.clone(),
            config: config.config.clone(),
            trust: config.trust.clone(),
        })
    }

    /// Whether a logical connection with `connection_id` exists.
    pub(super) fn connection(
        &self,
        connection_id: &McpConnectionId,
    ) -> Option<Arc<RegistryConnection>> {
        self.connections.lock().expect("mcp connections poisoned").get(connection_id).cloned()
    }

    /// Handles `mcp/connect`: validates the server id and the agent's
    /// advertised capability, starts the rmcp serve thread for a fresh
    /// logical connection, and answers with the new connection id.
    ///
    /// Unknown server ids and connections for unadvertised capabilities fail
    /// closed with JSON-RPC invalid params.
    pub(crate) fn handle_connect(
        &self,
        request: ConnectMcpRequest,
        responder: Responder<ConnectMcpResponse>,
        supports_acp: bool,
    ) -> Result<(), RpcError> {
        if !supports_acp {
            return responder.respond_with_error(RpcError::invalid_params().data(
                serde_json::json!({ "reason": "agent did not advertise mcp_capabilities.acp" }),
            ));
        }
        if !self.is_our_server(&request.server_id) {
            let Some(config) = self.external_server(&request.server_id) else {
                return responder.respond_with_error(RpcError::invalid_params().data(
                    serde_json::json!({ "reason": "unknown MCP server id", "serverId": request.server_id }),
                ));
            };
            let connection_id = McpConnectionId::new(format!(
                "ee-external:{}:{}",
                config.name,
                self.next_connection_id.fetch_add(1, Ordering::Relaxed),
            ));
            let connection =
                Arc::new(RegistryConnection::External(Arc::new(ExternalMcpConnection::connect(
                    &config,
                    self.external_pool.lock().expect("external mcp pool poisoned").clone(),
                ))));
            self.connections
                .lock()
                .expect("mcp connections poisoned")
                .insert(connection_id.clone(), connection);
            return responder.respond(ConnectMcpResponse::new(connection_id));
        }

        let connection_id = McpConnectionId::new(format!(
            "ee-mcp:{}:{}",
            self.server_id.as_ref().expect("armed server id"),
            self.next_connection_id.fetch_add(1, Ordering::Relaxed),
        ));
        let (rx_tx, rx_rx) = mpsc::unbounded_channel::<RxJsonRpcMessage<RoleServer>>();
        let pending =
            Arc::new(Mutex::new(HashMap::<RequestId, oneshot::Sender<PendingReply>>::new()));
        let shutdown = CancellationToken::new();
        let connection = Arc::new(LogicalConnection::new(rx_tx, pending.clone(), shutdown.clone()));

        // The serve thread runs its own current_thread runtime. Proxy tool
        // calls await host-side approvals on blocking workers (see
        // `EeMcpProxy::call_tool`), so one pending approval never stalls
        // other MCP traffic on the connection.
        let backend = HostProxyBackend {
            jobs: self.jobs.clone(),
            process: self.process.clone(),
            threads: self.threads.clone(),
            agent_id: self.agent_id.clone(),
            scope: connection_id.to_string(),
            workspace_memory: self.workspace_memory.clone(),
            shutdown: shutdown.clone(),
            supported_tools: match self.tool_profile {
                EeProxyToolProfile::Full => (!self.proxy_discovery).then(Vec::new),
                EeProxyToolProfile::CriticReadOnly => Some(
                    ee_mcp::critic_read_only_tool_names(ee_mcp::ToolTransport::Acp)
                        .into_iter()
                        .map(str::to_string)
                        .collect(),
                ),
            },
        };
        let proxy = EeMcpProxy::new(Arc::new(backend));
        let transport = McpOverAcpTransport { rx: rx_rx, pending: pending.clone() };
        let thread_connection = connection.clone();
        let thread_name = format!("ee-mcp-over-acp:{}", connection_id);
        let log_connection_id = connection_id.to_string();
        let spawn_result = std::thread::Builder::new().name(thread_name).spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("mcp-over-acp serve runtime");
            runtime.block_on(async move {
                // `serve_server_with_ct` resolves after first-request
                // `server/discover` negotiation and returns running service;
                // await it so transport and rx channel stay alive until
                // connection cancellation or closure.
                match rmcp::service::serve_server_with_ct(proxy, transport, shutdown.clone()).await
                {
                    Ok(running) => {
                        let _ = running.waiting().await;
                    }
                    // rmcp rejects any inner message it reads before the
                    // lifecycle is selected (see `LifecycleGate`); surface it
                    // instead of closing the connection silently.
                    Err(error) => tracing::warn!(
                        connection_id = %log_connection_id,
                        ?error,
                        "mcp-over-acp serve loop failed to negotiate the inner MCP lifecycle"
                    ),
                }
                // Resolve any still-pending inner requests so awaiting
                // mcp/message responders never hang.
                thread_connection.close();
            });
        });
        if let Err(error) = spawn_result {
            return responder.respond_with_error(RpcError::internal_error().data(
                serde_json::json!({ "reason": format!("serve thread spawn failed: {error}") }),
            ));
        }
        self.connections
            .lock()
            .expect("mcp connections poisoned")
            .insert(connection_id.clone(), Arc::new(RegistryConnection::Proxy(connection)));
        responder.respond(ConnectMcpResponse::new(connection_id))
    }

    /// Handles an `mcp/message` request: forwards the inner MCP message into
    /// the logical connection's rmcp serve loop and answers with the inner
    /// response once rmcp produces it.
    ///
    /// Messages for unknown connections (including before `mcp/connect`),
    /// after disconnect, and oversized frames fail closed with invalid
    /// params; oversized frames also close the logical connection.
    pub(crate) fn handle_message(
        &self,
        request: MessageMcpRequest,
        responder: Responder<MessageMcpResponse>,
        cx: &ConnectionTo<AgentRole>,
        supports_acp: bool,
    ) -> Result<(), RpcError> {
        if !supports_acp {
            return responder.respond_with_error(RpcError::invalid_params().data(
                serde_json::json!({ "reason": "agent did not advertise mcp_capabilities.acp" }),
            ));
        }
        let Some(connection) = self.connection(&request.connection_id) else {
            return responder.respond_with_error(RpcError::invalid_params().data(
                serde_json::json!({
                    "reason": "unknown MCP connection (mcp/message before mcp/connect?)",
                    "connectionId": request.connection_id,
                }),
            ));
        };

        // Frame cap: the full `mcp/message` params payload the agent sent
        // (connection id + inner method + inner params), matching the stdio
        // proxy line cap.  Oversized frames fail closed and close the
        // logical connection (no partial parse).
        let frame = serde_json::json!({
            "connectionId": request.connection_id,
            "method": request.method,
            "params": request.params,
        });
        let frame_bytes = serde_json::to_string(&frame).map_or(0, |text| text.len());
        if frame_bytes > MCP_OVER_ACP_MAX_FRAME_BYTES {
            self.close_connection(&request.connection_id);
            return responder.respond_with_error(RpcError::invalid_params().data(
                serde_json::json!({
                    "reason": format!(
                        "mcp/message frame exceeds the {MCP_OVER_ACP_MAX_FRAME_BYTES}-byte cap"
                    ),
                    "connectionId": request.connection_id,
                }),
            ));
        }

        if let RegistryConnection::External(external) = connection.as_ref() {
            let method = request.method.clone();
            let params = request.params.clone().map(serde_json::Value::Object);
            let external = Arc::clone(external);
            let spawned = cx.spawn(async move {
                let value = match external.request(&method, params).await {
                    Ok(value) => value,
                    Err(reason) => {
                        return responder.respond_with_error(
                            RpcError::internal_error()
                                .data(serde_json::json!({ "reason": reason })),
                        );
                    }
                };
                match MessageMcpResponse::from_value(&method, value) {
                    Ok(response) => responder.respond(response),
                    Err(error) => responder.respond_with_error(error),
                }
            });
            if spawned.is_err() {
                tracing::debug!("external mcp/message responder dropped: connection closing");
            }
            return Ok(());
        }
        let RegistryConnection::Proxy(connection) = connection.as_ref() else {
            unreachable!("external connections returned above")
        };

        let inner_id = connection.next_inner_id.fetch_add(1, Ordering::Relaxed) + 1;
        let inner_message = serde_json::json!({
            "jsonrpc": "2.0",
            "id": inner_id,
            "method": request.method,
            "params": request.params,
        });
        let Ok(message) = serde_json::from_value::<RxJsonRpcMessage<RoleServer>>(inner_message)
        else {
            return responder.respond_with_error(RpcError::invalid_params().data(
                serde_json::json!({
                    "reason": "inner MCP message is not a valid request",
                    "connectionId": request.connection_id,
                }),
            ));
        };

        let (reply_tx, reply_rx) = oneshot::channel();
        connection
            .pending
            .lock()
            .expect("pending map poisoned")
            .insert(RequestId::Number(inner_id), reply_tx);
        if !connection.send_request(&request.method, message) {
            connection
                .pending
                .lock()
                .expect("pending map poisoned")
                .remove(&RequestId::Number(inner_id));
            self.close_connection(&request.connection_id);
            return responder.respond_with_error(RpcError::invalid_params().data(
                serde_json::json!({
                    "reason": "MCP connection is closed",
                    "connectionId": request.connection_id,
                }),
            ));
        }

        let spawned = cx.spawn(async move {
            let outcome = match reply_rx.await {
                Ok(PendingReply::Message(item)) => *item,
                Ok(PendingReply::Closed) | Err(_) => {
                    return responder.respond_with_error(
                        RpcError::request_cancelled()
                            .data(serde_json::json!({ "reason": "MCP connection closed" })),
                    );
                }
            };
            match outcome {
                TxServerMessage::Response(response) => {
                    let value = serde_json::to_value(response.result)
                        .map_err(RpcError::into_internal_error)?;
                    let response = MessageMcpResponse::from_value("mcp/message", value)?;
                    responder.respond(response)
                }
                TxServerMessage::Error(error) => responder.respond_with_error(RpcError::new(
                    error.error.code.0,
                    error.error.message.to_string(),
                )),
                _ => responder.respond_with_error(
                    RpcError::internal_error()
                        .data(serde_json::json!({ "reason": "unexpected inner MCP message" })),
                ),
            }
        });
        if spawned.is_err() {
            // Connection is shutting down; the responder dies with it.
            tracing::debug!("mcp/message responder dropped: connection closing");
        }
        Ok(())
    }

    /// Handles an `mcp/message` notification (for example,
    /// `notifications/cancelled`). Unknown connections are dropped with a
    /// debug log (notifications carry no response channel); oversized frames
    /// fail closed and close the logical connection, like requests.
    pub(crate) fn handle_notification(&self, notification: MessageMcpNotification) {
        let Some(connection) = self.connection(&notification.connection_id) else {
            tracing::debug!(
                connection_id = %notification.connection_id.0,
                "dropping mcp/message notification for unknown connection"
            );
            return;
        };
        // Enforce the frame cap before dispatching to any connection kind:
        // external forwarding must not become a bypass for oversized frames.
        let frame = serde_json::json!({
            "connectionId": notification.connection_id,
            "method": notification.method,
            "params": notification.params,
        });
        if serde_json::to_string(&frame).map_or(0, |text| text.len()) > MCP_OVER_ACP_MAX_FRAME_BYTES
        {
            tracing::warn!(
                connection_id = %notification.connection_id.0,
                "closing mcp-over-acp connection: notification exceeds the frame cap"
            );
            self.close_connection(&notification.connection_id);
            return;
        }
        if let RegistryConnection::External(external) = connection.as_ref() {
            let method = notification.method.clone();
            let params = notification.params.clone().map(serde_json::Value::Object);
            let external = Arc::clone(external);
            tokio::spawn(async move {
                if let Err(reason) = external.notify(&method, params).await {
                    tracing::warn!(%reason, "external mcp/proxy notification failed");
                }
            });
            return;
        }
        let RegistryConnection::Proxy(connection) = connection.as_ref() else {
            unreachable!("external connections returned above")
        };
        let inner = serde_json::json!({
            "jsonrpc": "2.0",
            "method": notification.method,
            "params": notification.params,
        });
        match serde_json::from_value::<RxJsonRpcMessage<RoleServer>>(inner) {
            Ok(message) => connection.send_notification(message),
            Err(error) => {
                tracing::warn!(?error, "dropping invalid inner MCP notification");
            }
        }
    }

    /// Handles `mcp/disconnect`: closes the logical connection and answers
    /// with an empty response.  Unknown connection ids fail closed with
    /// invalid params.
    pub(crate) fn handle_disconnect(
        &self,
        request: DisconnectMcpRequest,
        responder: Responder<DisconnectMcpResponse>,
    ) -> Result<(), RpcError> {
        let connection = self
            .connections
            .lock()
            .expect("mcp connections poisoned")
            .remove(&request.connection_id);
        let Some(connection) = connection else {
            return responder.respond_with_error(RpcError::invalid_params().data(
                serde_json::json!({
                    "reason": "unknown MCP connection",
                    "connectionId": request.connection_id,
                }),
            ));
        };
        connection.close();
        responder.respond(DisconnectMcpResponse::new())
    }

    /// Closes one logical connection (disconnect and fail-closed paths).
    pub(super) fn close_connection(&self, connection_id: &McpConnectionId) {
        if let Some(connection) =
            self.connections.lock().expect("mcp connections poisoned").remove(connection_id)
        {
            connection.close();
        }
    }

    /// Closes every logical connection when the agent connection ends, the
    /// last session closes, or the editor host shuts down; idempotent.
    pub(crate) fn close_all(&self) {
        let connections = {
            let mut guard = self.connections.lock().expect("mcp connections poisoned");
            guard.drain().map(|(_, connection)| connection).collect::<Vec<_>>()
        };
        for connection in connections {
            connection.close();
        }
    }
}
