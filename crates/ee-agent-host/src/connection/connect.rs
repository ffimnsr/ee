use super::*;

use ee_agent_protocol::ConnectTo as _;

use super::driver::{driver_loop, implementation_to_v1};
use super::protocol::{
    build_client_builder, build_client_builder_v2, client_capabilities, client_capabilities_v2,
};

/// Non-option host stores threaded into one connection bootstrap.
struct ConnectionStores {
    process: Option<AgentProcess>,
    workspace_memory: Arc<WorkspaceMemoryHost>,
    permission_rules: Arc<PermissionRules>,
    acp_permission_decider: Option<Arc<dyn crate::permission::AcpPermissionDecider>>,
    read_only_modes: std::collections::BTreeSet<String>,
    mcp_pool: Option<Arc<ee_mcp::McpClientManager>>,
}

/// Caller-supplied connection bootstrap shared by the subprocess and fake
/// transport constructors.
#[derive(Clone)]
pub(crate) struct ConnectionBootstrap {
    pub(crate) agent_id: String,
    pub(crate) handler: Arc<dyn ClientRequestHandler>,
    pub(crate) events: mpsc::UnboundedSender<AgentEvent>,
    pub(crate) options: AgentConnectionOptions,
    pub(crate) workspace_memory: Arc<WorkspaceMemoryHost>,
    pub(crate) permission_rules: Arc<PermissionRules>,
    pub(crate) acp_permission_decider: Option<Arc<dyn crate::permission::AcpPermissionDecider>>,
    pub(crate) read_only_modes: std::collections::BTreeSet<String>,
    pub(crate) mcp_pool: Option<Arc<ee_mcp::McpClientManager>>,
}

/// Shared, one-shot command consumer for whichever protocol runner wins the
/// `Auto` negotiation.
///
/// The v2 runner never takes the receiver: a v1 answer discards that runner
/// before its handshake completes, so the surviving v1 runner installs the
/// single driver loop.
type CommandReceiver = Arc<Mutex<Option<mpsc::UnboundedReceiver<ConnectionCommand>>>>;

/// Per-connection bootstrap handed to a protocol runner.
///
/// Cloning is cheap and lets the `Auto` connector build a v1 and a v2 client
/// implementation from the same state; only one runner is ever polled to
/// completion.
#[derive(Clone)]
struct ConnectionRuntime {
    inner: Arc<AgentConnectionInner>,
    commands: CommandReceiver,
    shutdown: watch::Receiver<bool>,
    options: AgentConnectionOptions,
}

/// The two pieces produced before the transport exists.
struct ConnectionParts {
    connection: AgentConnection,
    runtime: ConnectionRuntime,
}

/// A subprocess transport that spawns the agent only when the connector
/// actually connects it.
///
/// The connector calls the factory again only when the negotiated v1 surface
/// cannot reuse the original connection; the fresh spawn replaces the shared
/// process slot, dropping (and therefore killing) the discarded child.
struct AgentProcessTransport {
    config: AgentProcessConfig,
    process: Arc<Mutex<Option<AgentProcess>>>,
    agent_id: String,
    events: mpsc::UnboundedSender<AgentEvent>,
}

impl ee_agent_protocol::ConnectTo<ClientRole> for AgentProcessTransport {
    async fn connect_to(
        self,
        client: impl ee_agent_protocol::ConnectTo<AgentRole>,
    ) -> ee_agent_protocol::Result<()> {
        let mut process = AgentProcess::spawn(&self.config)
            .await
            .map_err(|error| ee_agent_protocol::Error::internal_error().data(error.to_string()))?;
        let stderr = process.take_stderr();
        let stderr_state = process.stderr_state();
        spawn_stderr_reader(stderr, stderr_state, self.agent_id.clone(), self.events.clone());
        let stdin = process.take_stdin();
        let stdout = process.take_stdout();
        // Replacing the slot drops the previous child (kill-on-drop) before the
        // new transport starts serving the fallback connection.
        *self.process.lock().expect("process poisoned") = Some(process);
        let transport = ee_agent_protocol::ByteStreams::new(stdin.compat_write(), stdout.compat());
        ee_agent_protocol::ConnectTo::<ClientRole>::connect_to(transport, client).await
    }
}

/// Client component handed to the SDK protocol connector.
///
/// The connector supplies the already-spawned agent transport. Running the
/// typed builder directly against it means `main_fn` completion shuts the
/// builder connection down and drops the transport, so the connector can tear
/// down the agent process instead of waiting for its EOF.
type ProtocolRunnerFuture =
    futures::future::BoxFuture<'static, Result<(), ee_agent_protocol::Error>>;

struct ProtocolRunner {
    run:
        Box<dyn FnOnce(ee_agent_protocol::DynConnectTo<ClientRole>) -> ProtocolRunnerFuture + Send>,
}

impl ProtocolRunner {
    fn new<F>(run: F) -> Self
    where
        F: FnOnce(ee_agent_protocol::DynConnectTo<ClientRole>) -> ProtocolRunnerFuture
            + Send
            + 'static,
    {
        Self { run: Box::new(run) }
    }
}

impl ee_agent_protocol::ConnectTo<AgentRole> for ProtocolRunner {
    fn connect_to(
        self,
        client: impl ee_agent_protocol::ConnectTo<ClientRole>,
    ) -> impl Future<Output = ee_agent_protocol::Result<()>> + Send {
        (self.run)(ee_agent_protocol::DynConnectTo::new(client))
    }
}

impl AgentConnection {
    /// Spawns the agent subprocess and negotiates the ACP surface.
    ///
    /// With the default [`ProtocolPreference::Auto`], one `initialize` exchange
    /// negotiates the surface through the SDK's single-spawn protocol
    /// connector. Explicit `V1`/`V2` return after spawning; the connection is
    /// ready once [`Self::wait_ready`] resolves.
    ///
    /// # Errors
    ///
    /// Returns [`AgentError::SpawnFailed`] when the subprocess cannot start.
    pub async fn connect(
        agent_id: String,
        config: AgentProcessConfig,
        handler: Arc<dyn ClientRequestHandler>,
        events: mpsc::UnboundedSender<AgentEvent>,
        options: AgentConnectionOptions,
    ) -> Result<Self, AgentError> {
        let bootstrap = ConnectionBootstrap {
            agent_id,
            handler,
            events,
            options,
            workspace_memory: WorkspaceMemoryHost::disabled(),
            permission_rules: Arc::new(PermissionRules::default()),
            acp_permission_decider: None,
            read_only_modes: default_read_only_modes(),
            mcp_pool: None,
        };
        Self::connect_process_with_preference(config, bootstrap).await
    }

    pub(crate) async fn connect_with_workspace_memory_and_rules(
        config: AgentProcessConfig,
        bootstrap: ConnectionBootstrap,
    ) -> Result<Self, AgentError> {
        Self::connect_process_with_preference(config, bootstrap).await
    }

    /// Resolves [`ProtocolPreference`] for a subprocess connection.
    ///
    /// `Auto` hands the subprocess to the SDK's protocol connector: the
    /// connector owns the v2 `initialize` probe and the v1 fallback, reusing
    /// the already-spawned process whenever the v1 request is replay-safe.
    async fn connect_process_with_preference(
        config: AgentProcessConfig,
        bootstrap: ConnectionBootstrap,
    ) -> Result<Self, AgentError> {
        match bootstrap.options.protocol.requested() {
            Some(version) => Self::connect_process_once(config, bootstrap, version).await,
            None => Self::connect_process_auto(config, bootstrap),
        }
    }

    async fn connect_process_once(
        config: AgentProcessConfig,
        bootstrap: ConnectionBootstrap,
        protocol_version: ProtocolVersion,
    ) -> Result<Self, AgentError> {
        let ConnectionBootstrap {
            agent_id,
            handler,
            events,
            options,
            workspace_memory,
            permission_rules,
            acp_permission_decider,
            read_only_modes,
            mcp_pool,
        } = bootstrap;
        let mut process = AgentProcess::spawn(&config).await?;
        let stderr = process.take_stderr();
        let stderr_state = process.stderr_state();
        spawn_stderr_reader(stderr, stderr_state, agent_id.clone(), events.clone());
        // The host writes into the child's stdin and reads its stdout; both
        // directions are newline-delimited JSON-RPC.
        let transport = ee_agent_protocol::ByteStreams::new(
            process.take_stdin().compat_write(),
            process.take_stdout().compat(),
        );
        Self::start_connection(
            agent_id,
            ConnectionStores {
                process: Some(process),
                workspace_memory,
                permission_rules,
                acp_permission_decider,
                read_only_modes,
                mcp_pool,
            },
            handler,
            events,
            options,
            transport,
            protocol_version,
        )
    }

    fn connect_process_auto(
        config: AgentProcessConfig,
        bootstrap: ConnectionBootstrap,
    ) -> Result<Self, AgentError> {
        let ConnectionBootstrap {
            agent_id,
            handler,
            events,
            options,
            workspace_memory,
            permission_rules,
            acp_permission_decider,
            read_only_modes,
            mcp_pool,
        } = bootstrap;
        let parts = Self::build_connection(
            agent_id.clone(),
            ConnectionStores {
                process: None,
                workspace_memory,
                permission_rules,
                acp_permission_decider,
                read_only_modes,
                mcp_pool,
            },
            handler,
            events.clone(),
            options,
        );
        let process = parts.connection.inner.process.clone();
        let factory_agent_id = parts.connection.agent_id().to_string();
        let factory = move || AgentProcessTransport {
            config: config.clone(),
            process: process.clone(),
            agent_id: factory_agent_id.clone(),
            events: events.clone(),
        };
        Ok(Self::spawn_protocol_connector(parts, factory))
    }

    /// Connects over an injected transport instead of a subprocess (fake
    /// agent harness; test-utils only).
    ///
    /// Injected transports cannot be re-opened for a fallback, so `Auto`
    /// resolves to the stable v1 surface here.  Tests that need v2 pass
    /// `ProtocolPreference::V2` explicitly; manager fake-transport factories
    /// use [`Self::connect_with_transport_factory`] to exercise negotiation.
    #[cfg(feature = "test-utils")]
    pub fn connect_with_transport(
        agent_id: String,
        handler: Arc<dyn ClientRequestHandler>,
        events: mpsc::UnboundedSender<AgentEvent>,
        options: AgentConnectionOptions,
        transport: impl ee_agent_protocol::ConnectTo<ClientRole> + 'static,
    ) -> Result<Self, AgentError> {
        let protocol_version = options.protocol.requested().unwrap_or(ProtocolVersion::V1);
        Self::start_connection(
            agent_id,
            ConnectionStores {
                process: None,
                workspace_memory: WorkspaceMemoryHost::disabled(),
                permission_rules: Arc::new(PermissionRules::default()),
                acp_permission_decider: None,
                read_only_modes: default_read_only_modes(),
                mcp_pool: None,
            },
            handler,
            events,
            options,
            transport,
            protocol_version,
        )
    }

    #[cfg(feature = "test-utils")]
    pub(crate) fn connect_with_transport_and_workspace_memory(
        bootstrap: ConnectionBootstrap,
        transport: impl ee_agent_protocol::ConnectTo<ClientRole> + 'static,
    ) -> Result<Self, AgentError> {
        let protocol_version =
            bootstrap.options.protocol.requested().unwrap_or(ProtocolVersion::V1);
        let ConnectionBootstrap {
            agent_id,
            handler,
            events,
            options,
            workspace_memory,
            permission_rules,
            acp_permission_decider,
            read_only_modes,
            mcp_pool,
        } = bootstrap;
        Self::start_connection(
            agent_id,
            ConnectionStores {
                process: None,
                workspace_memory,
                permission_rules,
                acp_permission_decider,
                read_only_modes,
                mcp_pool,
            },
            handler,
            events,
            options,
            transport,
            protocol_version,
        )
    }

    /// Builds transports on demand so `Auto` negotiates through the single
    /// protocol connector over a fresh fake agent (test-utils only).
    #[cfg(feature = "test-utils")]
    pub(crate) async fn connect_with_transport_factory(
        bootstrap: ConnectionBootstrap,
        mut build: impl FnMut() -> crate::fake::FakeAgentTransport + Send + 'static,
    ) -> Result<Self, AgentError> {
        if bootstrap.options.protocol.requested().is_some() {
            return Self::connect_with_transport_and_workspace_memory(bootstrap, build());
        }
        let ConnectionBootstrap {
            agent_id,
            handler,
            events,
            options,
            workspace_memory,
            permission_rules,
            acp_permission_decider,
            read_only_modes,
            mcp_pool,
        } = bootstrap;
        let parts = Self::build_connection(
            agent_id,
            ConnectionStores {
                process: None,
                workspace_memory,
                permission_rules,
                acp_permission_decider,
                read_only_modes,
                mcp_pool,
            },
            handler,
            events,
            options,
        );
        Ok(Self::spawn_protocol_connector(parts, build))
    }

    /// Shared connection bootstrap: channels, state, handshake, driver.
    fn start_connection(
        agent_id: String,
        stores: ConnectionStores,
        handler: Arc<dyn ClientRequestHandler>,
        events: mpsc::UnboundedSender<AgentEvent>,
        options: AgentConnectionOptions,
        transport: impl ee_agent_protocol::ConnectTo<ClientRole> + 'static,
        protocol_version: ProtocolVersion,
    ) -> Result<Self, AgentError> {
        let is_v2 = match protocol_version {
            ProtocolVersion::V1 => false,
            ProtocolVersion::V2 => true,
            other => {
                return Err(AgentError::invalid_params(format!(
                    "unsupported protocol version for a host connection: {}",
                    other.as_u16()
                )));
            }
        };
        let parts = Self::build_connection(agent_id, stores, handler, events, options);
        let task_inner = parts.connection.inner.clone();
        let runtime = parts.runtime;
        tokio::spawn(async move {
            let result = if is_v2 {
                build_client_builder_v2(task_inner.clone())
                    .connect_with(transport, move |connection| runtime.run(connection, true))
                    .await
            } else {
                build_client_builder(task_inner.clone())
                    .connect_with(transport, move |connection| runtime.run(connection, false))
                    .await
            };
            finish_connection_task(task_inner, result);
        });
        Ok(parts.connection)
    }

    /// Spawns the SDK protocol connector with v2 and v1 client factories.
    ///
    /// Both factories share the same connection state; the connector selects
    /// the surviving runner after the first `initialize` response.
    fn spawn_protocol_connector<C>(
        parts: ConnectionParts,
        factory: impl FnMut() -> C + Send + 'static,
    ) -> Self
    where
        C: ee_agent_protocol::ConnectTo<ClientRole> + 'static,
    {
        let ConnectionParts { connection, runtime } = parts;
        let task_inner = connection.inner.clone();
        let v2_runtime = runtime.clone();
        let v1_runtime = runtime;
        let v2_inner = task_inner.clone();
        let v1_inner = task_inner.clone();
        // The extra duplex relay is deliberate: connecting the typed builder
        // straight to the connector's peer channel drops host notifications
        // (`session/cancel`, `$/cancel_request`) while requests still work.
        // Relaying through a Channel keeps both directions intact and lets the
        // builder future close the relay when its runner ends.
        let connector = ClientRole
            .protocol_connector()
            .with_v2(move || {
                let runtime = v2_runtime.clone();
                let builder = build_client_builder_v2(v2_inner.clone());
                ProtocolRunner::new(move |client| {
                    Box::pin(async move {
                        let (builder_side, inspector_side) = ee_agent_protocol::Channel::duplex();
                        let (agent_inspector_side, agent_side) =
                            ee_agent_protocol::Channel::duplex();
                        let builder_future = builder
                            .connect_with(builder_side, move |connection| {
                                runtime.run(connection, true)
                            });
                        let agent_future = client.connect_to(agent_side);
                        let bridge = ee_agent_protocol::ConnectTo::<AgentRole>::connect_to(
                            inspector_side,
                            agent_inspector_side,
                        );
                        futures::try_join!(builder_future, agent_future, bridge)?;
                        Ok(())
                    })
                })
            })
            .with_v1(move || {
                let runtime = v1_runtime.clone();
                let builder = build_client_builder(v1_inner.clone());
                ProtocolRunner::new(move |client| {
                    Box::pin(async move {
                        let (builder_side, inspector_side) = ee_agent_protocol::Channel::duplex();
                        let (agent_inspector_side, agent_side) =
                            ee_agent_protocol::Channel::duplex();
                        let builder_future = builder
                            .connect_with(builder_side, move |connection| {
                                runtime.run(connection, false)
                            });
                        let agent_future = client.connect_to(agent_side);
                        let bridge = ee_agent_protocol::ConnectTo::<AgentRole>::connect_to(
                            inspector_side,
                            agent_inspector_side,
                        );
                        futures::try_join!(builder_future, agent_future, bridge)?;
                        Ok(())
                    })
                })
            });
        tokio::spawn(async move {
            let result = connector.connect_to(factory).await;
            finish_connection_task(task_inner, result);
        });
        connection
    }

    fn build_connection(
        agent_id: String,
        stores: ConnectionStores,
        handler: Arc<dyn ClientRequestHandler>,
        events: mpsc::UnboundedSender<AgentEvent>,
        options: AgentConnectionOptions,
    ) -> ConnectionParts {
        let ConnectionStores {
            process,
            workspace_memory,
            permission_rules,
            acp_permission_decider,
            read_only_modes,
            mcp_pool,
        } = stores;
        let mcp_sandbox = options.mcp_sandbox.clone();
        let (commands_tx, commands_rx) = mpsc::unbounded_channel();
        let (state_tx, _state_rx) = watch::channel(AgentConnectionState::Starting);
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let handler_capabilities = handler.capabilities();
        let broker =
            PermissionBroker::with_rules_for_agent(permission_rules, Some(agent_id.clone()));
        broker.set_decider(acp_permission_decider);
        let process = Arc::new(Mutex::new(process));
        let threads = Arc::new(Mutex::new(HashMap::new()));
        let mcp = McpOverAcpRegistry::new(
            options.ee_proxy_enabled,
            &agent_id,
            handler.clone(),
            process.clone(),
            threads.clone(),
            workspace_memory.clone(),
            options.ee_proxy_tool_profile,
        )
        .with_external_pool(mcp_pool.clone());

        let inner = Arc::new(AgentConnectionInner {
            agent_id: agent_id.clone(),
            state: state_tx,
            commands: commands_tx,
            broker: broker.clone(),
            events: events.clone(),
            handler: handler.clone(),
            handler_capabilities,
            workspace_memory,
            process,
            threads,
            mcp,
            mcp_sandbox,
            read_only_modes,
            active_url_elicitations: Mutex::new(HashMap::new()),
            completed_url_elicitations: Mutex::new(HashSet::new()),
            pending_client_requests: Mutex::new(HashMap::new()),
            shutdown: shutdown_tx,
            closed_once: AtomicBool::new(false),
            negotiated_protocol_version: Mutex::new(None),
            v2_turn_ends: Mutex::new(HashMap::new()),
        });

        let runtime = ConnectionRuntime {
            inner: inner.clone(),
            commands: Arc::new(Mutex::new(Some(commands_rx))),
            shutdown: shutdown_rx,
            options,
        };
        ConnectionParts { connection: Self { agent_id, inner }, runtime }
    }
}

impl ConnectionRuntime {
    /// Runs the handshake, installs the session driver, and waits for
    /// shutdown or transport EOF.
    async fn run(self, connection: ConnectionTo<AgentRole>, is_v2: bool) -> Result<(), RpcError> {
        // The handshake serializes the typed response into a plain value
        // so one closure serves both version surfaces; the version-specific
        // parse happens after the timeout.
        let main_inner = self.inner.clone();
        let handshake = async {
            if is_v2 {
                let initialize = v2::InitializeRequest::new(
                    ProtocolVersion::V2,
                    v2::Implementation::new("ee", env!("CARGO_PKG_VERSION")).title("ee"),
                )
                .capabilities(client_capabilities_v2(&main_inner.handler_capabilities));
                match connection.send_request(initialize).block_task().await {
                    Ok(response) => {
                        serde_json::to_value(response).map_err(|_| RpcError::internal_error())
                    }
                    Err(error) => Err(error),
                }
            } else {
                let initialize = InitializeRequest::new(ProtocolVersion::V1)
                    .client_info(Implementation::new("ee", env!("CARGO_PKG_VERSION")).title("ee"))
                    .client_capabilities(client_capabilities(&main_inner.handler_capabilities));
                match connection.send_request(initialize).block_task().await {
                    Ok(response) => {
                        serde_json::to_value(response).map_err(|_| RpcError::internal_error())
                    }
                    Err(error) => Err(error),
                }
            }
        };
        match tokio::time::timeout(self.options.handshake_timeout, handshake).await {
            Ok(Ok(response_value)) => {
                if is_v2 {
                    let response: v2::InitializeResponse = serde_json::from_value(response_value)
                        .map_err(|error| {
                        RpcError::internal_error()
                            .data(format!("v2 initialize response did not parse: {error}"))
                    })?;
                    // v2 response: role-agnostic info + session-nested
                    // capabilities, converted to the v1-shaped state the
                    // rest of the host consumes.  The SDK compat layer
                    // already rejected a v1 answer before this point.
                    let info = implementation_to_v1(&response.info);
                    let mut capabilities = agent_capabilities_from_v2(&response.capabilities);
                    let auth_methods = response
                        .auth_methods
                        .iter()
                        .map(|method| {
                            ee_agent_protocol::AuthMethod::Agent(
                                ee_agent_protocol::AuthMethodAgent::new(
                                    ee_agent_protocol::AuthMethodId::new(
                                        method.method_id().0.to_string(),
                                    ),
                                    method.name(),
                                )
                                .description(method.description().map(str::to_string)),
                            )
                        })
                        .collect();
                    // v2 advertises login/logout through a non-empty
                    // `authMethods` list; the capability object itself has
                    // no logout marker like v1, so derive it from the list.
                    if !response.auth_methods.is_empty() {
                        capabilities.auth.logout =
                            Some(ee_agent_protocol::LogoutCapabilities::new());
                    }
                    *main_inner
                        .negotiated_protocol_version
                        .lock()
                        .expect("negotiated version poisoned") = Some(ProtocolVersion::V2);
                    main_inner.set_state(AgentConnectionState::Ready {
                        agent_info: Some(Box::new(info)),
                        agent_capabilities: Box::new(capabilities),
                        auth_methods,
                    });
                } else {
                    let response: InitializeResponse = serde_json::from_value(response_value)
                        .map_err(|error| {
                            RpcError::internal_error()
                                .data(format!("v1 initialize response did not parse: {error}"))
                        })?;
                    if response.protocol_version != ProtocolVersion::V1 {
                        let error = AgentError::UnsupportedProtocolVersion {
                            agent_id: main_inner.agent_id.clone(),
                            version: format!("{:?}", response.protocol_version),
                        };
                        main_inner.set_state(AgentConnectionState::Failed(error));
                        main_inner.notify_connection_closed(ConnectionCloseReason::Transport(
                            "unsupported protocol version".into(),
                        ));
                        return Ok(());
                    }
                    *main_inner
                        .negotiated_protocol_version
                        .lock()
                        .expect("negotiated version poisoned") = Some(ProtocolVersion::V1);
                    main_inner.set_state(AgentConnectionState::Ready {
                        agent_info: response.agent_info.map(Box::new),
                        agent_capabilities: Box::new(response.agent_capabilities),
                        auth_methods: response.auth_methods,
                    });
                }
            }
            Ok(Err(error)) => {
                main_inner.set_state(AgentConnectionState::Failed(AgentError::Rpc(error)));
                main_inner.notify_connection_closed(ConnectionCloseReason::Transport(
                    "initialize rejected".into(),
                ));
                return Ok(());
            }
            Err(_) => {
                let error = AgentError::HandshakeTimeout { agent_id: main_inner.agent_id.clone() };
                main_inner.set_state(AgentConnectionState::Failed(error));
                main_inner.notify_connection_closed(ConnectionCloseReason::Transport(
                    "handshake timed out".into(),
                ));
                return Ok(());
            }
        }

        // Only the surviving protocol runner installs the driver; the
        // discarded v2 runner never reaches this point.
        let Some(commands_rx) = self.commands.lock().expect("commands poisoned").take() else {
            return Ok(());
        };
        let (terminate_tx, terminate_rx) = watch::channel(false);
        let driver_connection = connection.clone();
        tokio::spawn(driver_loop(
            driver_connection,
            commands_rx,
            terminate_rx,
            main_inner.state.subscribe(),
            self.options.request_timeout,
            self.options.max_concurrent_prompts.max(1),
            main_inner.clone(),
            is_v2,
        ));

        let mut shutdown_rx = self.shutdown.clone();
        tokio::select! {
            _ = connection.incoming_closed() => {
                let reason = match main_inner.child_exit_status() {
                    Some(status) => ConnectionCloseReason::ChildExited { status: status.code() },
                    None => ConnectionCloseReason::Transport("agent stdout closed".into()),
                };
                main_inner.set_state(AgentConnectionState::Closed(reason.clone()));
                main_inner.notify_connection_closed(reason);
            }
            _ = shutdown_rx.changed() => {
                main_inner.set_state(AgentConnectionState::Closed(ConnectionCloseReason::Closed));
                main_inner.notify_connection_closed(ConnectionCloseReason::Closed);
            }
        }
        let _ = terminate_tx.send(true);
        Ok(())
    }
}

/// Settles the shared connection state after the SDK connection future
/// completes.
fn finish_connection_task(inner: Arc<AgentConnectionInner>, result: Result<(), RpcError>) {
    match result {
        Ok(()) => {
            // The runner already moved the state to Failed/Closed.
            let state = inner.state.borrow().clone();
            if matches!(state, AgentConnectionState::Ready { .. }) {
                inner.set_state(AgentConnectionState::Closed(ConnectionCloseReason::Closed));
                inner.notify_connection_closed(ConnectionCloseReason::Closed);
            }
        }
        Err(error) => {
            let state = AgentConnectionState::Failed(AgentError::Rpc(error));
            inner.set_state(state);
            inner.notify_connection_closed(ConnectionCloseReason::Transport(
                "connection failed".into(),
            ));
        }
    }
}
