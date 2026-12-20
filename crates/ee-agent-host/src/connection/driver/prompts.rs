//! Prompt task startup, steering, and queued-prompt dispatch.

use super::*;

/// Shared per-connection state needed to start prompt and steer tasks.
pub(super) struct PromptTaskContext<'a> {
    pub(super) connection: &'a ConnectionTo<AgentRole>,
    pub(super) prompt_shutdown: &'a watch::Receiver<bool>,
    pub(super) state_rx: &'a watch::Receiver<AgentConnectionState>,
    pub(super) agent_id: &'a str,
    pub(super) inner: &'a Arc<AgentConnectionInner>,
    pub(super) is_v2: bool,
}

/// Owned copies of the context handed to one spawned task.
struct PromptTaskRuntime {
    prompt_shutdown: watch::Receiver<bool>,
    state_rx: watch::Receiver<AgentConnectionState>,
    agent_id: String,
    connection: ConnectionTo<AgentRole>,
}

impl PromptTaskContext<'_> {
    fn runtime(&self) -> PromptTaskRuntime {
        PromptTaskRuntime {
            prompt_shutdown: self.prompt_shutdown.clone(),
            state_rx: self.state_rx.clone(),
            agent_id: self.agent_id.to_string(),
            connection: self.connection.clone(),
        }
    }
}

/// One prompt task's inputs shared by the v1 and v2 runners.
struct PromptTaskSpec<S> {
    sent: ee_agent_protocol::SentRequest<S>,
    session_id: SessionId,
    request_id: RequestId,
    cancel: watch::Receiver<bool>,
    runtime: PromptTaskRuntime,
    tx: oneshot::Sender<Result<PromptResponse, AgentError>>,
}

/// v2 prompt task adds the turn-end waiter and shared connection state.
struct V2PromptTask {
    spec: PromptTaskSpec<v2::PromptResponse>,
    inner: Arc<AgentConnectionInner>,
    end_rx: oneshot::Receiver<V2TurnEnd>,
}

pub(super) fn start_prompt_task(
    ctx: &PromptTaskContext<'_>,
    prompt_tasks: &mut FuturesUnordered<PromptTask>,
    active_prompts: &mut HashMap<SessionId, RequestId>,
    pending: PendingPrompt,
) {
    let PendingPrompt { request, cancel, tx } = pending;
    let session_id = request.session_id.clone();
    if ctx.is_v2 {
        let v2_request = v2_prompt_request(&request);
        // The turn-end oneshot is registered *before* the request goes out:
        // the SDK may dispatch follow-up notifications (chunks, the idle
        // `state_update`) before the prompt response itself is delivered to
        // the blocked task, so waiting for the ack first would miss a fast
        // idle and hang the turn.
        let (end_tx, end_rx) = oneshot::channel();
        let replace_session = session_id.clone();
        if let Some(previous) = ctx
            .inner
            .v2_turn_ends
            .lock()
            .expect("v2 turn ends poisoned")
            .insert(replace_session, end_tx)
        {
            // One active prompt per session is enforced by the driver; a
            // duplicate registration means a bug.
            drop(previous);
            tracing::warn!(%session_id, "duplicate v2 turn-end registration for one session");
        }
        let sent = ctx.connection.send_request(v2_request);
        let request_id = sent.id().clone();
        active_prompts.insert(session_id.clone(), request_id.clone());
        prompt_tasks.push(Box::pin(run_prompt_task_v2(V2PromptTask {
            spec: PromptTaskSpec {
                sent,
                session_id,
                request_id,
                cancel,
                runtime: ctx.runtime(),
                tx,
            },
            inner: ctx.inner.clone(),
            end_rx,
        })));
        return;
    }
    let sent = ctx.connection.send_request(request);
    let request_id = sent.id().clone();
    active_prompts.insert(session_id.clone(), request_id.clone());
    prompt_tasks.push(Box::pin(run_prompt_task(PromptTaskSpec {
        sent,
        session_id,
        request_id,
        cancel,
        runtime: ctx.runtime(),
        tx,
    })));
}

pub(super) fn start_steer_task(
    ctx: &PromptTaskContext<'_>,
    steering_tasks: &mut FuturesUnordered<PromptTask>,
    pending: PendingPrompt,
) {
    let session_id = pending.request.session_id.clone();
    if ctx.is_v2 {
        // A delivery prompt is acknowledged immediately on v2; the joined
        // turn's completion arrives through `session/update`, so waiting for
        // the session's single turn-end waiter would steal the main turn's
        // signal.  The acknowledgment is the delivery receipt.
        let request = v2_prompt_request(&pending.request);
        let sent = ctx.connection.send_request(request);
        let request_id = sent.id().clone();
        steering_tasks.push(Box::pin(run_steer_task_v2(
            sent,
            session_id,
            request_id,
            ctx.prompt_shutdown.clone(),
            ctx.state_rx.clone(),
            ctx.agent_id.to_string(),
            pending.tx,
        )));
        return;
    }
    let sent = ctx.connection.send_request(pending.request);
    let request_id = sent.id().clone();
    // A steer/queue delivery is not cancellable from the host's turn
    // reservation; `session/cancel` on the agent closes it.
    let (_cancel_tx, cancel_rx) = watch::channel(false);
    steering_tasks.push(Box::pin(run_prompt_task(PromptTaskSpec {
        sent,
        session_id,
        request_id,
        cancel: cancel_rx,
        runtime: ctx.runtime(),
        tx: pending.tx,
    })));
}

/// v2 delivery prompt: the ack is the terminal result for the caller; the
/// joined turn keeps streaming through the regular event path.
async fn run_steer_task_v2(
    sent: ee_agent_protocol::SentRequest<v2::PromptResponse>,
    session_id: SessionId,
    request_id: RequestId,
    prompt_shutdown: watch::Receiver<bool>,
    state_rx: watch::Receiver<AgentConnectionState>,
    agent_id: String,
    tx: oneshot::Sender<Result<PromptResponse, AgentError>>,
) -> PromptTaskCompletion {
    let shutdown = wait_for_true(prompt_shutdown);
    let result = tokio::select! {
        biased;
        () = shutdown => Err(AgentError::ConnectionClosed { agent_id }),
        response = sent.block_task() => match response {
            Ok(_ack) => Ok(PromptResponse::new(StopReason::EndTurn)),
            Err(_error) if matches!(*state_rx.borrow(), AgentConnectionState::Closed(_)) => {
                Err(AgentError::ConnectionClosed { agent_id })
            }
            Err(error) => Err(AgentError::Rpc(error)),
        },
    };
    PromptTaskCompletion { session_id, request_id, result, tx }
}

pub(super) fn dispatch_queued_prompts(
    ctx: &PromptTaskContext<'_>,
    prompt_tasks: &mut FuturesUnordered<PromptTask>,
    active_prompts: &mut HashMap<SessionId, RequestId>,
    queued_prompts: &mut VecDeque<PendingPrompt>,
    queued_sessions: &mut HashSet<SessionId>,
    max_concurrent_prompts: usize,
) {
    while active_prompts.len() < max_concurrent_prompts {
        let Some(pending) = queued_prompts.pop_front() else {
            break;
        };
        queued_sessions.remove(&pending.request.session_id);
        let _ = ctx
            .inner
            .events
            .send(AgentEvent::TurnDispatched { session_id: pending.request.session_id.clone() });
        start_prompt_task(ctx, prompt_tasks, active_prompts, pending);
    }
}

async fn run_prompt_task(spec: PromptTaskSpec<PromptResponse>) -> PromptTaskCompletion {
    let PromptTaskSpec { sent, session_id, request_id, cancel, runtime, tx } = spec;
    let PromptTaskRuntime { prompt_shutdown, state_rx, agent_id, connection } = runtime;
    let cancelled = wait_for_true(cancel);
    let shutdown = wait_for_true(prompt_shutdown);
    let result = tokio::select! {
        biased;
        () = shutdown => {
            let _ = connection.send_cancel_request(request_id.clone());
            Err(AgentError::ConnectionClosed { agent_id: agent_id.clone() })
        }
        () = cancelled => {
            let _ = connection.send_cancel_request(request_id.clone());
            Err(AgentError::Cancelled)
        }
        response = sent.block_task() => {
            match response {
                Ok(response) => Ok(response),
                Err(_error) if matches!(*state_rx.borrow(), AgentConnectionState::Closed(_)) => {
                    Err(AgentError::ConnectionClosed { agent_id: agent_id.clone() })
                }
                Err(error) => {
                    tracing::warn!(agent_id, ?error, "prompt block_task failed");
                    Err(AgentError::Rpc(error))
                }
            }
        }
    };
    PromptTaskCompletion { session_id, request_id, result, tx }
}

/// v2 prompt: the acknowledgment response is not the end of the turn.  Once
/// the ack arrives, the turn stays open — and `active_prompts` stays
/// occupied — until the idle `state_update` resolves `inner.v2_turn_ends`
/// with the agent's stop reason.
///
/// The response and notifications share one transport and are processed in
/// stream order, so the ack always resolves before the idle update that
/// follows it in-band; a defensive debug log covers the impossible case where
/// a stop reason raced ahead of registration.
async fn run_prompt_task_v2(task: V2PromptTask) -> PromptTaskCompletion {
    let V2PromptTask { spec, inner, end_rx } = task;
    let PromptTaskSpec { sent, session_id, request_id, cancel, runtime, tx } = spec;
    let PromptTaskRuntime { prompt_shutdown, state_rx, agent_id, connection } = runtime;
    let cancelled = wait_for_true(cancel.clone());
    let shutdown = wait_for_true(prompt_shutdown.clone());
    // Fresh futures for the post-ack wait: the outer select consumed its own
    // copies above.
    let stop_cancelled = wait_for_true(cancel);
    let stop_shutdown = wait_for_true(prompt_shutdown);
    let result = tokio::select! {
        biased;
        () = shutdown => {
            inner.v2_turn_ends.lock().expect("v2 turn ends poisoned").remove(&session_id);
            let _ = connection.send_cancel_request(request_id.clone());
            Err(AgentError::ConnectionClosed { agent_id: agent_id.clone() })
        }
        () = cancelled => {
            inner.v2_turn_ends.lock().expect("v2 turn ends poisoned").remove(&session_id);
            let _ = connection.send_cancel_request(request_id.clone());
            Err(AgentError::Cancelled)
        }
        response = sent.block_task() => {
            match response {
                Ok(_ack) => {
                    // Turn accepted; the turn ends when the inbound idle
                    // `state_update` fires the oneshot registered before the
                    // request was sent.
                    let stop = tokio::select! {
                        () = stop_shutdown => {
                            inner.v2_turn_ends.lock().expect("v2 turn ends poisoned").remove(&session_id);
                            let _ = connection.send_cancel_request(request_id.clone());
                            Err(AgentError::ConnectionClosed { agent_id: agent_id.clone() })
                        }
                        () = stop_cancelled => {
                            inner.v2_turn_ends.lock().expect("v2 turn ends poisoned").remove(&session_id);
                            Err(AgentError::Cancelled)
                        }
                        reason = end_rx => {
                            match reason {
                                Ok(end) => {
                                    if let Some(recoverable) = end.recoverable {
                                        // The prompt was already acknowledged;
                                        // surface the pause through a JSON-RPC
                                        // error value so the host thread emits
                                        // `TurnPausedRecoverable` exactly like
                                        // the v1 surface.
                                        Err(AgentError::Rpc(
                                            ee_agent_protocol::Error::new(
                                                -32603,
                                                String::from("recoverable turn interruption"),
                                            )
                                            .data(serde_json::json!({
                                                "recoverable": recoverable,
                                            })),
                                        ))
                                    } else if let Some(error) = end.error {
                                        Err(AgentError::Rpc(ee_agent_protocol::Error::new(
                                            -32603, error,
                                        )))
                                    } else {
                                        // v1 stop reasons and v2 stop reasons
                                        // share their variant set; usage is
                                        // carried on the idle state update.
                                        let mut response = PromptResponse::new(end.stop_reason);
                                        if let Some(usage) = end.usage {
                                            response = response.usage(usage);
                                        }
                                        Ok(response)
                                    }
                                }
                                Err(_) => {
                                    tracing::warn!(%session_id, "v2 idle state update never arrived");
                                    Err(AgentError::ConnectionClosed { agent_id: agent_id.clone() })
                                }
                            }
                        }
                    };
                    stop
                }
                Err(error) => {
                    inner.v2_turn_ends.lock().expect("v2 turn ends poisoned").remove(&session_id);
                    if matches!(*state_rx.borrow(), AgentConnectionState::Closed(_)) {
                        Err(AgentError::ConnectionClosed { agent_id: agent_id.clone() })
                    } else {
                        tracing::warn!(agent_id, ?error, "v2 prompt block_task failed");
                        Err(AgentError::Rpc(error))
                    }
                }
            }
        }
    };
    PromptTaskCompletion { session_id, request_id, result, tx }
}
