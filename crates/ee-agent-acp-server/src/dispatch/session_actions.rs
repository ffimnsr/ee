//! `session/load|resume|fork|list|set_mode` handlers.

use super::*;

impl<P: AgentProvider> RequestDispatcher<P> {
    /// `session/load`: validates absolute paths, registers the session
    /// provisionally (so conversation-replay updates reach the client), and
    /// delegates to the provider.  The response is deferred: the provider
    /// streams the whole conversation as `session/update` notifications
    /// through its replay sink, then the queued `DeferredResponse` follows
    /// them in FIFO order (ACP v1 requires replay before the empty result).
    /// A failed load removes the provisional session.  v2 removed this
    /// method (`session/resume` + `replayFrom` replaces it), so v2
    /// connections fail closed with method-not-found.
    pub(super) async fn session_load(&self, params: Value) -> Result<DispatchOutcome, RpcError> {
        if self.negotiated.get() == Some(&ProtocolVersion::V2) {
            return Err(RpcError::method_not_found().data(serde_json::json!({
                "reason": "session/load was removed in ACP v2; use session/resume",
            })));
        }
        let request: LoadSessionRequest = parse_params(params)?;
        validate_absolute_paths(&request.cwd, &request.additional_directories)
            .map_err(|error| error.into_rpc_error())?;

        // A session that is already live is a duplicate (reconnecting
        // clients use `session/resume`); reject before any provider call.
        if self.sessions.contains(&request.session_id) {
            return Err(RpcError::internal_error().data(serde_json::json!({
                "reason": format!("session already registered: {}", request.session_id),
            })));
        }
        // Reserve the session for the load (like a prompt): concurrent
        // same-session loads/prompts are rejected, and shutdown/cancel can
        // await the bounded load task.
        let (cancel_tx, _cancel_rx) = watch::channel(false);
        let generation = self
            .active_prompts
            .start(&request.session_id, cancel_tx.clone())
            .map_err(|error| match error {
                ActivePromptError::AlreadyActive(session_id) => {
                    concurrent_prompt_error(&session_id)
                }
            })?;
        drop(cancel_tx);
        // Register provisionally so conversation-replay updates reach the
        // client; a failed load removes it again.
        self.register_session(ServerSession {
            session_id: request.session_id.clone(),
            cwd: Some(request.cwd.clone()),
            additional_directories: request.additional_directories.clone(),
            mcp_servers: request.mcp_servers.clone(),
            title: None,
            modes: None,
            config_options: Vec::new(),
            metadata: Value::Null,
        })?;
        let ctx = LoadSessionContext {
            session_id: request.session_id.clone(),
            cwd: request.cwd.clone(),
            additional_directories: request.additional_directories.clone(),
            mcp_servers: request.mcp_servers.clone(),
            metadata: request.meta.clone(),
            replay_sink: Some(UpdateSink::new(
                request.session_id.clone(),
                self.outbound_tx.clone(),
            )),
        };
        let provider = self.provider.clone();
        let config = self.config.clone();
        let sessions = self.sessions.clone();
        let active_prompts = self.active_prompts.clone();
        let outbound_tx = self.outbound_tx.clone();
        let request_id = self.request_id.clone();
        let session_id = request.session_id.clone();
        let join_session_id = session_id.clone();
        let join_request_id = request_id.clone();
        let attach_session_id = join_session_id.clone();
        let join = tokio::spawn(async move {
            let result: Result<Value, RpcError> = async {
                let init =
                    match tokio::time::timeout(config.request_timeout, provider.load_session(ctx))
                        .await
                    {
                        Ok(Ok(init)) => init,
                        Ok(Err(provider_error)) => {
                            sessions.remove(&session_id);
                            return Err(AcpServerError::Provider(provider_error).into_rpc_error());
                        }
                        Err(_) => {
                            sessions.remove(&session_id);
                            return Err(AcpServerError::RequestTimeout {
                                request_id: join_request_id,
                            }
                            .into_rpc_error());
                        }
                    };
                if let Err(error) = reject_invalid_provider_session_id(&init.session_id) {
                    sessions.remove(&session_id);
                    return Err(error);
                }
                // The provisional entry is replaced with the provider-resolved
                // session (title etc.); replay updates already streamed under
                // the same id.  A `session/close` racing the load removes the
                // entry; the load then leaves it gone.
                if let Some(mut resolved) = sessions.remove(&session_id) {
                    resolved.title = init.title.clone();
                    resolved.modes = init.modes.clone();
                    resolved.config_options = init.config_options.clone().unwrap_or_default();
                    resolved.metadata = Value::Null;
                    let _ = sessions.insert_new(resolved);
                }
                // Same command advertisement as `session/new`: restored
                // providers re-advertise their initial commands for the
                // loaded session; the update queues ahead of the deferred
                // response.
                if !init.commands.is_empty() {
                    let update = SessionUpdate::AvailableCommandsUpdate(
                        AvailableCommandsUpdate::new(init.commands),
                    );
                    let _ = outbound_tx.send(OutboundEvent::Update {
                        session_id: session_id.clone(),
                        update: Box::new(update),
                    });
                }
                if let Some(usage) = init.usage {
                    let _ = outbound_tx.send(OutboundEvent::Update {
                        session_id: session_id.clone(),
                        update: Box::new(SessionUpdate::UsageUpdate(usage)),
                    });
                }
                to_value(
                    LoadSessionResponse::new()
                        .modes(init.modes)
                        .config_options(init.config_options),
                )
            }
            .await;
            let _ = outbound_tx.send(OutboundEvent::DeferredResponse { request_id, result });
            active_prompts.remove(&join_session_id);
        });
        self.active_prompts.attach_join(&attach_session_id, generation, join);
        Ok(DispatchOutcome::Deferred)
    }

    /// `session/resume`: restores session context.  ACP v1 (and v2 without
    /// `replayFrom`) resumes with NO conversation replay; v2 with an explicit
    /// `replayFrom` cursor replays history as ordinary `session/update`
    /// notifications before the (deferred) response — unknown cursors are
    /// rejected rather than guessed.  The provider restores from its
    /// checkpoint store; the interrupted turn is then continued by the next
    /// `session/prompt` re-send via the provider's pending-checkpoint
    /// detection.  An already registered session (same-process reconnect) is
    /// reused.
    pub(super) async fn session_resume(&self, params: Value) -> Result<DispatchOutcome, RpcError> {
        let is_v2 = self.negotiated.get() == Some(&ProtocolVersion::V2);
        let wants_replay = params.get("replayFrom").is_some_and(|cursor| !cursor.is_null());
        if is_v2 && wants_replay {
            self.resume_with_replay_v2(params).await?;
            return Ok(DispatchOutcome::Deferred);
        }
        let request = resume_session_request(params, is_v2)?;
        validate_absolute_paths(&request.cwd, &request.additional_directories)
            .map_err(|error| error.into_rpc_error())?;

        let ctx = LoadSessionContext {
            session_id: request.session_id.clone(),
            cwd: request.cwd.clone(),
            additional_directories: request.additional_directories.clone(),
            mcp_servers: request.mcp_servers.clone(),
            metadata: request.meta.clone(),
            replay_sink: None,
        };
        let init = self.with_provider_timeout(self.provider.resume_session(ctx)).await?;
        reject_invalid_provider_session_id(&init.session_id)?;

        if !self.sessions.contains(&init.session_id) {
            self.register_session(ServerSession {
                session_id: init.session_id.clone(),
                cwd: Some(request.cwd.clone()),
                additional_directories: request.additional_directories.clone(),
                mcp_servers: request.mcp_servers.clone(),
                title: init.title.clone(),
                modes: init.modes.clone(),
                config_options: init.config_options.clone().unwrap_or_default(),
                metadata: Value::Null,
            })?;
        } else {
            // A live resume can refresh session-scoped MCP configuration
            // (for example after a host trust grant) without replaying history.
            self.sessions.set_mcp_servers(&init.session_id, request.mcp_servers.clone());
        }
        // Same command advertisement as `session/new`/`session/load`: the
        // resumed session re-advertises its available commands and usage.
        self.emit_available_commands(&init.session_id, init.commands.clone())?;
        self.emit_usage(&init.session_id, init.usage.clone())?;
        if is_v2 {
            let response = v2::ResumeSessionResponse::new().config_options(
                translate::translate_config_options(&init.config_options.unwrap_or_default()),
            );
            Ok(DispatchOutcome::Immediate(to_value(response)))
        } else {
            let response =
                ResumeSessionResponse::new().modes(init.modes).config_options(init.config_options);
            Ok(DispatchOutcome::Immediate(to_value(response)))
        }
    }

    /// v2 `session/resume` with `replayFrom`: validates the cursor, reserves
    /// the session for the bounded resume task, replays history through the
    /// replay sink as ordinary v2 updates, then completes with a deferred
    /// response (replay must arrive before the response, like v1
    /// `session/load`).  An already registered session is reused; a failed
    /// resume removes the provisional entry again.
    async fn resume_with_replay_v2(&self, params: Value) -> Result<(), RpcError> {
        let request: v2::ResumeSessionRequest = parse_params(params)?;
        if !matches!(request.replay_from, Some(v2::ReplayFrom::Start(_))) {
            return Err(RpcError::invalid_params().data(serde_json::json!({
                "reason": "unsupported replayFrom cursor; only the start cursor is understood",
            })));
        }
        let cwd = request.cwd.0.clone();
        let additional_directories =
            request.additional_directories.iter().map(|path| path.0.clone()).collect::<Vec<_>>();
        // The v2 session id newtype converts to the framework's v1-shaped id.
        let session_id = ee_agent_protocol::SessionId::new(request.session_id.0.to_string());
        validate_absolute_paths(&cwd, &additional_directories)
            .map_err(|error| error.into_rpc_error())?;

        let (cancel_tx, mut cancel_rx) = watch::channel(false);
        let generation = self.active_prompts.start(&session_id, cancel_tx.clone()).map_err(
            |error| match error {
                ActivePromptError::AlreadyActive(session_id) => {
                    concurrent_prompt_error(&session_id)
                }
            },
        )?;
        // Provisional registration so replayed updates reach the client; a
        // failed resume removes it again.  An already registered session
        // (same-process reconnect) stays and is refreshed on success.
        if !self.sessions.contains(&session_id) {
            self.register_session(ServerSession {
                session_id: session_id.clone(),
                cwd: Some(cwd.clone()),
                additional_directories: additional_directories.clone(),
                mcp_servers: v2_mcp_servers_to_v1(&request.mcp_servers),
                title: None,
                modes: None,
                config_options: Vec::new(),
                metadata: Value::Null,
            })?;
        }
        let ctx = LoadSessionContext {
            session_id: session_id.clone(),
            cwd: cwd.clone(),
            additional_directories: additional_directories.clone(),
            mcp_servers: v2_mcp_servers_to_v1(&request.mcp_servers),
            metadata: request.meta.clone(),
            replay_sink: Some(UpdateSink::new(session_id.clone(), self.outbound_tx.clone())),
        };
        // Deferred resume replay is cancellable by client `$/cancel_request`;
        // the same watch sender also wakes on shutdown/session cancel via
        // `ActivePrompts`.
        self.request_cancels.track(self.request_id.clone(), cancel_tx.clone());
        drop(cancel_tx);
        let provider = self.provider.clone();
        let sessions = self.sessions.clone();
        let active_prompts = self.active_prompts.clone();
        let request_cancels = self.request_cancels.clone();
        let outbound_tx = self.outbound_tx.clone();
        let request_id = self.request_id.clone();
        let request_timeout = self.config.request_timeout;
        let join_session_id = session_id.clone();
        let attach_session_id = session_id.clone();
        let join_request_id = request_id.clone();
        let cancel_key = request_id.clone();
        let join = tokio::spawn(async move {
            let result: Result<Value, RpcError> = tokio::select! {
                biased;
                () = crate::request_cancel::wait_until_cancelled(&mut cancel_rx) => {
                    sessions.remove(&session_id);
                    Err(RpcError::request_cancelled())
                }
                result = async {
                    let init =
                        match tokio::time::timeout(request_timeout, provider.resume_session(ctx))
                            .await
                        {
                            Ok(Ok(init)) => init,
                            Ok(Err(provider_error)) => {
                                sessions.remove(&session_id);
                                return Err(AcpServerError::Provider(provider_error)
                                    .into_rpc_error());
                            }
                            Err(_) => {
                                sessions.remove(&session_id);
                                return Err(AcpServerError::RequestTimeout {
                                    request_id: join_request_id,
                                }
                                .into_rpc_error());
                            }
                        };
                    if let Err(error) = reject_invalid_provider_session_id(&init.session_id) {
                        sessions.remove(&session_id);
                        return Err(error);
                    }
                    if let Some(mut resolved) = sessions.remove(&session_id) {
                        resolved.title = init.title.clone();
                        resolved.modes = init.modes.clone();
                        resolved.config_options = init.config_options.clone().unwrap_or_default();
                        resolved.metadata = Value::Null;
                        let _ = sessions.insert_new(resolved);
                    }
                    if !init.commands.is_empty() {
                        let update = SessionUpdate::AvailableCommandsUpdate(
                            AvailableCommandsUpdate::new(init.commands),
                        );
                        let _ = outbound_tx.send(OutboundEvent::Update {
                            session_id: session_id.clone(),
                            update: Box::new(update),
                        });
                    }
                    if let Some(usage) = init.usage {
                        let _ = outbound_tx.send(OutboundEvent::Update {
                            session_id: session_id.clone(),
                            update: Box::new(SessionUpdate::UsageUpdate(usage)),
                        });
                    }
                    to_value(v2::ResumeSessionResponse::new().config_options(
                        translate::translate_config_options(
                            &init.config_options.unwrap_or_default(),
                        ),
                    ))
                } => result,
            };
            request_cancels.finish(&cancel_key);
            let _ = outbound_tx.send(OutboundEvent::DeferredResponse { request_id, result });
            active_prompts.remove(&join_session_id);
        });
        self.active_prompts.attach_join(&attach_session_id, generation, join);
        Ok(())
    }

    /// `session/fork`: copies provider conversation state into a new session.
    /// The parent must be live and idle enough that its context is stable.
    pub(super) async fn session_fork(&self, params: Value) -> Result<Value, RpcError> {
        let is_v2 = self.is_v2();
        let context = if is_v2 {
            let request: v2::ForkSessionRequest = parse_params(params)?;
            let cwd = request.cwd.0.clone();
            let additional_directories = request
                .additional_directories
                .iter()
                .map(|path| path.0.clone())
                .collect::<Vec<_>>();
            validate_absolute_paths(&cwd, &additional_directories)
                .map_err(|error| error.into_rpc_error())?;
            ForkSessionContext {
                parent_session_id: SessionId::new(request.session_id.0.to_string()),
                cwd,
                additional_directories,
                mcp_servers: v2_mcp_servers_to_v1(&request.mcp_servers),
                metadata: request.meta.clone(),
            }
        } else {
            let request: ForkSessionRequest = parse_params(params)?;
            validate_absolute_paths(&request.cwd, &request.additional_directories)
                .map_err(|error| error.into_rpc_error())?;
            ForkSessionContext {
                parent_session_id: request.session_id.clone(),
                cwd: request.cwd.clone(),
                additional_directories: request.additional_directories.clone(),
                mcp_servers: request.mcp_servers.clone(),
                metadata: request.meta.clone(),
            }
        };
        if !self.sessions.contains(&context.parent_session_id) {
            return Err(
                AcpServerError::UnknownSession(context.parent_session_id.clone()).into_rpc_error()
            );
        }
        let init = self.with_provider_timeout(self.provider.fork_session(context.clone())).await?;
        reject_invalid_provider_session_id(&init.session_id)?;
        self.register_session(ServerSession {
            session_id: init.session_id.clone(),
            cwd: Some(context.cwd),
            additional_directories: context.additional_directories,
            mcp_servers: context.mcp_servers,
            title: init.title.clone(),
            modes: init.modes.clone(),
            config_options: init.config_options.clone().unwrap_or_default(),
            metadata: Value::Null,
        })?;
        self.emit_available_commands(&init.session_id, init.commands)?;
        self.emit_usage(&init.session_id, init.usage)?;
        if is_v2 {
            to_value(
                v2::ForkSessionResponse::new(v2::SessionId::new(init.session_id.0.to_string()))
                    .config_options(translate::translate_config_options(
                        &init.config_options.unwrap_or_default(),
                    )),
            )
        } else {
            to_value(
                ForkSessionResponse::new(init.session_id)
                    .modes(init.modes)
                    .config_options(init.config_options),
            )
        }
    }

    /// `session/list`: returns live sessions in stable order.  Cursors are
    /// treated as opaque (parsed, not interpreted); the server serves a
    /// single page, so `next_cursor` stays unset.
    pub(super) async fn session_list(&self, params: Value) -> Result<Value, RpcError> {
        if self.negotiated.get() == Some(&ProtocolVersion::V2) {
            let _request: v2::ListSessionsRequest = parse_params(params)?;
            let sessions = self
                .sessions
                .list()
                .into_iter()
                .filter_map(|session| {
                    let cwd = session.cwd?;
                    Some(
                        v2::SessionInfo::new(
                            v2::SessionId::new(session.session_id.0.to_string()),
                            cwd,
                        )
                        .additional_directories(
                            session.additional_directories.into_iter().map(v2::AbsolutePath::new),
                        )
                        .title(session.title),
                    )
                })
                .collect();
            return to_value(v2::ListSessionsResponse::new(sessions));
        }
        let _request: ListSessionsRequest = parse_params(params)?;
        let sessions = self
            .sessions
            .list()
            .into_iter()
            .filter_map(|session| {
                // `session/list` requires a cwd; sessions without one (not
                // produced by dispatch) are skipped.
                Some(
                    SessionInfo::new(session.session_id, session.cwd?)
                        .additional_directories(session.additional_directories)
                        .title(session.title),
                )
            })
            .collect();
        to_value(ListSessionsResponse::new(sessions))
    }

    /// `session/set_mode`: validates advertised state, applies the provider's
    /// mode behavior, then commits framework-owned session state.  v2
    /// removed modes (`session/set_config_option` replaces them), so v2
    /// connections fail closed with method-not-found.
    pub(super) async fn session_set_mode(&self, params: Value) -> Result<Value, RpcError> {
        if self.negotiated.get() == Some(&ProtocolVersion::V2) {
            return Err(RpcError::method_not_found().data(serde_json::json!({
                "reason": "session/set_mode was removed in ACP v2; use session/set_config_option",
            })));
        }
        let request: SetSessionModeRequest = parse_params(params)?;
        let Some(session) = self.sessions.get(&request.session_id) else {
            return Err(AcpServerError::UnknownSession(request.session_id).into_rpc_error());
        };
        let advertised = session.modes.is_some_and(|modes| {
            modes.available_modes.iter().any(|mode| mode.id == request.mode_id)
        });
        if !advertised {
            return Err(RpcError::invalid_params().data(serde_json::json!({
                "reason": "mode was not advertised for this session",
            })));
        }
        if self.active_prompts.contains(&request.session_id) {
            return Err(RpcError::invalid_params().data(serde_json::json!({
                "reason": "cannot change mode while a prompt or load is active",
            })));
        }
        self.with_provider_timeout(self.provider.set_mode(SetModeContext {
            session_id: request.session_id.clone(),
            mode_id: request.mode_id.clone(),
            metadata: request.meta.clone(),
        }))
        .await?;
        if !self.sessions.set_mode(&request.session_id, request.mode_id) {
            return Err(RpcError::internal_error().data(serde_json::json!({
                "reason": "session mode disappeared before provider change completed",
            })));
        }
        to_value(SetSessionModeResponse::new())
    }
}
