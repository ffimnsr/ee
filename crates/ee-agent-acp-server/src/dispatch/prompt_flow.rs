//! `session/prompt|cancel|close|delete|set_model` handlers.

use super::*;

impl<P: AgentProvider> RequestDispatcher<P> {
    /// `session/prompt`: starts a cancellable prompt task for the session, or
    /// delivers it to the running turn's inbox.
    ///
    /// Unknown sessions are rejected before any provider call.  When a turn
    /// is running, the optional `delivery` field (default `steer`) decides
    /// whether the prompt joins that turn or waits for it to settle.  The v1
    /// response is deferred: the task streams updates through the FIFO
    /// outbound channel and completes it with the prompt result, so updates
    /// arrive before the response.
    pub(super) async fn session_prompt(&self, params: Value) -> Result<DispatchOutcome, RpcError> {
        let delivery = PromptDelivery::from_prompt_params(&params).map_err(|reason| {
            RpcError::invalid_params().data(serde_json::json!({ "reason": reason }))
        })?;
        let request: PromptRequest = parse_params(params)?;
        if self.negotiated.get() == Some(&ProtocolVersion::V2) {
            return self.prompt_v2(request, delivery).await;
        }

        // Reject unknown sessions before registering or invoking anything.
        let sink = self.update_sink_for(&request.session_id).map_err(unknown_session_error)?;
        self.deliver_or_start_v1(request, delivery, sink)
    }

    /// v1 prompt routing: idle sessions start normally, active sessions route
    /// through the bounded inbox.
    fn deliver_or_start_v1(
        &self,
        request: PromptRequest,
        delivery: PromptDelivery,
        sink: UpdateSink,
    ) -> Result<DispatchOutcome, RpcError> {
        let session_id = request.session_id.clone();
        match self.inbox.deliver(
            &session_id,
            self.request_id.clone(),
            delivery,
            request.prompt.clone(),
            request.meta.clone(),
        ) {
            DeliveryOutcome::Steered | DeliveryOutcome::Queued { .. } => {
                Ok(DispatchOutcome::Deferred)
            }
            DeliveryOutcome::Idle => self.start_prompt_v1(request, delivery, sink),
            DeliveryOutcome::Full | DeliveryOutcome::Disabled => {
                Err(concurrent_prompt_error(&session_id))
            }
        }
    }

    /// Reserves the session and spawns one v1 prompt.  A start race is
    /// re-routed through the inbox with the caller's delivery choice.
    fn start_prompt_v1(
        &self,
        request: PromptRequest,
        delivery: PromptDelivery,
        _sink: UpdateSink,
    ) -> Result<DispatchOutcome, RpcError> {
        let session_id = request.session_id.clone();
        let (cancel_tx, cancel_rx) = watch::channel(false);
        match self.active_prompts.start(&session_id, cancel_tx) {
            Ok(generation) => {
                let steer = self.inbox.enabled().then(|| self.inbox.begin(&session_id));
                let ctx = prompt_context(session_id.clone(), request, steer);
                let join = self.runner.start(self.request_id.clone(), ctx, cancel_rx);
                self.active_prompts.attach_join(&session_id, generation, join);
                Ok(DispatchOutcome::Deferred)
            }
            Err(ActivePromptError::AlreadyActive(_)) => match self.inbox.deliver(
                &session_id,
                self.request_id.clone(),
                delivery,
                request.prompt,
                request.meta,
            ) {
                DeliveryOutcome::Steered | DeliveryOutcome::Queued { .. } => {
                    Ok(DispatchOutcome::Deferred)
                }
                _ => Err(concurrent_prompt_error(&session_id)),
            },
        }
    }

    /// v2 `session/prompt`: accepts the prompt, acknowledges insertion with
    /// the agent-owned `messageId`, and reports foreground progress through
    /// `state_update` notifications instead of the response (the response no
    /// longer ends the turn).
    ///
    /// The user_message acknowledgment and the running state are queued
    /// before the ack; the spec allows updates to arrive before or after the
    /// response, so no ordering constraint exists.  Turn completion is
    /// reported by the run loop as an idle `state_update` once the provider
    /// resolves.
    async fn prompt_v2(
        &self,
        request: PromptRequest,
        delivery: PromptDelivery,
    ) -> Result<DispatchOutcome, RpcError> {
        let session_id = request.session_id.clone();
        self.update_sink_for(&session_id).map_err(unknown_session_error)?;

        // The agent owns message identity in v2: this id anchors the
        // acknowledgment response, the user_message update, and every chunk
        // the provider streams for this message.
        let message_id =
            self.message_ids.lock().expect("message id generator lock poisoned").next_id();
        let user_prompt = request.prompt.clone();
        let emit_user_message = |session_id: &SessionId| {
            let _ = self.outbound_tx.send(OutboundEvent::UpdateV2 {
                session_id: session_id.clone(),
                update: Box::new(translate::user_message_update(&message_id, &user_prompt)),
            });
        };

        // Check inbox capacity/steering BEFORE emitting any foreground update:
        // a rejected prompt must not leave a phantom user/running pair.
        match self.inbox.deliver(
            &session_id,
            self.request_id.clone(),
            delivery,
            request.prompt.clone(),
            request.meta.clone(),
        ) {
            DeliveryOutcome::Steered | DeliveryOutcome::Queued { .. } => {
                emit_user_message(&session_id);
                return Ok(DispatchOutcome::Immediate(to_value(v2::PromptResponse::new(
                    message_id.0.clone(),
                ))));
            }
            DeliveryOutcome::Idle => {}
            DeliveryOutcome::Full | DeliveryOutcome::Disabled => {
                return Err(concurrent_prompt_error(&session_id));
            }
        }

        let (cancel_tx, cancel_rx) = watch::channel(false);
        match self.active_prompts.start(&session_id, cancel_tx) {
            Ok(generation) => {
                emit_user_message(&session_id);
                let _ = self.outbound_tx.send(OutboundEvent::UpdateV2 {
                    session_id: session_id.clone(),
                    update: Box::new(translate::state_running()),
                });
                let steer = self.inbox.enabled().then(|| self.inbox.begin(&session_id));
                let ctx = prompt_context(session_id.clone(), request, steer);
                let join = self.runner.start(self.request_id.clone(), ctx, cancel_rx);
                self.active_prompts.attach_join(&session_id, generation, join);
            }
            Err(ActivePromptError::AlreadyActive(_)) => {
                match self.inbox.deliver(
                    &session_id,
                    self.request_id.clone(),
                    delivery,
                    request.prompt,
                    request.meta,
                ) {
                    DeliveryOutcome::Steered | DeliveryOutcome::Queued { .. } => {
                        emit_user_message(&session_id);
                    }
                    _ => return Err(concurrent_prompt_error(&session_id)),
                }
            }
        }

        // SDK >= 2.1 typed `v2::PromptResponse` carries the required,
        // non-null `messageId`; the acknowledgment answers with the same
        // agent-owned id the user_message update and streamed chunks use.
        Ok(DispatchOutcome::Immediate(to_value(v2::PromptResponse::new(message_id.0.clone()))))
    }

    /// `session/set_model`: switches the session's model on an idle session.
    ///
    /// A running turn keeps the route it started on; switching mid-turn is
    /// rejected before the provider sees it so transcript and native-state
    /// replay stay consistent.
    pub(super) async fn session_set_model(&self, params: Value) -> Result<Value, RpcError> {
        if self.negotiated.get() == Some(&ProtocolVersion::V2) {
            return Err(RpcError::method_not_found().data(serde_json::json!({
                "reason": "session/set_model was removed in ACP v2; use session/set_config_option with the `model` option",
            })));
        }
        let request: SetSessionModelRequest = parse_params(params)?;
        if self.sessions.get(&request.session_id).is_none() {
            return Err(AcpServerError::UnknownSession(request.session_id).into_rpc_error());
        }
        if self.active_prompts.contains(&request.session_id) {
            return Err(RpcError::invalid_params().data(serde_json::json!({
                "reason": "cannot switch models while a turn is running; wait for the turn to settle or cancel it",
            })));
        }
        let session_id = request.session_id;
        self.with_provider_timeout(self.provider.set_model(SetModelContext {
            session_id: session_id.clone(),
            model_id: request.model_id,
            metadata: request.meta,
        }))
        .await?;
        if let Some(usage) = self.provider.session_usage(&session_id) {
            self.emit_usage(&session_id, Some(usage))?;
        }
        to_value(SetSessionModelResponse::new())
    }

    /// `session/cancel` (notification or request form): cancels the active
    /// prompt for the session and invokes the provider's cancel hook.
    ///
    /// Never errors when no prompt is active.
    pub(super) async fn session_cancel(&self, params: Value) -> Result<(), RpcError> {
        let notification: CancelNotification = parse_params(params)?;
        if let Some(join) = self.active_prompts.cancel(&notification.session_id) {
            // The prompt task observes the cancellation signal, returns a
            // `Cancelled` result, and removes its own state.
            drop(join);
        }
        if self.negotiated.get() == Some(&ProtocolVersion::V2) {
            // ACP v2: pending agent → client requests for the cancelled
            // foreground work are abandoned with `$/cancel_request` so the
            // client can dismiss prompts and answer with `cancelled`/`cancel`.
            self.client_factory.cancel_session_requests(&notification.session_id);
        }
        // Not-yet-promoted prompts have no cancellation receiver of their
        // own; answer them here so clients never wait for a dead queue.
        self.cancel_queued_prompts(&notification.session_id);
        if let Err(error) = self
            .with_provider_timeout(self.provider.cancel_session(notification.session_id.clone()))
            .await
        {
            tracing::warn!(%error, "provider cancel_session failed");
        }
        Ok(())
    }

    /// Answers every buffered prompt for a session as cancelled.
    fn cancel_queued_prompts(&self, session_id: &SessionId) {
        for request_id in self.inbox.cancel_session(session_id) {
            self.runner.cancel_prompt(session_id.clone(), request_id);
        }
    }

    /// `session/close`: cancels any active prompt (awaiting its cleanup with
    /// a bounded timeout), delegates to the provider, then removes the
    /// session.
    pub(super) async fn session_close(&self, params: Value) -> Result<Value, RpcError> {
        let request: CloseSessionRequest = parse_params(params)?;
        let Some(_session) = self.sessions.get(&request.session_id) else {
            return Err(AcpServerError::UnknownSession(request.session_id.clone()).into_rpc_error());
        };

        // Cancel an active prompt for this session, if one is running, and
        // wait for its cleanup with a bounded timeout.
        if let Some(join) = self.active_prompts.cancel(&request.session_id) {
            let _ = tokio::time::timeout(self.config.request_timeout, join).await;
            self.active_prompts.remove(&request.session_id);
        }

        // Pending queue items and any steer waiters left without a running
        // turn are answered before the session disappears.
        let (pending, waiters) = self.inbox.close(&request.session_id);
        for queued in pending {
            self.runner.cancel_prompt(request.session_id.clone(), queued.request_id);
        }
        for waiter in waiters {
            self.runner.cancel_prompt(request.session_id.clone(), waiter);
        }

        self.with_provider_timeout(self.provider.close_session(request.session_id.clone())).await?;
        self.sessions.remove(&request.session_id);
        to_value(CloseSessionResponse::new())
    }

    /// `session/delete`: removes an idle session from the store after the
    /// provider finalizes it.  An active prompt or queued inbox work keeps the
    /// session alive and returns invalid params instead of losing state.
    pub(super) async fn session_delete(&self, params: Value) -> Result<Value, RpcError> {
        let is_v2 = self.negotiated.get() == Some(&ProtocolVersion::V2);
        let request: DeleteSessionRequest = if is_v2 {
            let request: v2::DeleteSessionRequest = parse_params(params)?;
            DeleteSessionRequest::new(SessionId::new(request.session_id.0.to_string()))
        } else {
            parse_params(params)?
        };
        if !self.sessions.contains(&request.session_id) {
            return Err(AcpServerError::UnknownSession(request.session_id).into_rpc_error());
        }
        if self.active_prompts.contains(&request.session_id) {
            return Err(RpcError::invalid_params().data(serde_json::json!({
                "reason": "cannot delete a session while a prompt or load is active",
            })));
        }
        let (pending, waiters) = self.inbox.close(&request.session_id);
        for queued in pending {
            self.runner.cancel_prompt(request.session_id.clone(), queued.request_id);
        }
        for waiter in waiters {
            self.runner.cancel_prompt(request.session_id.clone(), waiter);
        }
        self.with_provider_timeout(self.provider.close_session(request.session_id.clone())).await?;
        self.sessions.remove(&request.session_id);
        if is_v2 {
            to_value(v2::DeleteSessionResponse::new())
        } else {
            to_value(DeleteSessionResponse::new())
        }
    }
}
