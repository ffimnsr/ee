//! Server runtime.
//!
//! [`AcpAgentServer`] owns the reader/dispatcher loop: every incoming
//! request is routed through [`crate::dispatch`], every response and
//! `session/update` notification is written through the transport writer
//! path.  Malformed frames are answered per JSON-RPC (`-32700` parse error,
//! `-32600` invalid request) and the loop keeps serving.  On transport close
//! (clean EOF or error) the writer path closes first, then every active
//! prompt is cancelled and awaited (bounded), then pending agent → client
//! requests fail so blocked providers can finish.
//!
//! Prompt execution runs in spawned tasks.  Each prompt gets one
//! [`crate::updates::UpdateSink`] bound to its session; updates and the
//! prompt completion both flow through a single FIFO outbound channel, so a
//! session's updates always arrive before its prompt response.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::sync::{Arc, Mutex, OnceLock};

use ee_agent_protocol::registry::SESSION_UPDATE_NOTIFICATION;
use ee_agent_protocol::{
    Error as RpcError, PromptResponse, ProtocolVersion, RawJsonRpcMessage, RawJsonRpcParams,
    RequestId, SessionId, SessionNotification, SessionUpdate, StopReason, v2,
};
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;

use crate::client::{ClientBridgeFactory, PendingRequests};
use crate::config::AcpAgentServerConfig;
use crate::dispatch::{DispatchOutcome, RequestDispatcher, RequestDispatcherContext};
use crate::error::{AcpServerError, ProviderError};
use crate::ids::{MessageIdGenerator, RequestIdGenerator};
use crate::inbox::PromptInbox;
use crate::provider::AgentProvider;
use crate::request_cancel::PendingRequestCancellations;
use crate::session::SessionStore;
use crate::transport::{AcpTransport, JsonRpcFrame, StdioTransport};
use crate::v2 as translate;

/// Methods that must never run inside a JSON-RPC batch (v2 migration guide):
/// they change which later messages are valid, and several complete through
/// the deferred outbound path.  Batches of the remaining (immediate) methods
/// are fully supported.
const BATCH_REJECTED_METHODS: &[&str] = &[
    "initialize",
    "auth/login",
    "session/new",
    "session/resume",
    "session/prompt",
    "session/load",
];

/// One item on the server's FIFO outbound channel, produced by prompt tasks
/// and drained by the run loop.
///
/// Public so the `test-utils` constructors of [`crate::updates::UpdateSink`]
/// and [`crate::client::ClientBridge`] can expose channels that capture these
/// events without a running server;
/// consumers never construct this enum themselves.
#[derive(Debug)]
pub enum OutboundEvent {
    /// One `session/update` notification to forward for a session.
    Update {
        /// The session the update pertains to.
        session_id: SessionId,
        /// The SDK update payload.
        update: Box<SessionUpdate>,
    },
    /// One v2 `session/update` notification (already in v2 wire shape).
    UpdateV2 {
        /// The session the update pertains to.
        session_id: SessionId,
        /// The v2 SDK update payload.
        update: Box<v2::SessionUpdate>,
    },
    /// A prompt finished; the loop writes its response (v1) or emits the
    /// idle `state_update` (v2, where the response was already sent).
    PromptCompleted {
        /// The session the prompt ran in.
        session_id: SessionId,
        /// The id of the `session/prompt` request this answers.
        request_id: RequestId,
        /// The provider's outcome; a provider cancellation is mapped to a
        /// deterministic `StopReason::Cancelled` result.
        result: Result<PromptResponse, ProviderError>,
    },
    /// A deferred non-prompt response finished (e.g. `session/load` with
    /// conversation replay); the loop writes it after every update the
    /// provider queued, so streamed updates always precede the response.
    DeferredResponse {
        /// The id of the request this answers.
        request_id: RequestId,
        /// The serialized result, or a JSON-RPC error.
        result: Result<serde_json::Value, ee_agent_protocol::Error>,
    },
    /// One agent → client request to write (from a prompt's `ClientBridge`).
    ClientRequest {
        /// The fully-built JSON-RPC request frame.
        frame: RawJsonRpcMessage,
    },
}

/// Why a new prompt could not start for a session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ActivePromptError {
    /// The session already has a running prompt.
    AlreadyActive(SessionId),
}

impl fmt::Display for ActivePromptError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::AlreadyActive(session_id) => {
                write!(f, "a prompt is already active for session {session_id}")
            }
        }
    }
}

/// One running prompt: its cancellation signal and join handle.
struct ActivePrompt {
    cancel: watch::Sender<bool>,
    join: Option<JoinHandle<()>>,
    generation: u64,
}

/// Registry of active prompts, one per session.
///
/// `start` reserves a session atomically (rejecting concurrent prompts),
/// `attach_join` pairs the spawned task with its entry (guarded by a
/// generation so a stale attach cannot clobber a newer prompt), `cancel`
/// flips the cancellation signal, and `remove` cleans up after the task
/// finishes.
#[derive(Default)]
pub(crate) struct ActivePrompts {
    inner: Mutex<ActivePromptsInner>,
}

#[derive(Default)]
struct ActivePromptsInner {
    prompts: HashMap<SessionId, ActivePrompt>,
    next_generation: u64,
}

impl ActivePrompts {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// Reserves a session for a new prompt; fails if one is already active.
    ///
    /// The caller supplies the cancellation sender; the task receives its
    /// receiver, so signals sent through the registry reach the running
    /// provider.
    pub(crate) fn start(
        &self,
        session_id: &SessionId,
        cancel: watch::Sender<bool>,
    ) -> Result<u64, ActivePromptError> {
        let mut inner = self.inner.lock().expect("active prompts poisoned");
        if inner.prompts.contains_key(session_id) {
            return Err(ActivePromptError::AlreadyActive(session_id.clone()));
        }
        let generation = inner.next_generation;
        inner.next_generation += 1;
        inner.prompts.insert(session_id.clone(), ActivePrompt { cancel, join: None, generation });
        Ok(generation)
    }

    /// Pairs a spawned prompt task with its registry entry.  No-op if the
    /// entry was already removed (task finished first) or replaced by a
    /// newer generation.
    pub(crate) fn attach_join(
        &self,
        session_id: &SessionId,
        generation: u64,
        join: JoinHandle<()>,
    ) {
        let mut inner = self.inner.lock().expect("active prompts poisoned");
        if let Some(entry) = inner.prompts.get_mut(session_id)
            && entry.generation == generation
        {
            entry.join = Some(join);
        }
    }

    /// Whether a session has an active prompt or load operation.
    pub(crate) fn contains(&self, session_id: &SessionId) -> bool {
        self.inner.lock().expect("active prompts poisoned").prompts.contains_key(session_id)
    }

    /// Flips the cancellation signal for a session's active prompt and
    /// returns its join handle, if any.  Returns `None` when no prompt is
    /// active (or its task already finished).
    pub(crate) fn cancel(&self, session_id: &SessionId) -> Option<JoinHandle<()>> {
        let mut inner = self.inner.lock().expect("active prompts poisoned");
        let entry = inner.prompts.get_mut(session_id)?;
        let _ = entry.cancel.send(true);
        entry.join.take()
    }

    /// Removes the session's active-prompt entry (idempotent).
    pub(crate) fn remove(&self, session_id: &SessionId) {
        self.inner.lock().expect("active prompts poisoned").prompts.remove(session_id);
    }

    /// Flips the cancellation signal for every active prompt and returns all
    /// join handles — used when the transport closes so no prompt outlives
    /// the connection.
    pub(crate) fn cancel_all(&self) -> Vec<JoinHandle<()>> {
        let mut inner = self.inner.lock().expect("active prompts poisoned");
        inner
            .prompts
            .values_mut()
            .filter_map(|entry| {
                let _ = entry.cancel.send(true);
                entry.join.take()
            })
            .collect()
    }
}

/// Agent-side server runtime for one ACP connection.
///
/// Generic over the provider; the framework owns dispatch, version
/// negotiation, the session store, active-prompt tracking, and typed
/// response shaping.
pub struct AcpAgentServer<P> {
    provider: std::sync::Arc<P>,
    config: std::sync::Arc<AcpAgentServerConfig>,
    sessions: std::sync::Arc<SessionStore>,
    active_prompts: std::sync::Arc<ActivePrompts>,
    inbox: std::sync::Arc<PromptInbox>,
    outbound_tx: Option<mpsc::UnboundedSender<OutboundEvent>>,
    outbound_rx: Option<mpsc::UnboundedReceiver<OutboundEvent>>,
    /// Pending agent → client requests; the run loop routes inbound client
    /// responses here and fails everything on transport close.
    pending: std::sync::Arc<PendingRequests>,
    /// Builds per-prompt [`ClientBridge`](crate::client::ClientBridge)
    /// handles sharing this server's id space and pending registry.
    client_factory: ClientBridgeFactory,
    /// Deferred client → agent requests that can be cancelled with
    /// `$/cancel_request` (v2 `session/resume` replay).
    request_cancels: Arc<PendingRequestCancellations>,
    /// Generates agent-owned user message ids for v2 prompt acknowledgments.
    message_ids: Arc<Mutex<MessageIdGenerator>>,
    /// Sessions with an open v2 foreground turn (`running` emitted, `idle`
    /// not yet sent). Coalesces the idle transition to once per turn.
    v2_running: Arc<Mutex<HashSet<SessionId>>>,
    /// The protocol version negotiated by `initialize`, pinned for the life
    /// of the connection (one version per connection).
    negotiated: Arc<OnceLock<ProtocolVersion>>,
}

impl<P: AgentProvider> AcpAgentServer<P> {
    /// Creates a server for the given provider and configuration.
    #[must_use]
    pub fn new(provider: P, config: AcpAgentServerConfig) -> Self {
        let (outbound_tx, outbound_rx) = mpsc::unbounded_channel();
        let negotiated: Arc<OnceLock<ProtocolVersion>> = Arc::new(OnceLock::new());
        let inbox = Arc::new(PromptInbox::new(
            config.prompt_inbox_enabled,
            config.max_pending_prompts,
            config.max_prompt_bytes,
        ));
        // v2 foreground-state reporting: while an agent → client request is
        // pending the turn is blocked on the user (`requires_action`); once it
        // resolves, foreground work runs again.  v1 connections emit nothing.
        // When the agent abandons a pending request on v2 it also notifies the
        // client with `$/cancel_request` so any pending UI prompt is dismissed.
        let notify_tx = outbound_tx.clone();
        let notify_negotiated = negotiated.clone();
        let toggle = move |session_id: &SessionId, pending: bool| {
            if notify_negotiated.get() == Some(&ProtocolVersion::V2) {
                let update = if pending {
                    crate::v2::state_requires_action()
                } else {
                    crate::v2::state_running()
                };
                let _ = notify_tx.send(OutboundEvent::UpdateV2 {
                    session_id: session_id.clone(),
                    update: Box::new(update),
                });
            }
        };
        let cancel_tx = outbound_tx.clone();
        let cancel_negotiated = negotiated.clone();
        let cancel_notifier = move |request_id: &RequestId| {
            if cancel_negotiated.get() != Some(&ProtocolVersion::V2) {
                return;
            }
            let params = match serde_json::to_value(v2::CancelRequestNotification::new(
                request_id.clone(),
            )) {
                Ok(params) => params,
                Err(error) => {
                    tracing::warn!(%error, "failed to serialize $/cancel_request");
                    return;
                }
            };
            let frame = match RawJsonRpcMessage::notification(
                v2::PROTOCOL_LEVEL_METHOD_NAMES.cancel_request.to_string(),
                params,
            ) {
                Ok(frame) => frame,
                Err(error) => {
                    tracing::warn!(%error, "failed to build $/cancel_request notification");
                    return;
                }
            };
            let _ = cancel_tx.send(OutboundEvent::ClientRequest { frame });
        };
        let pending = std::sync::Arc::new(PendingRequests::with_callbacks(toggle, cancel_notifier));
        let client_factory = ClientBridgeFactory::new(
            Mutex::new(RequestIdGenerator::new()),
            pending.clone(),
            outbound_tx.clone(),
            config.request_timeout,
            negotiated.clone(),
        );
        Self {
            provider: std::sync::Arc::new(provider),
            config: std::sync::Arc::new(config),
            sessions: std::sync::Arc::new(SessionStore::new()),
            active_prompts: std::sync::Arc::new(ActivePrompts::new()),
            inbox,
            outbound_tx: Some(outbound_tx),
            outbound_rx: Some(outbound_rx),
            pending,
            client_factory,
            request_cancels: Arc::new(PendingRequestCancellations::new()),
            message_ids: Arc::new(Mutex::new(MessageIdGenerator::new("msg_user"))),
            v2_running: Arc::new(Mutex::new(HashSet::new())),
            negotiated,
        }
    }

    /// Runs the server over stdin/stdout with the configured frame cap.
    ///
    /// Returns `Ok(())` on clean EOF and `Err` on transport failure; either
    /// way all pending state is dropped.
    pub async fn run_stdio(self) -> Result<(), AcpServerError> {
        let transport = StdioTransport::new(self.config.max_frame_bytes);
        self.run_with_transport(transport).await
    }

    /// Runs the server over an arbitrary transport (in-memory transports
    /// for tests, stdio for real servers).
    ///
    /// Reads frames until clean EOF (`Ok(())`) or a transport error
    /// (propagated).  Requests are dispatched; prompt tasks stream updates
    /// and completion through the FIFO outbound channel, so per-session
    /// update order and update-before-response order hold.  Inbound client
    /// responses are routed to the pending agent → client requests.
    ///
    /// Malformed frames are answered per JSON-RPC and the loop keeps serving:
    /// unparseable JSON gets a `-32700` parse-error response and valid JSON
    /// that is not a JSON-RPC message (including oversized frames) gets a
    /// `-32600` invalid-request response, both with a `null` id.  I/O errors
    /// stop the server.
    ///
    /// On close — clean EOF or error — the writer path is closed first, then
    /// every active prompt is cancelled and awaited (bounded), and finally
    /// every pending agent → client request is failed so blocked providers
    /// can finish; all session state is dropped with the server.
    pub async fn run_with_transport<T: AcpTransport>(
        mut self,
        mut transport: T,
    ) -> Result<(), AcpServerError> {
        let result = async {
            // The outbound receiver lives inside the run loop: when the loop
            // exits (clean EOF or error) it drops, which closes the writer
            // path — every later send by a prompt task fails with `Closed`.
            let mut outbound_rx = self.outbound_rx.take().expect("server runs once");
            loop {
                tokio::select! {
                    read = transport.read_message() => {
                        let frame = match read {
                            Ok(Some(frame)) => frame,
                            Ok(None) => break, // clean EOF: shut down
                            Err(error) => match error {
                                // JSON-RPC: answer parse errors and keep
                                // serving the rest of the stream.
                                AcpServerError::JsonParse { .. } => {
                                    tracing::warn!(%error, "responding to malformed JSON frame");
                                    self.write_result(
                                        &mut transport,
                                        RequestId::Null,
                                        Err(error.into_rpc_error()),
                                    ).await?;
                                    continue;
                                }
                                // Valid JSON that is not a JSON-RPC message
                                // (wrong shape, batch, or oversized frame).
                                AcpServerError::Protocol(_) => {
                                    tracing::warn!(%error, "responding to invalid JSON-RPC frame");
                                    self.write_result(
                                        &mut transport,
                                        RequestId::Null,
                                        Err(error.into_rpc_error()),
                                    ).await?;
                                    continue;
                                }
                                other => return Err(other),
                            },
                        };
                        match frame {
                            JsonRpcFrame::Single(RawJsonRpcMessage::Request(request)) => {
                                let id = request.id.clone();
                                let method = request.method.to_string();
                                let params = raw_params_to_value(request.params);
                                let dispatcher = self.dispatcher(id.clone());
                                match dispatcher.dispatch(&method, params).await {
                                    DispatchOutcome::Immediate(result) => {
                                        self.write_result(&mut transport, id, result).await?;
                                    }
                                    DispatchOutcome::Deferred => {
                                        // Response arrives via the outbound channel.
                                    }
                                }
                            }
                            JsonRpcFrame::Single(RawJsonRpcMessage::Notification(notification)) => {
                                let method = notification.method.to_string();
                                let params = raw_params_to_value(notification.params);
                                let dispatcher = self.dispatcher(RequestId::Null);
                                dispatcher.dispatch_notification(&method, params).await;
                            }
                            JsonRpcFrame::Single(RawJsonRpcMessage::Response(response)) => {
                                // The client answered one of our agent →
                                // client requests; resolve its pending entry.
                                self.pending.handle_response(response);
                            }
                            JsonRpcFrame::Batch(entries) => {
                                self.handle_batch(&mut transport, entries).await?;
                            }
                        }
                    }
                    event = outbound_rx.recv() => {
                        match event {
                            Some(OutboundEvent::Update { session_id, update }) => {
                                // Never emit updates for sessions the store no
                                // longer knows (closed mid-prompt).
                                if !self.sessions.contains(&session_id) {
                                    tracing::warn!(%session_id, "dropping update for unknown session");
                                    continue;
                                }
                                if self.negotiated.get() == Some(&ProtocolVersion::V2) {
                                    // v2 wire: translate each v1 update into v2
                                    // notifications; relative diff paths resolve
                                    // against the session cwd.
                                    let cwd =
                                        self.sessions.get(&session_id).and_then(|session| session.cwd);
                                    for translated in
                                        translate::translate_update_with_cwd(&update, cwd.as_deref())
                                    {
                                        self.write_v2_update(&mut transport, &session_id, translated)
                                            .await?;
                                    }
                                    continue;
                                }
                                let params = serde_json::to_value(SessionNotification::new(
                                    session_id,
                                    *update,
                                ))
                                    .map_err(|_| AcpServerError::Protocol(
                                        "failed to serialize session update".into(),
                                    ))?;
                                let frame = RawJsonRpcMessage::notification(
                                    SESSION_UPDATE_NOTIFICATION.to_string(),
                                    params,
                                ).map_err(|_| AcpServerError::Protocol(
                                    "failed to build session update notification".into(),
                                ))?;
                                transport.write_message(JsonRpcFrame::Single(frame)).await?;
                            }
                            Some(OutboundEvent::UpdateV2 { session_id, update }) => {
                                // v2-only updates must never leak onto a v1
                                // connection (guards provider misuse of the
                                // v2-only sink helpers).
                                if self.negotiated.get() != Some(&ProtocolVersion::V2) {
                                    tracing::warn!(
                                        %session_id,
                                        "dropping v2-only update on a non-v2 connection"
                                    );
                                    continue;
                                }
                                if !self.sessions.contains(&session_id) {
                                    tracing::warn!(%session_id, "dropping update for unknown session");
                                    continue;
                                }
                                if matches!(
                                    update.as_ref(),
                                    v2::SessionUpdate::StateUpdate(v2::StateUpdate::Running(_))
                                ) {
                                    self.v2_running
                                        .lock()
                                        .expect("v2 running state poisoned")
                                        .insert(session_id.clone());
                                }
                                self.write_v2_update(&mut transport, &session_id, *update).await?;
                            }
                            Some(OutboundEvent::PromptCompleted { session_id, request_id, result }) => {
                                if self.negotiated.get() == Some(&ProtocolVersion::V2) {
                                    // v2: the prompt response (the insertion
                                    // acknowledgment) was already sent; report
                                    // turn completion through one idle
                                    // `state_update` per foreground turn.
                                    // Steer-waiter completions reuse the same
                                    // result and must not emit a second idle.
                                    let turn_open = self
                                        .v2_running
                                        .lock()
                                        .expect("v2 running state poisoned")
                                        .remove(&session_id);
                                    if !turn_open {
                                        continue;
                                    }
                                    let (stop_reason, usage, recoverable, error_detail) =
                                        match result {
                                            Ok(response) => (
                                                translate::stop_reason_v2(response.stop_reason),
                                                response.usage,
                                                None,
                                                None,
                                            ),
                                            Err(ProviderError::Cancellation) => {
                                                (v2::StopReason::Cancelled, None, None, None)
                                            }
                                            Err(ProviderError::Recoverable(recoverable)) => (
                                                v2::StopReason::Refusal,
                                                None,
                                                serde_json::to_value(&recoverable).ok(),
                                                None,
                                            ),
                                            Err(provider_error) => {
                                                // The acknowledgment is already out;
                                                // no JSON-RPC error response is
                                                // possible. Report `refusal` and
                                                // carry the diagnostic in `_meta.error`
                                                // so clients surface the real failure
                                                // instead of failing silently.
                                                tracing::warn!(
                                                    %provider_error,
                                                    "v2 prompt failed after acceptance; reporting idle refusal"
                                                );
                                                (
                                                    v2::StopReason::Refusal,
                                                    None,
                                                    None,
                                                    Some(provider_error.to_string()),
                                                )
                                            }
                                        };
                                    self.write_v2_update(
                                        &mut transport,
                                        &session_id,
                                        translate::state_idle_with_error(
                                            Some(stop_reason),
                                            usage.as_ref(),
                                            recoverable.as_ref(),
                                            error_detail.as_deref(),
                                        ),
                                    )
                                    .await?;
                                    continue;
                                }
                                let response = match result {
                                    Ok(prompt_response) => RawJsonRpcMessage::response(
                                        request_id,
                                        Ok(serde_json::to_value(prompt_response).map_err(|_| {
                                            AcpServerError::Protocol(
                                                "failed to serialize prompt response".into(),
                                            )
                                        })?),
                                    ),
                                    Err(ProviderError::Cancellation) => RawJsonRpcMessage::response(
                                        request_id,
                                        // Deterministic result: ACP defines a
                                        // `cancelled` stop reason.
                                        Ok(serde_json::to_value(
                                            PromptResponse::new(StopReason::Cancelled),
                                        ).map_err(|_| AcpServerError::Protocol(
                                            "failed to serialize cancelled prompt response".into(),
                                        ))?),
                                    ),
                                    Err(provider_error) => RawJsonRpcMessage::response(
                                        request_id,
                                        Err(AcpServerError::Provider(provider_error)
                                            .into_rpc_error()),
                                    ),
                                };
                                transport.write_message(JsonRpcFrame::Single(response)).await?;
                            }
                            Some(OutboundEvent::ClientRequest { frame }) => {
                                transport.write_message(JsonRpcFrame::Single(frame)).await?;
                            }
                            Some(OutboundEvent::DeferredResponse { request_id, result }) => {
                                let response = match result {
                                    Ok(value) => RawJsonRpcMessage::response(request_id, Ok(value)),
                                    Err(error) => {
                                        RawJsonRpcMessage::response(request_id, Err(error))
                                    }
                                };
                                transport.write_message(JsonRpcFrame::Single(response)).await?;
                            }
                            None => {
                                // Unreachable while the server holds its own
                                // sender; guard anyway.
                                tracing::warn!("prompt outbound channel closed");
                                break;
                            }
                        }
                    }
                }
            }
            Ok(())
        }
        .await;
        // The reader is gone (clean EOF or error).  Tear down in order:
        // 1. Close the outbound writer path from the server side (the
        //    receiver already dropped with the run loop).
        drop(self.outbound_tx.take());
        // 2. Signal every active prompt, then fail every pending agent →
        //    client request.  Prompts blocked on a bridge call can only
        //    finish once their pending request is resolved, so both signals
        //    go out before any join is awaited.
        let joins = self.active_prompts.cancel_all();
        self.pending.fail_all(ProviderError::ClientRequestFailure("transport closed".into()));
        // 3. Await prompt cleanup (bounded) so no prompt task outlives the
        //    connection.
        for join in joins {
            let _ = tokio::time::timeout(self.config.request_timeout, join).await;
        }
        result
    }

    fn dispatcher(&self, request_id: RequestId) -> RequestDispatcher<P> {
        RequestDispatcher::new(RequestDispatcherContext {
            provider: self.provider.clone(),
            config: self.config.clone(),
            sessions: self.sessions.clone(),
            active_prompts: self.active_prompts.clone(),
            inbox: self.inbox.clone(),
            outbound_tx: self.outbound_tx.as_ref().expect("server is running").clone(),
            client_factory: self.client_factory.clone(),
            request_cancels: self.request_cancels.clone(),
            negotiated: self.negotiated.clone(),
            message_ids: self.message_ids.clone(),
            request_id,
        })
    }

    /// JSON-RPC 2.0 batch handling (required by v2 stdio): dispatches every
    /// member, never replies to notifications, keeps per-entry `-32600` error
    /// responses for invalid members (already materialized by the codec), and
    /// answers all request members with one batch response array.  Methods
    /// that change which later messages are valid — and everything that
    /// completes through the deferred outbound path — are rejected per member
    /// with `-32600`, so a batch response never waits on deferred work.
    async fn handle_batch<T: AcpTransport>(
        &self,
        transport: &mut T,
        entries: Vec<RawJsonRpcMessage>,
    ) -> Result<(), AcpServerError> {
        let mut responses: Vec<RawJsonRpcMessage> = Vec::new();
        for entry in entries {
            match entry {
                RawJsonRpcMessage::Request(request) => {
                    let id = request.id.clone();
                    let method = request.method.to_string();
                    if BATCH_REJECTED_METHODS.contains(&method.as_str()) {
                        responses.push(RawJsonRpcMessage::response(
                            id,
                            Err(RpcError::new(
                                -32600,
                                format!("{method} must not be sent inside a batch"),
                            )),
                        ));
                        continue;
                    }
                    let params = raw_params_to_value(request.params);
                    let dispatcher = self.dispatcher(id.clone());
                    match dispatcher.dispatch(&method, params).await {
                        DispatchOutcome::Immediate(result) => {
                            responses.push(RawJsonRpcMessage::response(id, result));
                        }
                        // Unreachable: batch-allowed methods all complete
                        // immediately; fail closed regardless.
                        DispatchOutcome::Deferred => {
                            responses.push(RawJsonRpcMessage::response(
                                id,
                                Err(RpcError::new(
                                    -32600,
                                    "deferred methods cannot run inside a batch",
                                )),
                            ));
                        }
                    }
                }
                RawJsonRpcMessage::Notification(notification) => {
                    let method = notification.method.to_string();
                    let params = raw_params_to_value(notification.params);
                    self.dispatcher(RequestId::Null).dispatch_notification(&method, params).await;
                }
                // The client answered one of our agent → client requests.
                RawJsonRpcMessage::Response(response) => self.pending.handle_response(response),
            }
        }
        // Batches of pure notifications produce no response at all.
        if !responses.is_empty() {
            transport.write_message(JsonRpcFrame::Batch(responses)).await?;
        }
        Ok(())
    }

    /// Writes one v2 `session/update` notification over the transport.
    async fn write_v2_update<T: AcpTransport>(
        &self,
        transport: &mut T,
        session_id: &SessionId,
        update: v2::SessionUpdate,
    ) -> Result<(), AcpServerError> {
        let notification =
            v2::UpdateSessionNotification::new(v2::SessionId::new(session_id.0.clone()), update);
        debug_assert!(
            self.negotiated.get() == Some(&ProtocolVersion::V2),
            "v2 updates must only flow on v2 connections"
        );
        let params = serde_json::to_value(notification).map_err(|_| {
            AcpServerError::Protocol("failed to serialize v2 session update".into())
        })?;
        let frame =
            RawJsonRpcMessage::notification(SESSION_UPDATE_NOTIFICATION.to_string(), params)
                .map_err(|_| {
                    AcpServerError::Protocol(
                        "failed to build v2 session update notification".into(),
                    )
                })?;
        transport.write_message(JsonRpcFrame::Single(frame)).await
    }

    async fn write_result<T: AcpTransport>(
        &self,
        transport: &mut T,
        id: RequestId,
        result: Result<serde_json::Value, RpcError>,
    ) -> Result<(), AcpServerError> {
        let frame = match result {
            Ok(value) => RawJsonRpcMessage::response(id, Ok(value)),
            Err(rpc_error) => RawJsonRpcMessage::response(id, Err(rpc_error)),
        };
        transport.write_message(JsonRpcFrame::Single(frame)).await
    }
}

/// Converts raw JSON-RPC params into a plain JSON value for typed parsing.
fn raw_params_to_value(params: Option<RawJsonRpcParams>) -> serde_json::Value {
    match params {
        None => serde_json::Value::Null,
        Some(RawJsonRpcParams::Object(map)) => serde_json::Value::Object(map),
        Some(RawJsonRpcParams::Array(array)) => serde_json::Value::Array(array),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn start_rejects_concurrent_prompt_but_allows_other_sessions() {
        let registry = ActivePrompts::new();
        let first = SessionId::new("s-1");
        let (cancel, _receiver) = watch::channel(false);
        let generation = registry.start(&first, cancel).expect("first prompt starts");
        assert_eq!(generation, 0);

        let (cancel, _receiver) = watch::channel(false);
        assert_eq!(
            registry.start(&first, cancel),
            Err(ActivePromptError::AlreadyActive(SessionId::new("s-1")))
        );

        // A different session may run a prompt in parallel.
        let second = SessionId::new("s-2");
        let (cancel, _receiver) = watch::channel(false);
        assert!(registry.start(&second, cancel).is_ok());
    }

    #[tokio::test]
    async fn cancel_flips_signal_and_returns_join() {
        let registry = ActivePrompts::new();
        let session = SessionId::new("s-1");
        let (cancel_tx, mut cancel_rx) = watch::channel(false);
        let generation = registry.start(&session, cancel_tx).expect("starts");
        let join = tokio::spawn(async move {
            let _ = cancel_rx.changed().await;
        });
        registry.attach_join(&session, generation, join);

        // The task is still running until the signal flips.
        let join = registry.cancel(&session).expect("join handle");
        join.await.expect("task finishes after cancel");
    }

    #[tokio::test]
    async fn stale_attach_join_does_not_clobber_newer_prompt() {
        let registry = ActivePrompts::new();
        let session = SessionId::new("s-1");
        let (cancel, _receiver) = watch::channel(false);
        let stale_generation = registry.start(&session, cancel).expect("first starts");

        // Simulate the first task finishing and a second prompt starting.
        registry.remove(&session);
        let (cancel, _receiver) = watch::channel(false);
        let current_generation = registry.start(&session, cancel).expect("second starts");

        // A late attach from the first prompt must not attach to the second.
        let stale_join = tokio::spawn(async {});
        registry.attach_join(&session, stale_generation, stale_join);
        let current_join = tokio::spawn(async {});
        registry.attach_join(&session, current_generation, current_join);

        // Cancelling returns the second prompt's join, not the stale one.
        assert!(registry.cancel(&session).is_some());
    }

    #[test]
    fn remove_cleans_state_for_new_prompt() {
        let registry = ActivePrompts::new();
        let session = SessionId::new("s-1");
        let (cancel, _receiver) = watch::channel(false);
        let _generation = registry.start(&session, cancel).expect("starts");
        registry.remove(&session);

        let (cancel, _receiver) = watch::channel(false);
        assert!(registry.start(&session, cancel).is_ok(), "removed state frees the session");
    }

    #[test]
    fn cancel_without_active_prompt_returns_none() {
        let registry = ActivePrompts::new();
        assert!(registry.cancel(&SessionId::new("ghost")).is_none());
        // Removing a missing session is a no-op.
        registry.remove(&SessionId::new("ghost"));
    }

    #[tokio::test]
    async fn cancel_all_flips_every_prompt_signal_and_returns_all_joins() {
        let registry = ActivePrompts::new();
        let mut receivers = Vec::new();
        for session in ["s-1", "s-2", "s-3"] {
            let session = SessionId::new(session);
            let (cancel_tx, mut cancel_rx) = watch::channel(false);
            receivers.push(cancel_rx.clone());
            let generation = registry.start(&session, cancel_tx).expect("starts");
            let join = tokio::spawn(async move {
                let _ = cancel_rx.changed().await;
            });
            registry.attach_join(&session, generation, join);
        }

        let joins = registry.cancel_all();
        assert_eq!(joins.len(), 3, "one join per active prompt");
        for join in joins {
            join.await.expect("every cancelled prompt finishes");
        }
        // Signals were flipped for every prompt: all receivers observed a
        // change.
        for receiver in &mut receivers {
            assert!(receiver.has_changed().expect("receiver live"), "signal flipped");
        }
    }

    #[test]
    fn cancel_all_without_active_prompts_returns_empty() {
        let registry = ActivePrompts::new();
        assert!(registry.cancel_all().is_empty());
    }
}
