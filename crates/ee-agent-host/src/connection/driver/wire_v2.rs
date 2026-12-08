//! ACP v2 request/response translation helpers.

use super::*;

/// v1 session/new request → v2 wire shape (mcp servers gain the `type`
/// discriminator).
pub(super) fn v2_new_session_request(request: &NewSessionRequest) -> v2::NewSessionRequest {
    let mut converted = v2::NewSessionRequest::new(v2::AbsolutePath::new(request.cwd.clone()))
        .additional_directories(request.additional_directories.clone());
    if !request.mcp_servers.is_empty() {
        converted = converted.mcp_servers(mcp_servers_to_v2(&request.mcp_servers));
    }
    match &request.meta {
        Some(meta) => converted.meta(meta.clone()),
        None => converted,
    }
}

/// v1 session/resume request → v2 wire shape (`replayFrom` stays unset:
/// no replay, matching the v1 resume behavior).
pub(super) fn v2_resume_session_request(
    request: &ResumeSessionRequest,
) -> v2::ResumeSessionRequest {
    let mut converted = v2::ResumeSessionRequest::new(
        v2::SessionId::new(request.session_id.0.clone()),
        v2::AbsolutePath::new(request.cwd.clone()),
    )
    .additional_directories(request.additional_directories.clone());
    if !request.mcp_servers.is_empty() {
        converted = converted.mcp_servers(mcp_servers_to_v2(&request.mcp_servers));
    }
    match &request.meta {
        Some(meta) => converted.meta(meta.clone()),
        None => converted,
    }
}

/// v1 `session/load` → v2 `session/resume` with `replayFrom: start`.
///
/// v2 removed `session/load`; replaying from the start is the closest
/// equivalent and preserves the v1 load ordering guarantee (replay updates
/// before the response).
pub(super) fn v2_load_as_resume_request(request: &LoadSessionRequest) -> v2::ResumeSessionRequest {
    let mut converted = v2::ResumeSessionRequest::new(
        v2::SessionId::new(request.session_id.0.clone()),
        v2::AbsolutePath::new(request.cwd.clone()),
    )
    .additional_directories(request.additional_directories.clone())
    .replay_from(Some(v2::ReplayFrom::Start(v2::ReplayFromStart::new())));
    if !request.mcp_servers.is_empty() {
        converted = converted.mcp_servers(mcp_servers_to_v2(&request.mcp_servers));
    }
    match &request.meta {
        Some(meta) => converted.meta(meta.clone()),
        None => converted,
    }
}

/// v2 `session/list` response → the v1-typed response the host API exposes.
pub(super) fn v2_list_sessions_to_v1(
    response: v2::ListSessionsResponse,
) -> ee_agent_protocol::ListSessionsResponse {
    let sessions = response
        .sessions
        .into_iter()
        .map(|info| {
            let mut converted = ee_agent_protocol::SessionInfo::new(
                ee_agent_protocol::SessionId::new(info.session_id.0.to_string()),
                info.cwd.0,
            )
            .additional_directories(
                info.additional_directories.into_iter().map(|path| path.0).collect(),
            )
            .title(info.title);
            converted.updated_at = info.updated_at;
            converted
        })
        .collect();
    let mut converted = ee_agent_protocol::ListSessionsResponse::new(sessions);
    if let Some(cursor) = response.next_cursor {
        converted = converted.next_cursor(Some(cursor.0.to_string()));
    }
    converted
}

/// v1 `session/fork` request → v2 wire shape.
pub(super) fn v2_fork_session_request(request: &ForkSessionRequest) -> v2::ForkSessionRequest {
    let mut converted = v2::ForkSessionRequest::new(
        v2::SessionId::new(request.session_id.0.clone()),
        v2::AbsolutePath::new(request.cwd.clone()),
    )
    .additional_directories(request.additional_directories.clone());
    if !request.mcp_servers.is_empty() {
        converted = converted.mcp_servers(mcp_servers_to_v2(&request.mcp_servers));
    }
    match &request.meta {
        Some(meta) => converted.meta(meta.clone()),
        None => converted,
    }
}

/// v2 `session/fork` response → the v1-typed response the host API exposes.
pub(super) fn v2_fork_session_to_v1(response: v2::ForkSessionResponse) -> ForkSessionResponse {
    let options = crate::v2_updates::config_options_to_v1(response.config_options);
    ForkSessionResponse::new(ee_agent_protocol::SessionId::new(response.session_id.0))
        .config_options((!options.is_empty()).then_some(options))
}

/// v2 `session/cancel` notification for the connection's v2 surface.
pub(super) fn v2_cancel_notification(session_id: &SessionId) -> v2::CancelSessionNotification {
    v2::CancelSessionNotification::new(v2::SessionId::new(session_id.0.clone()))
}

/// v1 prompt request → v2 typed request (identical wire shape; the response
/// type differs between versions, so the typed request must too).
pub(super) fn v2_prompt_request(request: &PromptRequest) -> v2::PromptRequest {
    let prompt = request
        .prompt
        .iter()
        .filter_map(|block| serde_json::from_value(serde_json::to_value(block).ok()?).ok())
        .collect::<Vec<v2::ContentBlock>>();
    if prompt.len() != request.prompt.len() {
        tracing::warn!("dropped v1 prompt blocks with no v2 representation");
    }
    let converted =
        v2::PromptRequest::new(v2::SessionId::new(request.session_id.0.clone()), prompt);
    match &request.meta {
        Some(meta) => converted.meta(meta.clone()),
        None => converted,
    }
}

/// v1 `session/set_config_option` request → v2 typed request (identical wire
/// shape; the v1 `ValueId` maps to the v2 `Id` value).  Fails closed for v1
/// values without a v2 representation.
pub(super) fn v2_set_config_option_request(
    request: &SetSessionConfigOptionRequest,
) -> Result<v2::SetSessionConfigOptionRequest, AgentError> {
    let value = match &request.value {
        ee_agent_protocol::SessionConfigOptionValue::ValueId { value } => {
            v2::SessionConfigOptionValue::Id {
                value: v2::SessionConfigValueId::new(value.0.clone()),
            }
        }
        ee_agent_protocol::SessionConfigOptionValue::Boolean { value } => {
            v2::SessionConfigOptionValue::Boolean { value: *value }
        }
        other => {
            return Err(AgentError::invalid_params(format!(
                "config option value has no v2 representation: {other:?}"
            )));
        }
    };
    Ok(v2::SetSessionConfigOptionRequest::new(
        v2::SessionId::new(request.session_id.0.clone()),
        request.config_id.0.clone(),
        value,
    ))
}

/// v2 `Implementation` → the v1-typed implementation the host stores.  The
/// field set is identical across versions.
pub(in crate::connection) fn implementation_to_v1(
    implementation: &v2::Implementation,
) -> Implementation {
    let mut converted =
        Implementation::new(implementation.name.clone(), implementation.version.clone());
    if let Some(title) = &implementation.title {
        converted = converted.title(title.clone());
    }
    converted
}

/// Maps the v2 stop reason onto the v1-typed value the host API uses.
pub(in crate::connection) fn stop_reason_to_v1(reason: v2::StopReason) -> StopReason {
    match reason {
        v2::StopReason::EndTurn => StopReason::EndTurn,
        v2::StopReason::MaxTokens => StopReason::MaxTokens,
        v2::StopReason::MaxTurnRequests => StopReason::MaxTurnRequests,
        v2::StopReason::Refusal => StopReason::Refusal,
        v2::StopReason::Cancelled => StopReason::Cancelled,
        other => {
            tracing::warn!(?other, "unknown v2 stop reason mapped to refusal");
            StopReason::Refusal
        }
    }
}

pub(super) async fn wait_for_true(mut signal: watch::Receiver<bool>) {
    if *signal.borrow() {
        return;
    }
    loop {
        match signal.changed().await {
            Ok(()) if *signal.borrow() => return,
            Ok(()) => {}
            Err(_) => std::future::pending().await,
        }
    }
}
