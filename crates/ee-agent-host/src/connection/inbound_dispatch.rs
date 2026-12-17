use super::*;

use super::driver::stop_reason_to_v1;
use crate::permission::selected_option_kind;

pub(super) fn handle_session_notification(
    notification: SessionNotification,
    inner: &AgentConnectionInner,
) {
    let thread = {
        let threads = inner.threads.lock().expect("threads poisoned");
        let Some(thread) = threads.get(&notification.session_id).cloned() else {
            let buffered = inner.buffer_early_update(
                notification.session_id.clone(),
                EarlySessionUpdate::V1(notification.update),
            );
            if !buffered {
                tracing::warn!(
                    session_id = %notification.session_id.0,
                    "session/update for unknown session dropped (early buffer full)"
                );
            }
            return;
        };
        thread
    };
    thread.apply_update(notification.update);
}

pub(super) fn handle_elicitation_complete(
    notification: CompleteElicitationNotification,
    inner: &AgentConnectionInner,
) {
    complete_elicitation(notification.elicitation_id, inner);
}

pub(super) fn handle_elicitation_complete_v2(
    notification: v2::CompleteElicitationNotification,
    inner: &AgentConnectionInner,
) {
    complete_elicitation(
        ee_agent_protocol::elicitation_id_from_v2(&notification.elicitation_id),
        inner,
    );
}

fn complete_elicitation(
    elicitation_id: ee_agent_protocol::ElicitationId,
    inner: &AgentConnectionInner,
) {
    let id = elicitation_id.0.to_string();
    if let Some(session_id) = inner.complete_url_elicitation(&id) {
        let _ = inner.events.send(AgentEvent::ElicitationCompleted {
            agent_id: inner.agent_id.clone(),
            session_id,
            elicitation_id,
        });
    } else {
        tracing::debug!(
            agent_id = %inner.agent_id,
            elicitation_id = %id,
            "ignored stale or unknown elicitation completion"
        );
    }
}

pub(super) fn handle_permission_request(
    request: RequestPermissionRequest,
    responder: ee_agent_protocol::Responder<RequestPermissionResponse>,
    cx: &ConnectionTo<AgentRole>,
    inner: &Arc<AgentConnectionInner>,
) -> Result<(), RpcError> {
    let session_id = request.session_id.clone();
    // Declarative allow/deny rules settle the request before any client
    // round-trip; only an `ask` verdict reaches the UI. A read-only session
    // mode blocks automatic write/execution approval but never overrides an
    // explicit deny.
    let side_effects_allowed = inner.session_permits_side_effects(&session_id);
    if let Some(outcome) = inner.broker.preflight_with_context(
        Some(&session_id),
        &request.tool_call,
        &request.options,
        side_effects_allowed,
    ) {
        let option_kind = selected_option_kind(&outcome, &request.options);
        let _ = inner.events.send(AgentEvent::PermissionAutoResolved {
            session_id: session_id.clone(),
            tool_call: request.tool_call.clone(),
            outcome: outcome.clone(),
            option_kind,
        });
        let _ = responder.respond(RequestPermissionResponse::new(outcome));
        return Ok(());
    }
    let (request_id, info, rx) =
        inner.broker.request(session_id.clone(), request.tool_call, request.options);
    let wire_request_id = responder.id().clone();
    inner.register_permission_request(&wire_request_id, request_id);
    let _ = inner.events.send(AgentEvent::PermissionRequested {
        session_id: session_id.clone(),
        request: Box::new(info),
    });
    let events = inner.events.clone();
    let inner_for_cleanup = inner.clone();
    let cleanup_request_id = wire_request_id.clone();
    let spawned = cx.spawn(async move {
        let outcome = match rx.await {
            Ok(outcome) => outcome,
            // Broker dropped the sender (cancel or connection close): answer
            // cancelled so the agent never hangs on an unanswered approval.
            Err(_) => RequestPermissionOutcome::Cancelled,
        };
        let _ = events.send(AgentEvent::PermissionResolved {
            session_id: session_id.clone(),
            request_id,
            outcome: outcome.clone(),
        });
        let result = responder.respond(RequestPermissionResponse::new(outcome));
        inner_for_cleanup.finish_permission_request(&cleanup_request_id);
        result
    });
    if spawned.is_err() {
        inner.finish_permission_request(&wire_request_id);
        // Connection is shutting down; the responder is dropped with the
        // task and the agent is gone anyway.
        tracing::debug!(agent_id = %inner.agent_id, "permission request dropped: connection closing");
    }
    Ok(())
}

/// Routes a v2 `session/request_permission` (required `title`, optional
/// `subject`) through the same permission broker the v1 surface uses.
///
/// The broker is v1-shaped (it holds a [`ToolCallUpdate`]); the v2 tool-call
/// subject becomes that value, a command subject renders with the command
/// text in the title and command/cwd in `rawInput`, and an absent or unknown
/// subject becomes a title-only placeholder, so the UI has something
/// deterministic to show.
pub(super) fn handle_permission_request_v2(
    request: v2::RequestPermissionRequest,
    responder: ee_agent_protocol::Responder<v2::RequestPermissionResponse>,
    cx: &ConnectionTo<AgentRole>,
    inner: &Arc<AgentConnectionInner>,
) -> Result<(), RpcError> {
    use crate::v2_updates::permission_subject_tool_call;
    let session_id = ee_agent_protocol::SessionId::new(request.session_id.0.clone());
    let command = match request.subject.as_ref() {
        Some(v2::RequestPermissionSubject::Command(command)) => {
            Some(crate::events::PermissionCommand {
                command: command.command.clone(),
                cwd: command.cwd.0.clone(),
            })
        }
        _ => None,
    };
    let tool_call = permission_subject_tool_call(
        &request.title,
        request.subject.as_ref(),
        &format!("permission-{}", request.session_id.0),
    );
    let options: Vec<ee_agent_protocol::PermissionOption> = request
        .options
        .iter()
        .filter_map(|option| {
            let parsed = serde_json::to_value(option)
                .ok()
                .and_then(|value| serde_json::from_value(value).ok());
            if parsed.is_none() {
                tracing::warn!(agent_id = %inner.agent_id, "dropping v2 permission option with no v1 representation");
            }
            parsed
        })
        .collect();
    if let Some(outcome) = inner.broker.preflight_with_context(
        Some(&session_id),
        &tool_call,
        &options,
        inner.session_permits_side_effects(&session_id),
    ) {
        let option_kind = selected_option_kind(&outcome, &options);
        let _ = inner.events.send(AgentEvent::PermissionAutoResolved {
            session_id: session_id.clone(),
            tool_call: tool_call.clone(),
            outcome: outcome.clone(),
            option_kind,
        });
        let v2_outcome: v2::RequestPermissionOutcome = serde_json::to_value(&outcome)
            .ok()
            .and_then(|value| serde_json::from_value(value).ok())
            .unwrap_or(v2::RequestPermissionOutcome::Cancelled);
        let _ = responder.respond(v2::RequestPermissionResponse::new(v2_outcome));
        return Ok(());
    }
    let (request_id, info, rx) =
        inner.broker.request_with_command(session_id.clone(), tool_call, options, command);
    let wire_request_id = responder.id().clone();
    inner.register_permission_request(&wire_request_id, request_id);
    let _ = inner.events.send(AgentEvent::PermissionRequested {
        session_id: session_id.clone(),
        request: Box::new(info),
    });
    let events = inner.events.clone();
    let inner_for_cleanup = inner.clone();
    let cleanup_request_id = wire_request_id.clone();
    let spawned = cx.spawn(async move {
        let outcome = match rx.await {
            Ok(outcome) => serde_json::to_value(&outcome)
                .ok()
                .and_then(|value| serde_json::from_value(value).ok())
                .unwrap_or(ee_agent_protocol::RequestPermissionOutcome::Cancelled),
            // Broker dropped the sender (cancel or connection close): answer
            // cancelled so the agent never hangs on an unanswered approval.
            Err(_) => ee_agent_protocol::RequestPermissionOutcome::Cancelled,
        };
        let _ = events.send(AgentEvent::PermissionResolved {
            session_id: session_id.clone(),
            request_id,
            outcome: outcome.clone(),
        });
        // The v1-typed broker outcome must be serialized back onto the v2 wire.
        let v2_outcome: v2::RequestPermissionOutcome = serde_json::to_value(&outcome)
            .ok()
            .and_then(|value| serde_json::from_value(value).ok())
            .unwrap_or(v2::RequestPermissionOutcome::Cancelled);
        let result = responder.respond(v2::RequestPermissionResponse::new(v2_outcome));
        inner_for_cleanup.finish_permission_request(&cleanup_request_id);
        result
    });
    if spawned.is_err() {
        inner.finish_permission_request(&wire_request_id);
        tracing::debug!(agent_id = %inner.agent_id, "v2 permission request dropped: connection closing");
    }
    Ok(())
}

/// Routes one v2 `session/update` notification: the idle `state_update`
/// resolves the pending turn's stop reason (see `run_prompt_task_v2`); every
/// other representable update is translated to the v1-typed shape and
/// reduced by the session thread.
pub(super) fn handle_v2_session_notification(
    notification: v2::UpdateSessionNotification,
    inner: &AgentConnectionInner,
) {
    let session_id = ee_agent_protocol::SessionId::new(notification.session_id.0.clone());
    if let v2::SessionUpdate::StateUpdate(v2::StateUpdate::Idle(idle)) = &notification.update {
        if let Some(end_tx) =
            inner.v2_turn_ends.lock().expect("v2 turn ends poisoned").remove(&session_id)
        {
            let stop_reason =
                idle.stop_reason.clone().map(stop_reason_to_v1).unwrap_or(StopReason::EndTurn);
            let usage = idle
                .usage
                .as_ref()
                .and_then(|usage| serde_json::from_value(serde_json::to_value(usage).ok()?).ok());
            let recoverable = idle.meta.as_ref().and_then(|meta| meta.get("recoverable").cloned());
            let error = idle
                .meta
                .as_ref()
                .and_then(|meta| meta.get("error"))
                .and_then(serde_json::Value::as_str)
                .map(str::to_string);
            let _ = end_tx.send(crate::connection::V2TurnEnd {
                stop_reason,
                usage,
                recoverable,
                error,
            });
        }
        // Idle without a pending turn (background work, or a turn the host
        // already resolved locally) is expected and ignored.
        return;
    }
    let thread = {
        let threads = inner.threads.lock().expect("threads poisoned");
        let Some(thread) = threads.get(&session_id).cloned() else {
            let buffered = inner.buffer_early_update(
                session_id.clone(),
                EarlySessionUpdate::V2(notification.update),
            );
            if !buffered {
                tracing::debug!(
                    session_id = %session_id.0,
                    "v2 session/update for unknown session dropped (early buffer full)"
                );
            }
            return;
        };
        thread
    };
    crate::v2_updates::apply_v2_update(&thread, &notification.update);
}

/// Routes one v2 `elicitation/create` request through the same capability
/// gate and UI bridge as v1.
///
/// ACP v2 keeps elicitation as a capability-gated client surface.  A client
/// that advertised no elicitation capability answers `method not found`
/// (`-32601`); a client that advertised some mode but not the requested one
/// answers `invalid params` (`-32602`).  The official v2 request type is
/// translated to the v1-shaped bridge value before dispatch, and the response
/// is validated back against the v2 schema by the typed responder.
pub(super) fn handle_elicitation_request_v2(
    request: v2::CreateElicitationRequest,
    responder: ee_agent_protocol::Responder<v2::CreateElicitationResponse>,
    cx: &ConnectionTo<AgentRole>,
    inner: &Arc<AgentConnectionInner>,
) -> Result<(), RpcError> {
    if !inner.handler_capabilities.elicitation_form && !inner.handler_capabilities.elicitation_url {
        return responder.respond_with_error(
            AgentError::CapabilityUnsupported {
                method: String::from(ee_agent_protocol::ELICITATION_CREATE_METHOD_NAME),
            }
            .into_rpc(),
        );
    }
    let request = match ee_agent_protocol::elicitation_request_from_v2(request) {
        Ok(request) => request,
        Err(reason) => {
            return responder.respond_with_error(
                RpcError::invalid_params().data(serde_json::json!({ "reason": reason })),
            );
        }
    };
    dispatch_client_request(
        inner,
        ClientRequest::CreateElicitation(request),
        responder.erase_to_json(),
        cx,
    )
}

pub(super) fn dispatch_client_request(
    inner: &Arc<AgentConnectionInner>,
    request: ClientRequest,
    responder: ee_agent_protocol::Responder<serde_json::Value>,
    cx: &ConnectionTo<AgentRole>,
) -> Result<(), RpcError> {
    let method = request.method().to_string();
    let session_id = request.session_id().cloned();
    let target = ClientRequest::client_request_target(&request);
    // Fail closed: never invoke a handler for a capability we did not
    // advertise during initialize.
    if !inner.handler_capabilities.supports_request(&request) {
        let error = match &request {
            ClientRequest::CreateElicitation(_) => {
                AgentError::invalid_params("elicitation mode was not advertised by the client")
            }
            _ => AgentError::CapabilityUnsupported { method: method.clone() },
        };
        return responder.respond_with_error(error.into_rpc());
    }
    if let ClientRequest::CreateElicitation(request) = &request
        && let ee_agent_protocol::ElicitationMode::Url(mode) = &request.mode
    {
        inner.register_url_elicitation(mode.elicitation_id.0.as_ref(), session_id.clone());
    }
    let _ = inner.events.send(AgentEvent::ClientRequestDispatched {
        session_id: session_id.clone(),
        method: method.clone(),
        target,
    });
    let request_id = responder.id().clone();
    let handler = inner.handler.clone();
    let cancellation = responder.cancellation();
    let mut cancel_rx = inner.register_client_request(&request_id);
    let elicitation_cancel = match &request {
        ClientRequest::CreateElicitation(_) => {
            serde_json::to_value(ee_agent_protocol::CreateElicitationResponse::new(
                ee_agent_protocol::ElicitationAction::Cancel,
            ))
            .ok()
        }
        _ => None,
    };
    let inner_for_spawn = inner.clone();
    let spawned = cx.spawn(async move {
        let url_elicitation_id = match &request {
            ClientRequest::CreateElicitation(request) => match &request.mode {
                ee_agent_protocol::ElicitationMode::Url(mode) => {
                    Some(mode.elicitation_id.0.to_string())
                }
                _ => None,
            },
            _ => None,
        };
        let result = tokio::select! {
            _ = cancellation.cancelled() => respond_cancelled(responder, elicitation_cancel),
            changed = cancel_rx.changed() => match changed {
                Ok(()) if *cancel_rx.borrow() => respond_cancelled(responder, elicitation_cancel),
                Ok(()) | Err(_) => respond_cancelled(responder, elicitation_cancel),
            },
            result = handler.handle(request) => match result {
                Ok(response) => {
                    let value = response.into_value().map_err(|error| {
                        AgentError::HandlerError(format!(
                            "handler response serialization failed: {error}"
                        ))
                        .into_rpc()
                    })?;
                    responder.respond_with_result(Ok(value))
                }
                Err(error) => responder.respond_with_error(error.into_rpc()),
            },
        };
        inner_for_spawn.finish_client_request(&request_id);
        if let Some(elicitation_id) = url_elicitation_id {
            inner_for_spawn.finish_url_elicitation(&elicitation_id);
        }
        result
    });
    if spawned.is_err() {
        // Connection is shutting down; the responder is dropped with the
        // task and the agent is gone anyway.
        tracing::debug!(agent_id = %inner.agent_id, "client request dropped: connection closing");
    }
    Ok(())
}

/// Answers a cancelled client request with the method-defined cancellation
/// result when one exists: ACP v2 `elicitation/create` uses the `cancel`
/// action rather than a JSON-RPC error.  Other requests fall back to `-32800`.
fn respond_cancelled(
    responder: ee_agent_protocol::Responder<serde_json::Value>,
    elicitation_cancel: Option<serde_json::Value>,
) -> Result<(), RpcError> {
    match elicitation_cancel {
        Some(payload) => responder.respond_with_result(Ok(payload)),
        None => responder.respond_with_error(RpcError::request_cancelled()),
    }
}
