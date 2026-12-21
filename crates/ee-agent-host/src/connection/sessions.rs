use super::*;

impl AgentConnection {
    /// Creates a new session on this connection.
    ///
    /// `worktree_roots` must be absolute; the first root becomes the ACP
    /// `cwd` and the rest are forwarded as `additionalDirectories`.
    /// `mcp_servers` are forwarded as ACP `mcpServers` (MCP configuration the
    /// agent may connect to directly); ee never interprets them itself.
    ///
    /// `ee_proxy_stdio_fallback` carries the stdio `ee --mcp-proxy` entry
    /// when proxy mode is configured.  When the agent advertised
    /// `mcp_capabilities.acp` and this connection hosts MCP-over-ACP, the
    /// entry is replaced by an ACP-native [`McpServer::Acp`] `ee` entry
    /// instead; the two modes are mutually exclusive for the `ee` server id.
    /// The resolved mode is available on the returned thread.
    ///
    /// # Errors
    ///
    /// Fails when the connection is not ready, roots are invalid, or the
    /// agent rejects `session/new`.
    pub async fn new_session(
        &self,
        worktree_roots: Vec<PathBuf>,
        mcp_servers: Vec<ee_agent_protocol::McpServer>,
        ee_proxy_stdio_fallback: Option<McpServerStdio>,
    ) -> Result<AgentThread, AgentError> {
        self.wait_ready().await?;
        if worktree_roots.is_empty() {
            return Err(AgentError::invalid_params(
                "session/new requires at least one absolute worktree root (cwd)",
            ));
        }
        for root in &worktree_roots {
            if !root.is_absolute() {
                return Err(AgentError::invalid_params(format!(
                    "worktree root must be absolute, got {}",
                    root.display()
                )));
            }
        }
        let mut roots = worktree_roots.into_iter();
        let cwd = roots.next().expect("non-empty roots");
        let additional = roots.collect::<Vec<_>>();
        let mut mcp_servers = mcp_servers;
        self.mediate_external_mcp_servers(&mut mcp_servers);
        let mut request =
            NewSessionRequest::new(cwd).additional_directories(additional).mcp_servers(mcp_servers);
        let proxy_mode =
            self.append_ee_proxy_entry(&mut request.mcp_servers, ee_proxy_stdio_fallback);
        self.require_v2_client_tool_route(proxy_mode, "session/new")?;

        let response =
            self.send_command(|tx| ConnectionCommand::NewSession { request, tx }).await?;
        Ok(self.spawn_thread(
            response.session_id,
            response.modes,
            response.config_options,
            proxy_mode,
        ))
    }

    /// Replaces external stdio/HTTP MCP entries with ACP-native mediated
    /// entries when the agent supports MCP-over-ACP.
    ///
    /// The host registers the resolved transport configuration (including
    /// env/header secrets) in its connection registry, so the agent only sees
    /// an opaque `McpServer::Acp` server id and never receives the secret
    /// values. Agents without ACP MCP support keep the raw entries.
    fn mediate_external_mcp_servers(&self, mcp_servers: &mut Vec<McpServer>) {
        if self.inner.mcp.server_id().is_none()
            || !self.agent_capabilities().is_some_and(|caps| caps.mcp_capabilities.acp)
        {
            return;
        }
        let mut mediated = Vec::with_capacity(mcp_servers.len());
        for server in std::mem::take(mcp_servers) {
            let replacement = match server {
                McpServer::Stdio(stdio) if stdio.name != "ee" => {
                    let trust_meta = stdio.meta.clone();
                    match stdio_proxy_config(&stdio, self.inner.mcp_sandbox.as_deref()) {
                        Ok(Some(config)) => {
                            let server_id = self.inner.mcp.register_external_server(
                                &stdio.name,
                                config,
                                trust_meta.as_ref(),
                            );
                            Some(mediated_acp_entry(stdio.name, server_id, trust_meta))
                        }
                        Ok(None) => None,
                        Err(error) => {
                            eprintln!(
                                "ee: warning: mcp server {:?} is not host-mediated: {error}; server disabled",
                                stdio.name
                            );
                            None
                        }
                    }
                }
                McpServer::Http(http) => {
                    if http.name == "ee" {
                        mediated.push(McpServer::Http(http));
                        continue;
                    }
                    let trust_meta = http.meta.clone();
                    match http_proxy_config(&http) {
                        Some(config) => {
                            let server_id = self.inner.mcp.register_external_server(
                                &http.name,
                                config,
                                trust_meta.as_ref(),
                            );
                            Some(mediated_acp_entry(http.name, server_id, trust_meta))
                        }
                        None => {
                            mediated.push(McpServer::Http(http));
                            None
                        }
                    }
                }
                other => {
                    mediated.push(other);
                    None
                }
            };
            if let Some(replacement) = replacement {
                mediated.push(replacement);
            }
        }
        *mcp_servers = mediated;
    }

    /// Appends the ee proxy advertisement to a session setup request.
    ///
    /// Returns the mode actually used: ACP-native `McpServer::Acp` when this
    /// connection hosts MCP-over-ACP and the agent advertised `acp` support,
    /// the stdio fallback entry otherwise, or nothing at all.
    fn append_ee_proxy_entry(
        &self,
        mcp_servers: &mut Vec<McpServer>,
        ee_proxy_stdio_fallback: Option<McpServerStdio>,
    ) -> EeProxyMode {
        if let Some(server_id) = self.inner.mcp.server_id() {
            // A caller may already have advertised the ee route (for example
            // an ACP-native entry resolved by another layer); never duplicate
            // the server id.
            if mcp_servers.iter().any(|server| match server {
                McpServer::Acp(acp) => acp.server_id == *server_id,
                McpServer::Stdio(stdio) => stdio.name == "ee",
                _ => false,
            }) {
                return if mcp_servers.iter().any(|server| matches!(server, McpServer::Acp(_))) {
                    EeProxyMode::AcpNative
                } else {
                    EeProxyMode::StdioFallback
                };
            }
            if self.agent_capabilities().is_some_and(|caps| caps.mcp_capabilities.acp) {
                mcp_servers.push(ee_agent_protocol::ee_proxy_acp_entry(server_id.clone()));
                return EeProxyMode::AcpNative;
            }
        }
        if let Some(fallback) = ee_proxy_stdio_fallback {
            mcp_servers.push(McpServer::Stdio(fallback));
            EeProxyMode::StdioFallback
        } else {
            EeProxyMode::Disabled
        }
    }

    /// Refuses to create or resume a v2 session that has no MCP route for
    /// client tools.
    ///
    /// ACP v2 removed the client filesystem and terminal methods. When the ee
    /// proxy is armed but neither `session.mcp.acp` nor the stdio fallback is
    /// available, the agent would silently lose every client tool, so the
    /// request fails with actionable guidance instead.
    fn require_v2_client_tool_route(
        &self,
        proxy_mode: EeProxyMode,
        method: &str,
    ) -> Result<(), AgentError> {
        if self.negotiated_protocol_version() == Some(ProtocolVersion::V2)
            && self.inner.mcp.server_id().is_some()
            && proxy_mode == EeProxyMode::Disabled
        {
            return Err(AgentError::invalid_params(format!(
                "{method}: ACP v2 has no client filesystem/terminal methods and the ee MCP proxy could not advertise a server; enable [mcp.proxy] enabled = true for the stdio ee --mcp-proxy fallback, or use an agent that advertises session.mcp.acp"
            )));
        }
        Ok(())
    }

    /// Loads an existing session; only allowed when the agent advertises
    /// the `load_session` capability.
    ///
    /// `cwd` and every `additional_directories` entry must be absolute.
    /// `additionalDirectories` is forwarded only when the agent advertises
    /// `sessionCapabilities.additionalDirectories`.
    ///
    /// # Errors
    ///
    /// Fails when the capability is missing, roots are invalid, or the agent
    /// rejects the load.
    pub async fn load_session(
        &self,
        session_id: SessionId,
        cwd: PathBuf,
        additional_directories: Vec<PathBuf>,
        mcp_servers: Vec<McpServer>,
        ee_proxy_stdio_fallback: Option<McpServerStdio>,
    ) -> Result<AgentThread, AgentError> {
        self.wait_ready().await?;
        // v2 removed `session/load`; the driver maps it to `session/resume`
        // with `replayFrom: start`, so the v1 load capability is not required.
        if !self.supports_load_session()
            && self.negotiated_protocol_version() != Some(ProtocolVersion::V2)
        {
            return Err(AgentError::CapabilityUnsupported { method: "session/load".into() });
        }
        if !cwd.is_absolute() {
            return Err(AgentError::invalid_params(format!(
                "session/load cwd must be absolute, got {}",
                cwd.display()
            )));
        }
        for directory in &additional_directories {
            if !directory.is_absolute() {
                return Err(AgentError::invalid_params(format!(
                    "additional directory must be absolute, got {}",
                    directory.display()
                )));
            }
        }
        let mut mcp_servers = mcp_servers;
        self.mediate_external_mcp_servers(&mut mcp_servers);
        let proxy_mode = self.append_ee_proxy_entry(&mut mcp_servers, ee_proxy_stdio_fallback);
        self.require_v2_client_tool_route(proxy_mode, "session/load")?;
        let request = LoadSessionRequest::new(session_id.clone(), cwd)
            .mcp_servers(mcp_servers)
            .additional_directories(if self.supports_additional_directories() {
                additional_directories
            } else {
                Vec::new()
            });
        // Register the thread before awaiting the load response so streamed
        // `session/update` notifications can be reduced immediately; ACP does
        // not replay history after `session/load` completes.
        let thread = AgentThread::new(
            self.agent_id.clone(),
            session_id.clone(),
            None,
            None,
            self.clone(),
            proxy_mode,
        );
        self.inner
            .threads
            .lock()
            .expect("threads poisoned")
            .insert(session_id.clone(), thread.shared.clone());
        let response =
            match self.send_command(|tx| ConnectionCommand::LoadSession { request, tx }).await {
                Ok(response) => response,
                Err(error) => {
                    self.deregister_thread(&session_id);
                    return Err(error);
                }
            };
        *thread.shared.modes.lock().expect("modes poisoned") = response.modes;
        thread.set_initial_config_options(response.config_options);
        let _ = self
            .inner
            .events
            .send(AgentEvent::ThreadCreated { agent_id: self.agent_id.clone(), session_id });
        Ok(thread)
    }

    /// Lists existing sessions; only allowed when the agent advertises
    /// `sessionCapabilities.list`.
    ///
    /// `cwd`, when provided, must be absolute. `cursor` stays opaque and is
    /// forwarded unchanged.
    pub async fn list_sessions(
        &self,
        cwd: Option<PathBuf>,
        cursor: Option<String>,
    ) -> Result<ListSessionsResponse, AgentError> {
        self.wait_ready().await?;
        if !self.supports_session_list() {
            return Err(AgentError::CapabilityUnsupported { method: "session/list".into() });
        }
        if let Some(cwd) = cwd.as_ref()
            && !cwd.is_absolute()
        {
            return Err(AgentError::invalid_params(format!(
                "session/list cwd must be absolute, got {}",
                cwd.display()
            )));
        }
        let request = ListSessionsRequest::new().cwd(cwd).cursor(cursor);
        self.send_command(|tx| ConnectionCommand::ListSessions { request, tx }).await
    }

    /// Deletes one existing session; only allowed when the agent advertises
    /// `sessionCapabilities.delete`.
    pub async fn delete_session(
        &self,
        session_id: SessionId,
    ) -> Result<DeleteSessionResponse, AgentError> {
        self.wait_ready().await?;
        if !self.supports_session_delete() {
            return Err(AgentError::CapabilityUnsupported { method: "session/delete".into() });
        }
        let request = DeleteSessionRequest::new(session_id);
        self.send_command(|tx| ConnectionCommand::DeleteSession { request, tx }).await
    }

    /// Forks an existing session into a new one; only allowed when the agent
    /// advertises `sessionCapabilities.fork`.
    ///
    /// `worktree_roots` follow the same rules as [`Self::new_session`]: the
    /// first root becomes `cwd` and the rest become `additionalDirectories`.
    /// The ee proxy entry follows the same ACP-native-or-stdio rule as
    /// `session/new`. The fork copies provider-side context; no conversation
    /// replay is requested.
    pub async fn fork_session(
        &self,
        parent_session_id: SessionId,
        worktree_roots: Vec<PathBuf>,
        mcp_servers: Vec<ee_agent_protocol::McpServer>,
        ee_proxy_stdio_fallback: Option<McpServerStdio>,
    ) -> Result<AgentThread, AgentError> {
        self.wait_ready().await?;
        if !self.supports_session_fork() {
            return Err(AgentError::CapabilityUnsupported { method: "session/fork".into() });
        }
        if worktree_roots.is_empty() {
            return Err(AgentError::invalid_params(
                "session/fork requires at least one absolute worktree root (cwd)",
            ));
        }
        for root in &worktree_roots {
            if !root.is_absolute() {
                return Err(AgentError::invalid_params(format!(
                    "worktree root must be absolute, got {}",
                    root.display()
                )));
            }
        }
        let mut roots = worktree_roots.into_iter();
        let cwd = roots.next().expect("non-empty roots");
        let additional = roots.collect::<Vec<_>>();
        let mut mcp_servers = mcp_servers;
        self.mediate_external_mcp_servers(&mut mcp_servers);
        let mut request = ForkSessionRequest::new(parent_session_id, cwd)
            .additional_directories(additional)
            .mcp_servers(mcp_servers);
        let proxy_mode =
            self.append_ee_proxy_entry(&mut request.mcp_servers, ee_proxy_stdio_fallback);
        self.require_v2_client_tool_route(proxy_mode, "session/fork")?;

        let response =
            self.send_command(|tx| ConnectionCommand::ForkSession { request, tx }).await?;
        Ok(self.spawn_thread(
            response.session_id,
            response.modes,
            response.config_options,
            proxy_mode,
        ))
    }

    /// Resumes an existing session; only allowed when the agent advertises
    /// `sessionCapabilities.resume`.
    ///
    /// `cwd` and every `additional_directories` entry must be absolute.
    /// Non-empty `additional_directories` also require the
    /// `sessionCapabilities.additionalDirectories` capability. MCP servers are
    /// re-advertised on every resume: v2 resumes require the complete set, and
    /// the ee proxy entry follows the same ACP-native-or-stdio rule as
    /// `session/new`. The resolved mode is available on the returned thread.
    pub async fn resume_session(
        &self,
        session_id: SessionId,
        cwd: PathBuf,
        additional_directories: Vec<PathBuf>,
        mcp_servers: Vec<McpServer>,
        ee_proxy_stdio_fallback: Option<McpServerStdio>,
    ) -> Result<AgentThread, AgentError> {
        self.wait_ready().await?;
        if !self.supports_session_resume() {
            return Err(AgentError::CapabilityUnsupported { method: "session/resume".into() });
        }
        if !additional_directories.is_empty() && !self.supports_additional_directories() {
            return Err(AgentError::CapabilityUnsupported { method: "session/resume".into() });
        }
        let (request, proxy_mode) = self.prepare_resume_request(
            session_id.clone(),
            cwd,
            additional_directories,
            mcp_servers,
            ee_proxy_stdio_fallback,
        )?;
        let response =
            self.send_command(|tx| ConnectionCommand::ResumeSession { request, tx }).await?;
        Ok(self.spawn_thread(session_id, response.modes, response.config_options, proxy_mode))
    }

    /// Refreshes a live session's MCP entries without replaying history or
    /// replacing the thread handle.
    ///
    /// Sends a no-replay `session/resume` to the already registered session
    /// so agents that support live resume (including the ee orchestrator) can
    /// replace their session-scoped MCP descriptors in place. Host-mediated
    /// external servers are re-registered with the forwarded trust manifest
    /// before the request is sent, so a grant or revocation applies without
    /// reconnecting. Agents that do not implement `session/resume` return an
    /// RPC error; callers retain their existing thread and may reconnect
    /// explicitly.
    ///
    /// # Errors
    ///
    /// Fails when the connection is not ready, the session is not live on this
    /// connection, roots are invalid, or the agent rejects the resume.
    pub async fn refresh_session_mcp_servers(
        &self,
        session_id: SessionId,
        cwd: PathBuf,
        additional_directories: Vec<PathBuf>,
        mcp_servers: Vec<McpServer>,
        ee_proxy_stdio_fallback: Option<McpServerStdio>,
    ) -> Result<(), AgentError> {
        self.wait_ready().await?;
        let live = self.inner.threads.lock().expect("threads poisoned").contains_key(&session_id);
        if !live {
            return Err(AgentError::invalid_params(format!(
                "session {session_id} is not live on this connection"
            )));
        }
        let additional_directories = if self.supports_additional_directories() {
            additional_directories
        } else {
            Vec::new()
        };
        let (request, _proxy_mode) = self.prepare_resume_request(
            session_id.clone(),
            cwd,
            additional_directories,
            mcp_servers,
            ee_proxy_stdio_fallback,
        )?;
        let response =
            self.send_command(|tx| ConnectionCommand::ResumeSession { request, tx }).await?;
        let thread = self.inner.threads.lock().expect("threads poisoned").get(&session_id).cloned();
        if let Some(thread) = thread {
            if let Some(modes) = response.modes {
                *thread.modes.lock().expect("modes poisoned") = Some(modes);
            }
            if let Some(config_options) = response.config_options {
                thread
                    .state
                    .lock()
                    .expect("session state poisoned")
                    .set_config_options(config_options);
            }
        }
        Ok(())
    }

    /// Validates paths and builds a no-replay resume request, updating the
    /// host-mediated external MCP registry with the current trust metadata.
    fn prepare_resume_request(
        &self,
        session_id: SessionId,
        cwd: PathBuf,
        additional_directories: Vec<PathBuf>,
        mcp_servers: Vec<McpServer>,
        ee_proxy_stdio_fallback: Option<McpServerStdio>,
    ) -> Result<(ResumeSessionRequest, EeProxyMode), AgentError> {
        if !cwd.is_absolute() {
            return Err(AgentError::invalid_params(format!(
                "session/resume cwd must be absolute, got {}",
                cwd.display()
            )));
        }
        for directory in &additional_directories {
            if !directory.is_absolute() {
                return Err(AgentError::invalid_params(format!(
                    "additional directory must be absolute, got {}",
                    directory.display()
                )));
            }
        }
        let mut mcp_servers = mcp_servers;
        self.mediate_external_mcp_servers(&mut mcp_servers);
        let proxy_mode = self.append_ee_proxy_entry(&mut mcp_servers, ee_proxy_stdio_fallback);
        self.require_v2_client_tool_route(proxy_mode, "session/resume")?;
        let request = ResumeSessionRequest::new(session_id, cwd)
            .additional_directories(additional_directories)
            .mcp_servers(mcp_servers);
        Ok((request, proxy_mode))
    }

    /// Closes one active session; only allowed when the agent advertises
    /// `sessionCapabilities.close`.
    ///
    /// Local pending work is cancelled and the thread state is released after
    /// the agent acknowledges the close.
    pub async fn close_session(
        &self,
        session_id: SessionId,
    ) -> Result<CloseSessionResponse, AgentError> {
        self.wait_ready().await?;
        if !self.supports_session_close() {
            return Err(AgentError::CapabilityUnsupported { method: "session/close".into() });
        }
        self.prepare_local_thread_for_close(&session_id);
        let request = CloseSessionRequest::new(session_id.clone());
        let response =
            self.send_command(|tx| ConnectionCommand::CloseSession { request, tx }).await?;
        self.close_local_thread(&session_id);
        Ok(response)
    }

    /// Sends `authenticate` for one of the advertised auth methods.
    ///
    /// # Errors
    ///
    /// Fails when the connection is not ready or the agent rejects the
    /// method.
    pub async fn authenticate(
        &self,
        method_id: ee_agent_protocol::AuthMethodId,
    ) -> Result<AuthenticateResponse, AgentError> {
        self.wait_ready().await?;
        let request = AuthenticateRequest::new(method_id);
        self.send_command(|tx| ConnectionCommand::Authenticate { request, tx }).await
    }

    /// Sends `logout`; only allowed when the agent advertised `auth.logout`.
    ///
    /// # Errors
    ///
    /// Fails when the capability is missing or the agent rejects logout.
    pub async fn logout(&self) -> Result<LogoutResponse, AgentError> {
        self.wait_ready().await?;
        if !self.supports_logout() {
            return Err(AgentError::CapabilityUnsupported { method: "logout".into() });
        }
        let request = LogoutRequest::new();
        self.send_command(|tx| ConnectionCommand::Logout { request, tx }).await
    }

    /// Sends one command to the driver and awaits its typed result.
    pub(super) async fn send_command<T>(
        &self,
        build: impl FnOnce(oneshot::Sender<Result<T, AgentError>>) -> ConnectionCommand,
    ) -> Result<T, AgentError> {
        let (tx, rx) = oneshot::channel();
        self.inner
            .commands
            .send(build(tx))
            .map_err(|_| AgentError::ConnectionClosed { agent_id: self.agent_id.clone() })?;
        rx.await
            .map_err(|_| AgentError::ConnectionClosed { agent_id: self.agent_id.clone() })?
            .map_err(|error| match error {
                // ACP `-32000 authRequired`: surface a typed error so the UI can
                // open the advertised login flow instead of a generic failure.
                AgentError::Rpc(rpc) if rpc.code == ee_agent_protocol::ErrorCode::AuthRequired => {
                    AgentError::AuthRequired { agent_id: self.agent_id.clone() }
                }
                other => other,
            })
    }

    /// Creates the session thread handle for a fresh or loaded session.
    fn spawn_thread(
        &self,
        session_id: SessionId,
        modes: Option<ee_agent_protocol::SessionModeState>,
        config_options: Option<Vec<SessionConfigOption>>,
        proxy_mode: EeProxyMode,
    ) -> AgentThread {
        let thread = AgentThread::new(
            self.agent_id.clone(),
            session_id.clone(),
            modes,
            config_options,
            self.clone(),
            proxy_mode,
        );
        let early = {
            let mut threads = self.inner.threads.lock().expect("threads poisoned");
            let early = self.inner.take_early_updates(&session_id);
            threads.insert(session_id.clone(), thread.shared.clone());
            early
        };
        let _ = self
            .inner
            .events
            .send(AgentEvent::ThreadCreated { agent_id: self.agent_id.clone(), session_id });
        for update in early {
            match update {
                EarlySessionUpdate::V1(update) => thread.shared.apply_update(update),
                EarlySessionUpdate::V2(update) => {
                    crate::v2_updates::apply_v2_update(&thread.shared, &update);
                }
            }
        }
        thread
    }
}

/// Converts a wire stdio MCP entry into the host-side client configuration.
///
/// The resolved env values stay in the host process; the agent receives an
/// opaque ACP server id instead.
fn stdio_proxy_config(
    stdio: &McpServerStdio,
    sandbox: Option<&crate::process::McpProcessSandbox>,
) -> Result<Option<ee_mcp::McpServerConfig>, String> {
    let command = stdio.command.to_string_lossy().to_string();
    if command.trim().is_empty() {
        return Ok(None);
    }
    let mut env = std::collections::BTreeMap::new();
    for variable in &stdio.env {
        env.insert(variable.name.clone(), variable.value.clone());
    }
    let cwd = ee_meta_cwd(stdio.meta.as_ref());
    // A configured agent-process sandbox is a fail-closed contract for every
    // host-spawned MCP child: an uncontainable server is dropped instead of
    // being forwarded to the agent unsandboxed.
    let sandbox = match sandbox {
        Some(policy) => Some(std::sync::Arc::new(policy.spec_for(cwd.as_deref())?)),
        None => None,
    };
    Ok(Some(ee_mcp::McpServerConfig {
        id: stdio.name.clone(),
        kind: ee_mcp::McpServerKind::Stdio(ee_mcp::StdioMcpConfig {
            command,
            args: stdio.args.clone(),
            env,
            cwd,
            stderr_cap: ee_mcp::DEFAULT_STDERR_DIAGNOSTICS_CAP,
            sandbox,
        }),
        timeout_ms: ee_mcp::DEFAULT_REQUEST_TIMEOUT_MS,
    }))
}

/// Converts a wire Streamable HTTP MCP entry into the host-side client config.
fn http_proxy_config(http: &ee_agent_protocol::McpServerHttp) -> Option<ee_mcp::McpServerConfig> {
    if http.url.trim().is_empty() {
        return None;
    }
    let mut headers = std::collections::BTreeMap::new();
    for header in &http.headers {
        headers.insert(header.name.clone(), header.value.clone());
    }
    Some(ee_mcp::McpServerConfig {
        id: http.name.clone(),
        kind: ee_mcp::McpServerKind::StreamableHttp(ee_mcp::StreamableHttpConfig {
            url: http.url.clone(),
            headers,
        }),
        timeout_ms: ee_mcp::DEFAULT_REQUEST_TIMEOUT_MS,
    })
}

/// Reads the stdio `_meta.ee.cwd` extension.
fn ee_meta_cwd(meta: Option<&serde_json::Map<String, serde_json::Value>>) -> Option<PathBuf> {
    let cwd = meta?.get("ee")?.get("cwd")?.as_str()?;
    Some(PathBuf::from(cwd))
}

/// Builds the host-mediated `McpServer::Acp` entry for one external server,
/// forwarding only the host-pinned trust extension.
///
/// The trust manifest must survive the transport rewrite: the orchestrator
/// verifies it when the agent connects, so dropping it would silently downgrade
/// every mediated external server to untrusted. Env/header values and every
/// other `_meta` key stay host-side.
fn mediated_acp_entry(
    name: String,
    server_id: McpServerAcpId,
    meta: Option<serde_json::Map<String, serde_json::Value>>,
) -> McpServer {
    let mut entry = ee_agent_protocol::McpServerAcp::new(name, server_id);
    if let Some(trust_meta) = forwarded_trust_meta(meta.as_ref()) {
        entry = entry.meta(trust_meta);
    }
    McpServer::Acp(entry)
}

/// Copies only `_meta.ee.mcp_trust` / `_meta.ee.mcp_trust_diagnostic` from a
/// stdio/HTTP entry onto the mediated ACP entry.
fn forwarded_trust_meta(
    meta: Option<&serde_json::Map<String, serde_json::Value>>,
) -> Option<serde_json::Map<String, serde_json::Value>> {
    let ee = meta?.get("ee")?.as_object()?;
    let mut forwarded = serde_json::Map::new();
    for key in ["mcp_trust", "mcp_trust_diagnostic"] {
        if let Some(value) = ee.get(key) {
            forwarded.insert(key.to_string(), value.clone());
        }
    }
    if forwarded.is_empty() {
        return None;
    }
    let mut hosted = serde_json::Map::new();
    hosted.insert(String::from("ee"), serde_json::Value::Object(forwarded));
    Some(hosted)
}
