use super::*;
mod prompts;
mod wire_v2;

use prompts::{PromptTaskContext, dispatch_queued_prompts, start_prompt_task, start_steer_task};
pub(super) use wire_v2::{implementation_to_v1, stop_reason_to_v1};
use wire_v2::{
    v2_cancel_notification, v2_fork_session_request, v2_fork_session_to_v1, v2_list_sessions_to_v1,
    v2_load_as_resume_request, v2_new_session_request, v2_prompt_request,
    v2_resume_session_request, v2_set_config_option_request, wait_for_true,
};

use super::session_servers::mcp_servers_to_v2;

type PromptTask = Pin<Box<dyn Future<Output = PromptTaskCompletion> + Send>>;
type LifecycleTask = Pin<Box<dyn Future<Output = ()> + Send>>;

struct PendingPrompt {
    request: PromptRequest,
    cancel: watch::Receiver<bool>,
    tx: oneshot::Sender<Result<PromptResponse, AgentError>>,
}

struct PromptTaskCompletion {
    session_id: SessionId,
    request_id: RequestId,
    result: Result<PromptResponse, AgentError>,
    tx: oneshot::Sender<Result<PromptResponse, AgentError>>,
}

/// Inputs for the per-connection command driver loop.
pub(super) struct DriverContext {
    pub(super) connection: ConnectionTo<AgentRole>,
    pub(super) commands: mpsc::UnboundedReceiver<ConnectionCommand>,
    pub(super) terminate: watch::Receiver<bool>,
    pub(super) state_rx: watch::Receiver<AgentConnectionState>,
    pub(super) request_timeout: Duration,
    pub(super) max_concurrent_prompts: usize,
    pub(super) inner: Arc<AgentConnectionInner>,
    pub(super) is_v2: bool,
}

/// Executes connection commands against the SDK connection.
///
/// Prompt requests are tracked separately and polled concurrently, keyed by
/// session and JSON-RPC request id. Independent create/load/resume requests are
/// also polled concurrently; SDK request ids preserve response attribution.
/// Connection-wide and mutating session controls remain FIFO. Shutdown closes
/// intake, resolves bounded tasks, then rejects queued commands.
pub(super) async fn driver_loop(context: DriverContext) {
    let DriverContext {
        connection,
        commands: mut rx,
        mut terminate,
        state_rx,
        request_timeout,
        max_concurrent_prompts,
        inner,
        is_v2,
    } = context;
    let agent_id = inner.agent_id.clone();
    let (prompt_shutdown_tx, prompt_shutdown_rx) = watch::channel(false);
    let (lifecycle_shutdown_tx, lifecycle_shutdown_rx) = watch::channel(false);
    let mut prompt_tasks = FuturesUnordered::<PromptTask>::new();
    let mut steering_tasks = FuturesUnordered::<PromptTask>::new();
    let mut lifecycle_tasks = FuturesUnordered::<LifecycleTask>::new();
    let mut active_prompts = HashMap::<SessionId, RequestId>::new();
    let mut queued_prompts = VecDeque::<PendingPrompt>::new();
    let mut queued_sessions = HashSet::<SessionId>::new();
    loop {
        tokio::select! {
            _ = terminate.changed() => break,
            Some(completion) = prompt_tasks.next(), if !prompt_tasks.is_empty() => {
                finish_prompt_task(completion, &mut active_prompts);
                let prompt_ctx = PromptTaskContext {
                    connection: &connection,
                    prompt_shutdown: &prompt_shutdown_rx,
                    state_rx: &state_rx,
                    agent_id: &agent_id,
                    inner: &inner,
                    is_v2,
                };
                dispatch_queued_prompts(
                    &prompt_ctx,
                    &mut prompt_tasks,
                    &mut active_prompts,
                    &mut queued_prompts,
                    &mut queued_sessions,
                    max_concurrent_prompts,
                );
            }
            Some(completion) = steering_tasks.next(), if !steering_tasks.is_empty() => {
                // Steer/queue deliveries never occupy the per-session turn
                // reservation, so only the caller's oneshot is resolved here.
                let _ = completion.tx.send(completion.result);
            }
            Some(()) = lifecycle_tasks.next(), if !lifecycle_tasks.is_empty() => {}
            command = rx.recv() => {
                let Some(command) = command else { break };
                match command {
                    ConnectionCommand::NewSession { request, tx } => {
                        let connection = connection.clone();
                        let shutdown = lifecycle_shutdown_rx.clone();
                        let agent_id = agent_id.clone();
                        // v2 wire: mcpServers carry a `type` discriminator;
                        // the v1-typed request is converted before sending and
                        // the v2 response is rounded back to the v1 shape the
                        // host API exposes.
                        let v2_request = is_v2.then(|| v2_new_session_request(&request));
                        lifecycle_tasks.push(Box::pin(async move {
                            let result = tokio::select! {
                                () = wait_for_true(shutdown) => {
                                    Err(AgentError::ConnectionClosed { agent_id })
                                }
                                result = async {
                                    if let Some(v2_request) = &v2_request {
                                        let response: v2::NewSessionResponse =
                                            request_with_timeout(
                                                &connection,
                                                v2_request.clone(),
                                                request_timeout,
                                                "session/new",
                                            )
                                            .await?;
                                        let mut converted = ee_agent_protocol::NewSessionResponse::new(
                                            response.session_id.0,
                                        );
                                        let options =
                                            crate::v2_updates::config_options_to_v1(
                                                response.config_options,
                                            );
                                        if !options.is_empty() {
                                            converted = converted.config_options(options);
                                        }
                                        Ok::<_, AgentError>(converted)
                                    } else {
                                        request_with_timeout(
                                            &connection,
                                            request,
                                            request_timeout,
                                            "session/new",
                                        )
                                        .await
                                    }
                                } => result,
                            };
                            let _ = tx.send(result);
                        }));
                    }
                    ConnectionCommand::LoadSession { request, tx } => {
                        if is_v2 {
                            // v2 removed `session/load`; `session/resume` with
                            // `replayFrom: start` is the replay-equivalent.
                            let v2_request = v2_load_as_resume_request(&request);
                            let connection = connection.clone();
                            let shutdown = lifecycle_shutdown_rx.clone();
                            let agent_id = agent_id.clone();
                            lifecycle_tasks.push(Box::pin(async move {
                                let result = tokio::select! {
                                    () = wait_for_true(shutdown) => {
                                        Err(AgentError::ConnectionClosed { agent_id })
                                    }
                                    result = async {
                                        let response: v2::ResumeSessionResponse =
                                            request_with_timeout(
                                                &connection,
                                                v2_request,
                                                request_timeout,
                                                "session/resume",
                                            )
                                            .await?;
                                        let options = crate::v2_updates::config_options_to_v1(
                                            response.config_options,
                                        );
                                        Ok::<_, AgentError>(
                                            ee_agent_protocol::LoadSessionResponse::new()
                                                .config_options(
                                                    (!options.is_empty()).then_some(options),
                                                ),
                                        )
                                    } => result,
                                };
                                let _ = tx.send(result);
                            }));
                            continue;
                        }
                        let connection = connection.clone();
                        let shutdown = lifecycle_shutdown_rx.clone();
                        let agent_id = agent_id.clone();
                        lifecycle_tasks.push(Box::pin(async move {
                            let result = tokio::select! {
                                () = wait_for_true(shutdown) => {
                                    Err(AgentError::ConnectionClosed { agent_id })
                                }
                                result = request_with_timeout(
                                    &connection,
                                    request,
                                    request_timeout,
                                    "session/load",
                                ) => result,
                            };
                            let _ = tx.send(result);
                        }));
                    }
                    ConnectionCommand::ListSessions { request, tx } => {
                        let result = if is_v2 {
                            let v2_request = v2::ListSessionsRequest::new()
                                .cwd(request.cwd.clone().map(v2::AbsolutePath::new))
                                .cursor(
                                    request
                                        .cursor
                                        .clone()
                                        .map(v2::SessionListCursor::new),
                                );
                            match request_with_timeout::<v2::ListSessionsRequest>(
                                &connection,
                                v2_request,
                                request_timeout,
                                "session/list",
                            )
                            .await
                            {
                                Ok(response) => Ok(v2_list_sessions_to_v1(response)),
                                Err(error) => Err(error),
                            }
                        } else {
                            request_with_timeout(&connection, request, request_timeout, "session/list")
                                .await
                        };
                        let _ = tx.send(result);
                    }
                    ConnectionCommand::DeleteSession { request, tx } => {
                        let result = if is_v2 {
                            let v2_request = v2::DeleteSessionRequest::new(v2::SessionId::new(
                                request.session_id.0.clone(),
                            ));
                            match request_with_timeout::<v2::DeleteSessionRequest>(
                                &connection,
                                v2_request,
                                request_timeout,
                                "session/delete",
                            )
                            .await
                            {
                                Ok(_) => Ok(ee_agent_protocol::DeleteSessionResponse::new()),
                                Err(error) => Err(error),
                            }
                        } else {
                            request_with_timeout(
                                &connection,
                                request,
                                request_timeout,
                                "session/delete",
                            )
                            .await
                        };
                        let _ = tx.send(result);
                    }
                    ConnectionCommand::ForkSession { request, tx } => {
                        let result = if is_v2 {
                            let v2_request = v2_fork_session_request(&request);
                            match request_with_timeout::<v2::ForkSessionRequest>(
                                &connection,
                                v2_request,
                                request_timeout,
                                "session/fork",
                            )
                            .await
                            {
                                Ok(response) => Ok(v2_fork_session_to_v1(response)),
                                Err(error) => Err(error),
                            }
                        } else {
                            request_with_timeout(
                                &connection,
                                request,
                                request_timeout,
                                "session/fork",
                            )
                            .await
                        };
                        let _ = tx.send(result);
                    }
                    ConnectionCommand::ResumeSession { request, tx } => {
                        let connection = connection.clone();
                        let shutdown = lifecycle_shutdown_rx.clone();
                        let agent_id = agent_id.clone();
                        // v2 wire: same conversion as session/new; `replayFrom`
                        // stays unset (no replay), which equals the v1 resume
                        // behavior.
                        let v2_request = is_v2.then(|| v2_resume_session_request(&request));
                        lifecycle_tasks.push(Box::pin(async move {
                            let result = tokio::select! {
                                () = wait_for_true(shutdown) => {
                                    Err(AgentError::ConnectionClosed { agent_id })
                                }
                                result = async {
                                    if let Some(v2_request) = &v2_request {
                                        let response: v2::ResumeSessionResponse =
                                            request_with_timeout(
                                                &connection,
                                                v2_request.clone(),
                                                request_timeout,
                                                "session/resume",
                                            )
                                            .await?;
                                        let mut converted = ee_agent_protocol::ResumeSessionResponse::new();
                                        let options =
                                            crate::v2_updates::config_options_to_v1(
                                                response.config_options,
                                            );
                                        if !options.is_empty() {
                                            converted = converted.config_options(options);
                                        }
                                        Ok::<_, AgentError>(converted)
                                    } else {
                                        request_with_timeout(
                                            &connection,
                                            request,
                                            request_timeout,
                                            "session/resume",
                                        )
                                        .await
                                    }
                                } => result,
                            };
                            let _ = tx.send(result);
                        }));
                    }
                    ConnectionCommand::CloseSession { request, tx } => {
                        let result = if is_v2 {
                            let v2_request = v2::CloseSessionRequest::new(v2::SessionId::new(
                                request.session_id.0.clone(),
                            ));
                            match request_with_timeout::<v2::CloseSessionRequest>(
                                &connection,
                                v2_request,
                                request_timeout,
                                "session/close",
                            )
                            .await
                            {
                                Ok(_) => Ok(ee_agent_protocol::CloseSessionResponse::new()),
                                Err(error) => Err(error),
                            }
                        } else {
                            request_with_timeout(
                                &connection,
                                request,
                                request_timeout,
                                "session/close",
                            )
                            .await
                        };
                        let _ = tx.send(result);
                    }
                    ConnectionCommand::SetMode { request, tx } => {
                        if is_v2 {
                            // v2 removed `session/set_mode`; modes are config
                            // options (see `AgentThread::set_mode`).
                            let _ = tx.send(Err(AgentError::CapabilityUnsupported {
                                method: "session/set_mode".into(),
                            }));
                            continue;
                        }
                        let result = request_with_timeout(&connection, request, request_timeout, "session/set_mode").await;
                        let _ = tx.send(result);
                    }
                    ConnectionCommand::SetConfigOption { request, tx } => {
                        let result = if is_v2 {
                            // v2 keeps `session/set_config_option` (modes are
                            // config options now); the v1-typed request and
                            // response convert to the v2 types (identical wire
                            // shapes).
                            match v2_set_config_option_request(&request) {
                                Err(error) => Err(error),
                                Ok(v2_request) => {
                                    match request_with_timeout::<
                                        v2::SetSessionConfigOptionRequest,
                                    >(
                                        &connection,
                                        v2_request,
                                        request_timeout,
                                        "session/set_config_option",
                                    )
                                    .await
                                    {
                                        Err(error) => Err(error),
                                        Ok(response) => {
                                            let options = crate::v2_updates::config_options_to_v1(
                                                response.config_options,
                                            );
                                            Ok(
                                                ee_agent_protocol::SetSessionConfigOptionResponse::new(
                                                    options,
                                                ),
                                            )
                                        }
                                    }
                                }
                            }
                        } else {
                            request_with_timeout(
                                &connection,
                                request,
                                request_timeout,
                                "session/set_config_option",
                            )
                            .await
                        };
                        let _ = tx.send(result);
                    }
                    ConnectionCommand::SetModel { request, tx } => {
                        let result = if is_v2 {
                            // ACP v2 removed `session/set_model`; the model is
                            // the advertised `model` config option and the
                            // typed session API routes through
                            // `set_config_option`. A direct low-level call has
                            // no advertised-option context, so fail closed.
                            Err(AgentError::CapabilityUnsupported {
                                method: "session/set_model".into(),
                            })
                        } else {
                            request_with_timeout(
                                &connection,
                                request,
                                request_timeout,
                                "session/set_model",
                            )
                            .await
                        };
                        let _ = tx.send(result);
                    }
                    ConnectionCommand::TurnDiff { request, tx } => {
                        // Read-only provider extension; valid on both ACP
                        // surfaces. External agents without snapshot support
                        // answer method-not-found, which the UI reports as
                        // unavailable.
                        let result = request_with_timeout(
                            &connection,
                            request,
                            request_timeout,
                            ee_agent_protocol::SESSION_TURN_DIFF_METHOD_NAME,
                        )
                        .await;
                        let _ = tx.send(result);
                    }
                    ConnectionCommand::Authenticate { request, tx } => {
                        let result = if is_v2 {
                            let v2_request = v2::LoginAuthRequest::new(v2::AuthMethodId::new(
                                request.method_id.0.to_string(),
                            ))
                            .meta(request.meta.clone());
                            match request_with_timeout::<v2::LoginAuthRequest>(
                                &connection,
                                v2_request,
                                request_timeout,
                                "auth/login",
                            )
                            .await
                            {
                                Ok(_) => Ok(ee_agent_protocol::AuthenticateResponse::new()),
                                Err(error) => Err(error),
                            }
                        } else {
                            request_with_timeout(
                                &connection,
                                request,
                                request_timeout,
                                "authenticate",
                            )
                            .await
                        };
                        let _ = tx.send(result);
                    }
                    ConnectionCommand::Logout { request, tx } => {
                        let result = if is_v2 {
                            let v2_request = v2::LogoutAuthRequest::new().meta(request.meta.clone());
                            match request_with_timeout::<v2::LogoutAuthRequest>(
                                &connection,
                                v2_request,
                                request_timeout,
                                "auth/logout",
                            )
                            .await
                            {
                                Ok(_) => Ok(ee_agent_protocol::LogoutResponse::new()),
                                Err(error) => Err(error),
                            }
                        } else {
                            request_with_timeout(&connection, request, request_timeout, "logout").await
                        };
                        let _ = tx.send(result);
                    }
                    ConnectionCommand::Prompt { request, cancel, tx } => {
                        let session_id = request.session_id.clone();
                        if active_prompts.contains_key(&session_id)
                            || queued_sessions.contains(&session_id)
                        {
                            let _ = tx.send(Err(AgentError::TurnAlreadyRunning));
                            continue;
                        }
                        if active_prompts.len() >= max_concurrent_prompts {
                            queued_sessions.insert(session_id.clone());
                            queued_prompts.push_back(PendingPrompt { request, cancel, tx });
                            let _ = inner.events.send(AgentEvent::TurnQueued {
                                session_id,
                                position: queued_prompts.len(),
                            });
                            continue;
                        }
                        let prompt_ctx = PromptTaskContext {
                            connection: &connection,
                            prompt_shutdown: &prompt_shutdown_rx,
                            state_rx: &state_rx,
                            agent_id: &agent_id,
                            inner: &inner,
                            is_v2,
                        };
                        start_prompt_task(
                            &prompt_ctx,
                            &mut prompt_tasks,
                            &mut active_prompts,
                            PendingPrompt { request, cancel, tx },
                        );
                    }
                    ConnectionCommand::SteerPrompt { request, tx } => {
                        let prompt_ctx = PromptTaskContext {
                            connection: &connection,
                            prompt_shutdown: &prompt_shutdown_rx,
                            state_rx: &state_rx,
                            agent_id: &agent_id,
                            inner: &inner,
                            is_v2,
                        };
                        start_steer_task(
                            &prompt_ctx,
                            &mut steering_tasks,
                            PendingPrompt { request, cancel: watch::channel(false).1, tx },
                        );
                    }
                    ConnectionCommand::CancelSession { session_id } => {
                        if let Some(position) = queued_prompts
                            .iter()
                            .position(|pending| pending.request.session_id == session_id)
                        {
                            if let Some(pending) = queued_prompts.remove(position) {
                                queued_sessions.remove(&session_id);
                                let _ = pending.tx.send(Err(AgentError::Cancelled));

                            }
                            continue;
                        }
                        if is_v2 {
                            let _ =
                                connection.send_notification(v2_cancel_notification(&session_id));
                        } else {
                            let _ =
                                connection.send_notification(CancelNotification::new(session_id));
                        }

                    }
                    ConnectionCommand::Close => break,
                }
            }
        }
    }

    rx.close();
    let _ = prompt_shutdown_tx.send(true);
    let _ = lifecycle_shutdown_tx.send(true);
    while let Some(pending) = queued_prompts.pop_front() {
        let _ = pending.tx.send(Err(AgentError::ConnectionClosed { agent_id: agent_id.clone() }));
    }
    queued_sessions.clear();

    while let Some(completion) = prompt_tasks.next().await {
        finish_prompt_task(completion, &mut active_prompts);
    }
    while let Some(completion) = steering_tasks.next().await {
        let _ = completion.tx.send(completion.result);
    }
    while lifecycle_tasks.next().await.is_some() {}
    while let Some(command) = rx.recv().await {
        reject_command_after_shutdown(command, &agent_id);
    }
}

/*
 * Prompt tasks.  v1: the prompt response ends the turn and carries the stop
 * reason.  v2: the response is an insertion acknowledgment; the turn ends when
 * the idle `state_update` arrives (registered through `inner.v2_turn_ends`),
 * and the stop reason is taken from that update.
 */

fn finish_prompt_task(
    completion: PromptTaskCompletion,
    active_prompts: &mut HashMap<SessionId, RequestId>,
) {
    if active_prompts.get(&completion.session_id) == Some(&completion.request_id) {
        active_prompts.remove(&completion.session_id);
    }
    let _ = completion.tx.send(completion.result);
}

fn reject_command_after_shutdown(command: ConnectionCommand, agent_id: &str) {
    let error = || AgentError::ConnectionClosed { agent_id: agent_id.to_string() };
    match command {
        ConnectionCommand::NewSession { tx, .. } => {
            let _ = tx.send(Err(error()));
        }
        ConnectionCommand::LoadSession { tx, .. } => {
            let _ = tx.send(Err(error()));
        }
        ConnectionCommand::ListSessions { tx, .. } => {
            let _ = tx.send(Err(error()));
        }
        ConnectionCommand::DeleteSession { tx, .. } => {
            let _ = tx.send(Err(error()));
        }
        ConnectionCommand::ForkSession { tx, .. } => {
            let _ = tx.send(Err(error()));
        }
        ConnectionCommand::ResumeSession { tx, .. } => {
            let _ = tx.send(Err(error()));
        }
        ConnectionCommand::CloseSession { tx, .. } => {
            let _ = tx.send(Err(error()));
        }
        ConnectionCommand::SetMode { tx, .. } => {
            let _ = tx.send(Err(error()));
        }
        ConnectionCommand::SetConfigOption { tx, .. } => {
            let _ = tx.send(Err(error()));
        }
        ConnectionCommand::SetModel { tx, .. } => {
            let _ = tx.send(Err(error()));
        }
        ConnectionCommand::TurnDiff { tx, .. } => {
            let _ = tx.send(Err(error()));
        }
        ConnectionCommand::Authenticate { tx, .. } => {
            let _ = tx.send(Err(error()));
        }
        ConnectionCommand::Logout { tx, .. } => {
            let _ = tx.send(Err(error()));
        }
        ConnectionCommand::Prompt { tx, .. } => {
            let _ = tx.send(Err(error()));
        }
        ConnectionCommand::SteerPrompt { tx, .. } => {
            let _ = tx.send(Err(error()));
        }
        ConnectionCommand::CancelSession { .. } | ConnectionCommand::Close => {}
    }
}

/// Runs one non-prompt ACP request with a bounded timeout.
async fn request_with_timeout<T: ee_agent_protocol::JsonRpcRequest>(
    connection: &ConnectionTo<AgentRole>,
    request: T,
    timeout: Duration,
    method: &str,
) -> Result<T::Response, AgentError> {
    let sent = connection.send_request(request);
    tokio::time::timeout(timeout, sent.block_task())
        .await
        .map_err(|_| AgentError::RequestTimeout { method: method.to_string() })?
        .map_err(AgentError::Rpc)
}
