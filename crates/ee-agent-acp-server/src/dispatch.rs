//! JSON-RPC request dispatch.
//!
//! Routes incoming requests to typed handlers, validates params *before*
//! any provider call, negotiates ACP v1 or draft v2 (one version per
//! connection, pinned at `initialize`), and shapes typed SDK
//! responses.  Unknown requests get `method-not-found`; notifications are
//! routed here too (`session/cancel`), everything else is ignored with
//! tracing debug.
//!
//! `session/prompt` starts a spawned provider task and defers its response
//! to the server's FIFO outbound channel, so updates emitted during the
//! prompt arrive before the prompt response.

use std::sync::{Arc, Mutex, OnceLock};

use crate::provider::ForkSessionContext;
use ee_agent_protocol::registry::{
    INITIALIZE_METHOD_NAME, SESSION_CANCEL_NOTIFICATION, SESSION_CLOSE_METHOD_NAME,
    SESSION_DELETE_METHOD_NAME, SESSION_LIST_METHOD_NAME, SESSION_LOAD_METHOD_NAME,
    SESSION_NEW_METHOD_NAME, SESSION_PROMPT_METHOD_NAME, SESSION_RESUME_METHOD_NAME,
    SESSION_SET_CONFIG_OPTION_METHOD_NAME, SESSION_SET_MODE_METHOD_NAME,
};
use ee_agent_protocol::{
    AuthenticateRequest, AuthenticateResponse, AvailableCommand, AvailableCommandsUpdate,
    CancelNotification, CloseSessionRequest, CloseSessionResponse, DeleteSessionRequest,
    DeleteSessionResponse, Error as RpcError, ForkSessionRequest, ForkSessionResponse,
    InitializeRequest, InitializeResponse, ListSessionsRequest, ListSessionsResponse,
    LoadSessionRequest, LoadSessionResponse, LogoutRequest, LogoutResponse, NewSessionRequest,
    NewSessionResponse, PromptDelivery, PromptRequest, ProtocolVersion, RequestId,
    ResumeSessionRequest, ResumeSessionResponse, SESSION_SET_MODEL_METHOD_NAME, SessionId,
    SessionInfo, SessionUpdate, SetSessionModeRequest, SetSessionModeResponse,
    SetSessionModelRequest, SetSessionModelResponse, agent_capabilities_to_v2, v2,
};
use serde::de::DeserializeOwned;
use serde_json::Value;
use tokio::sync::{mpsc, watch};

use crate::client::ClientBridgeFactory;
use crate::config::AcpAgentServerConfig;
use crate::error::{AcpServerError, ProviderError};
use crate::ids::MessageIdGenerator;
use crate::inbox::{DeliveryOutcome, PromptInbox, SteerInbox};
use crate::provider::{
    AgentProvider, LoadSessionContext, LoginContext, NewSessionContext, PromptContext,
    ProviderFuture, SetModeContext, SetModelContext,
};
use crate::runner::PromptRunner;
use crate::server::{ActivePromptError, ActivePrompts, OutboundEvent};
use crate::session::{ServerSession, SessionStore, SessionStoreError};
use crate::updates::{UpdateSink, UpdateSinkError};
use crate::v2 as translate;
use crate::validate::{validate_absolute_paths, validate_protocol_version, validate_session_id};

/// v2 method names (the facade registry carries v1 names only; these mirror
/// the SDK's v2 agent method registry).
const V2_AUTH_LOGIN_METHOD_NAME: &str = "auth/login";
const V2_AUTH_LOGOUT_METHOD_NAME: &str = "auth/logout";

mod config_option;

/// Outcome of dispatching one request.
pub(crate) enum DispatchOutcome {
    /// A response is ready to write immediately.
    Immediate(Result<Value, RpcError>),
    /// A prompt task started; its response arrives via the outbound channel.
    Deferred,
}

/// Per-request dispatcher borrowing server state.
///
/// Constructed once per incoming request; provider calls are bounded by the
/// configured `request_timeout`, and spawned prompt tasks hold `Arc` clones
/// of the state they need.
pub(crate) struct RequestDispatcher<P> {
    provider: Arc<P>,
    config: Arc<AcpAgentServerConfig>,
    sessions: Arc<SessionStore>,
    active_prompts: Arc<ActivePrompts>,
    inbox: Arc<PromptInbox>,
    runner: Arc<PromptRunner<P>>,
    outbound_tx: mpsc::UnboundedSender<OutboundEvent>,
    /// The protocol version pinned by `initialize` (one per connection).
    negotiated: Arc<OnceLock<ProtocolVersion>>,
    /// Agent-owned user message ids for v2 prompt acknowledgments.
    message_ids: Arc<Mutex<MessageIdGenerator>>,
    request_id: RequestId,
}

impl<P: AgentProvider> RequestDispatcher<P> {
    // Internal constructor wiring one connection's shared state (provider,
    // store, negotiated version, message ids) into the per-request dispatcher.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        provider: Arc<P>,
        config: Arc<AcpAgentServerConfig>,
        sessions: Arc<SessionStore>,
        active_prompts: Arc<ActivePrompts>,
        inbox: Arc<PromptInbox>,
        outbound_tx: mpsc::UnboundedSender<OutboundEvent>,
        client_factory: ClientBridgeFactory,
        negotiated: Arc<OnceLock<ProtocolVersion>>,
        message_ids: Arc<Mutex<MessageIdGenerator>>,
        request_id: RequestId,
    ) -> Self {
        let runner = PromptRunner::new(
            provider.clone(),
            sessions.clone(),
            active_prompts.clone(),
            outbound_tx.clone(),
            client_factory.clone(),
            inbox.clone(),
            negotiated.clone(),
        );
        Self {
            provider,
            config,
            sessions,
            active_prompts,
            inbox,
            runner,
            outbound_tx,
            negotiated,
            message_ids,
            request_id,
        }
    }

    /// Routes one request to its typed handler.
    pub(crate) async fn dispatch(&self, method: &str, params: Value) -> DispatchOutcome {
        match method {
            INITIALIZE_METHOD_NAME => DispatchOutcome::Immediate(self.initialize(params).await),
            SESSION_NEW_METHOD_NAME => DispatchOutcome::Immediate(self.session_new(params).await),
            SESSION_LOAD_METHOD_NAME => match self.session_load(params).await {
                Ok(outcome) => outcome,
                Err(error) => DispatchOutcome::Immediate(Err(error)),
            },
            SESSION_RESUME_METHOD_NAME => match self.session_resume(params).await {
                Ok(outcome) => outcome,
                Err(error) => DispatchOutcome::Immediate(Err(error)),
            },
            "session/fork" => DispatchOutcome::Immediate(self.session_fork(params).await),
            SESSION_LIST_METHOD_NAME => DispatchOutcome::Immediate(self.session_list(params).await),
            SESSION_DELETE_METHOD_NAME => {
                DispatchOutcome::Immediate(self.session_delete(params).await)
            }
            SESSION_CLOSE_METHOD_NAME => {
                DispatchOutcome::Immediate(self.session_close(params).await)
            }
            SESSION_SET_MODE_METHOD_NAME => {
                DispatchOutcome::Immediate(self.session_set_mode(params).await)
            }
            SESSION_SET_MODEL_METHOD_NAME => {
                DispatchOutcome::Immediate(self.session_set_model(params).await)
            }
            SESSION_SET_CONFIG_OPTION_METHOD_NAME => config_option::dispatch(self, params).await,
            SESSION_PROMPT_METHOD_NAME => match self.session_prompt(params).await {
                Ok(outcome) => outcome,
                Err(error) => DispatchOutcome::Immediate(Err(error)),
            },
            V2_AUTH_LOGIN_METHOD_NAME => DispatchOutcome::Immediate(self.auth_login(params).await),
            V2_AUTH_LOGOUT_METHOD_NAME => {
                DispatchOutcome::Immediate(self.auth_logout(params).await)
            }
            "authenticate" => DispatchOutcome::Immediate(self.authenticate_v1(params).await),
            "logout" => DispatchOutcome::Immediate(self.logout_v1(params).await),
            // `session/cancel` may arrive as a request (id present) or a
            // notification; both share the CancelNotification params shape.
            SESSION_CANCEL_NOTIFICATION => {
                DispatchOutcome::Immediate(self.session_cancel(params).await.map(|()| Value::Null))
            }
            _ => {
                tracing::debug!(method, "unknown JSON-RPC method");
                DispatchOutcome::Immediate(Err(RpcError::method_not_found()))
            }
        }
    }

    /// Routes one notification; only `session/cancel` is handled, everything
    /// else is ignored with tracing debug.
    pub(crate) async fn dispatch_notification(&self, method: &str, params: Value) {
        match method {
            SESSION_CANCEL_NOTIFICATION => {
                if let Err(error) = self.session_cancel(params).await {
                    tracing::warn!(%error, "failed to handle session/cancel notification");
                }
            }
            _ => {
                tracing::debug!(method, "ignoring notification");
            }
        }
    }

    /// `initialize`: negotiates ACP v1 or draft v2 (pinned per connection),
    /// then answers with the matching surface: v1 carries provider identity in
    /// `agentInfo`/`agentCapabilities`, v2 in the role-agnostic `info` and
    /// the session-nested `capabilities`.
    async fn initialize(&self, params: Value) -> Result<Value, RpcError> {
        let requested = raw_protocol_version(&params)?;
        validate_protocol_version(requested).map_err(|error| error.into_rpc_error())?;
        // One connection speaks exactly one version, chosen at initialize.
        match self.negotiated.get_or_init(|| requested) {
            &existing if existing == requested => {}
            _ => {
                return Err(RpcError::invalid_params().data(serde_json::json!({
                    "reason": "protocol version already negotiated for this connection",
                })));
            }
        }
        match requested {
            ProtocolVersion::V1 => self.initialize_v1(params).await,
            ProtocolVersion::V2 => self.initialize_v2(params).await,
            _ => unreachable!("validated above"),
        }
    }

    /// v1 `initialize`: the legacy role-specific response shape.
    async fn initialize_v1(&self, params: Value) -> Result<Value, RpcError> {
        // Version was already validated and pinned; the typed parse both
        // confirms the shape and is required by conformance.
        let _request: InitializeRequest = parse_params(params)?;

        let mut response = InitializeResponse::new(ProtocolVersion::V1)
            .agent_info(self.provider.info())
            .agent_capabilities(self.provider.capabilities());
        let auth_methods = v2_auth_methods_to_v1(&self.provider.auth_methods());
        if !auth_methods.is_empty() {
            response = response.auth_methods(auth_methods);
        }
        // Framework implementation metadata from config, so clients can tell
        // which framework version serves the agent.
        let framework = serde_json::to_value(&self.config.implementation)
            .map_err(|_| RpcError::internal_error())?;
        let mut meta = serde_json::Map::new();
        meta.insert("framework".to_string(), framework);
        response.meta = Some(meta);

        to_value(response)
    }

    /// v2 `initialize`: role-agnostic `info` plus the session-nested
    /// `capabilities`, translated from the provider's v1 capabilities.  No
    /// `authMethods` are advertised, so v2 clients must not call `auth/*`.
    async fn initialize_v2(&self, params: Value) -> Result<Value, RpcError> {
        let _request: v2::InitializeRequest = parse_params(params)?;

        let info = self.provider.info();
        let framework = serde_json::to_value(&self.config.implementation)
            .map_err(|_| RpcError::internal_error())?;
        let mut meta = serde_json::Map::new();
        meta.insert("framework".to_string(), framework);

        let response = v2::InitializeResponse::new(
            ProtocolVersion::V2,
            v2::Implementation::new(info.name.clone(), info.version.clone())
                .title(info.title.clone()),
        )
        .capabilities(agent_capabilities_to_v2(&self.provider.capabilities()))
        .auth_methods(self.provider.auth_methods())
        .meta(meta);

        to_value(response)
    }

    /// `session/new`: validates absolute paths, then delegates to the
    /// provider and registers the resolved session.
    async fn session_new(&self, params: Value) -> Result<Value, RpcError> {
        let request = new_session_request(params, self.is_v2())?;
        validate_absolute_paths(&request.cwd, &request.additional_directories)
            .map_err(|error| error.into_rpc_error())?;

        let ctx = NewSessionContext {
            cwd: request.cwd.clone(),
            additional_directories: request.additional_directories.clone(),
            mcp_servers: request.mcp_servers.clone(),
            metadata: request.meta.clone(),
        };
        let init = self.with_provider_timeout(self.provider.new_session(ctx)).await?;
        reject_invalid_provider_session_id(&init.session_id)?;
        let session_id = init.session_id.clone();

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
        // Advertise the provider's initial commands after the session is
        // registered; the update travels the FIFO outbound path, so it
        // reaches the client right after the response.
        self.emit_available_commands(&session_id, init.commands.clone())?;
        if self.negotiated.get() == Some(&ProtocolVersion::V2) {
            // v2 responses carry no `modes` (modes became config options).
            let response = v2::NewSessionResponse::new(session_id.0.clone()).config_options(
                translate::translate_config_options(&init.config_options.unwrap_or_default()),
            );
            to_value(response)
        } else {
            let response = NewSessionResponse::new(session_id)
                .modes(init.modes)
                .config_options(init.config_options);
            to_value(response)
        }
    }

    /// `session/load`: validates absolute paths, registers the session
    /// provisionally (so conversation-replay updates reach the client), and
    /// delegates to the provider.  The response is deferred: the provider
    /// streams the whole conversation as `session/update` notifications
    /// through its replay sink, then the queued `DeferredResponse` follows
    /// them in FIFO order (ACP v1 requires replay before the empty result).
    /// A failed load removes the provisional session.  v2 removed this
    /// method (`session/resume` + `replayFrom` replaces it), so v2
    /// connections fail closed with method-not-found.
    async fn session_load(&self, params: Value) -> Result<DispatchOutcome, RpcError> {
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
    async fn session_resume(&self, params: Value) -> Result<DispatchOutcome, RpcError> {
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
        }
        // Same command advertisement as `session/new`/`session/load`: the
        // resumed session re-advertises its available commands.
        self.emit_available_commands(&init.session_id, init.commands.clone())?;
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

        let (cancel_tx, _cancel_rx) = watch::channel(false);
        let generation = self.active_prompts.start(&session_id, cancel_tx.clone()).map_err(
            |error| match error {
                ActivePromptError::AlreadyActive(session_id) => {
                    concurrent_prompt_error(&session_id)
                }
            },
        )?;
        drop(cancel_tx);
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
        let provider = self.provider.clone();
        let sessions = self.sessions.clone();
        let active_prompts = self.active_prompts.clone();
        let outbound_tx = self.outbound_tx.clone();
        let request_id = self.request_id.clone();
        let request_timeout = self.config.request_timeout;
        let join_session_id = session_id.clone();
        let attach_session_id = session_id.clone();
        let join_request_id = request_id.clone();
        let join = tokio::spawn(async move {
            let result: Result<Value, RpcError> = async {
                let init = match tokio::time::timeout(request_timeout, provider.resume_session(ctx))
                    .await
                {
                    Ok(Ok(init)) => init,
                    Ok(Err(provider_error)) => {
                        sessions.remove(&session_id);
                        return Err(AcpServerError::Provider(provider_error).into_rpc_error());
                    }
                    Err(_) => {
                        sessions.remove(&session_id);
                        return Err(AcpServerError::RequestTimeout { request_id: join_request_id }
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
                to_value(v2::ResumeSessionResponse::new().config_options(
                    translate::translate_config_options(&init.config_options.unwrap_or_default()),
                ))
            }
            .await;
            let _ = outbound_tx.send(OutboundEvent::DeferredResponse { request_id, result });
            active_prompts.remove(&join_session_id);
        });
        self.active_prompts.attach_join(&attach_session_id, generation, join);
        Ok(())
    }

    /// `session/fork`: copies provider conversation state into a new session.
    /// The parent must be live and idle enough that its context is stable.
    async fn session_fork(&self, params: Value) -> Result<Value, RpcError> {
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
    async fn session_list(&self, params: Value) -> Result<Value, RpcError> {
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
    async fn session_set_mode(&self, params: Value) -> Result<Value, RpcError> {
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

    /// `session/prompt`: starts a cancellable prompt task for the session, or
    /// delivers it to the running turn's inbox.
    ///
    /// Unknown sessions are rejected before any provider call.  When a turn
    /// is running, the optional `delivery` field (default `steer`) decides
    /// whether the prompt joins that turn or waits for it to settle.  The v1
    /// response is deferred: the task streams updates through the FIFO
    /// outbound channel and completes it with the prompt result, so updates
    /// arrive before the response.
    async fn session_prompt(&self, params: Value) -> Result<DispatchOutcome, RpcError> {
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
    async fn session_set_model(&self, params: Value) -> Result<Value, RpcError> {
        let request: SetSessionModelRequest = parse_params(params)?;
        if self.sessions.get(&request.session_id).is_none() {
            return Err(AcpServerError::UnknownSession(request.session_id).into_rpc_error());
        }
        if self.active_prompts.contains(&request.session_id) {
            return Err(RpcError::invalid_params().data(serde_json::json!({
                "reason": "cannot switch models while a turn is running; wait for the turn to settle or cancel it",
            })));
        }
        self.with_provider_timeout(self.provider.set_model(SetModelContext {
            session_id: request.session_id,
            model_id: request.model_id,
            metadata: request.meta,
        }))
        .await?;
        to_value(SetSessionModelResponse::new())
    }

    /// `session/cancel` (notification or request form): cancels the active
    /// prompt for the session and invokes the provider's cancel hook.
    ///
    /// Never errors when no prompt is active.
    async fn session_cancel(&self, params: Value) -> Result<(), RpcError> {
        let notification: CancelNotification = parse_params(params)?;
        if let Some(join) = self.active_prompts.cancel(&notification.session_id) {
            // The prompt task observes the cancellation signal, returns a
            // `Cancelled` result, and removes its own state.
            drop(join);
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
    async fn session_close(&self, params: Value) -> Result<Value, RpcError> {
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
    async fn session_delete(&self, params: Value) -> Result<Value, RpcError> {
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

    /// v2 `auth/login`: the method id must have been advertised at
    /// `initialize`; the provider handles the actual login.  v1 connections
    /// fail closed with method-not-found (the v1 `authenticate` surface is a
    /// separate method).
    async fn auth_login(&self, params: Value) -> Result<Value, RpcError> {
        if self.negotiated.get() != Some(&ProtocolVersion::V2) {
            return Err(RpcError::method_not_found());
        }
        let request: v2::LoginAuthRequest = parse_params(params)?;
        let advertised = self.provider.auth_methods();
        if !advertised.iter().any(|method| method.method_id() == &request.method_id) {
            return Err(RpcError::invalid_params().data(serde_json::json!({
                "reason": "auth method was not advertised at initialize",
            })));
        }
        self.with_provider_timeout(self.provider.login(LoginContext {
            method_id: request.method_id.clone(),
            metadata: request.meta.clone(),
        }))
        .await?;
        to_value(v2::LoginAuthResponse::new())
    }

    /// v2 `auth/logout`: only reachable when the agent advertised auth
    /// methods (clients must not call it with an empty `authMethods` list).
    async fn auth_logout(&self, params: Value) -> Result<Value, RpcError> {
        if self.negotiated.get() != Some(&ProtocolVersion::V2) {
            return Err(RpcError::method_not_found());
        }
        let _request: v2::LogoutAuthRequest = parse_params(params)?;
        if self.provider.auth_methods().is_empty() {
            return Err(RpcError::invalid_params().data(serde_json::json!({
                "reason": "no auth methods were advertised; auth/logout is not applicable",
            })));
        }
        self.with_provider_timeout(self.provider.logout()).await?;
        to_value(v2::LogoutAuthResponse::new())
    }

    /// v1 `authenticate`: the v1 auth surface.  v2 connections fail closed
    /// with method-not-found; they use `auth/login` instead.
    async fn authenticate_v1(&self, params: Value) -> Result<Value, RpcError> {
        if self.is_v2() {
            return Err(RpcError::method_not_found());
        }
        let request: AuthenticateRequest = parse_params(params)?;
        let advertised = self.provider.auth_methods();
        let method_id = v2::AuthMethodId::new(request.method_id.0.to_string());
        if !advertised.iter().any(|method| method.method_id() == &method_id) {
            return Err(RpcError::invalid_params().data(serde_json::json!({
                "reason": "auth method was not advertised at initialize",
            })));
        }
        self.with_provider_timeout(
            self.provider.login(LoginContext { method_id, metadata: request.meta.clone() }),
        )
        .await?;
        to_value(AuthenticateResponse::new())
    }

    /// v1 `logout`: only reachable when the agent advertised auth methods.
    async fn logout_v1(&self, params: Value) -> Result<Value, RpcError> {
        if self.is_v2() {
            return Err(RpcError::method_not_found());
        }
        let _request: LogoutRequest = parse_params(params)?;
        if self.provider.auth_methods().is_empty() {
            return Err(RpcError::invalid_params().data(serde_json::json!({
                "reason": "no auth methods were advertised; logout is not applicable",
            })));
        }
        self.with_provider_timeout(self.provider.logout()).await?;
        to_value(LogoutResponse::new())
    }

    fn is_v2(&self) -> bool {
        self.negotiated.get() == Some(&ProtocolVersion::V2)
    }

    /// Creates an update sink for a live session; rejects unknown sessions.
    fn update_sink_for(&self, session_id: &SessionId) -> Result<UpdateSink, UpdateSinkError> {
        if !self.sessions.contains(session_id) {
            return Err(UpdateSinkError::UnknownSession(session_id.clone()));
        }
        Ok(UpdateSink::new(session_id.clone(), self.outbound_tx.clone()))
    }

    /// Registers a provider-resolved session, rejecting duplicate ids.
    fn register_session(&self, session: ServerSession) -> Result<(), RpcError> {
        match self.sessions.insert_new(session) {
            Ok(()) => Ok(()),
            Err(SessionStoreError::DuplicateSession(session_id)) => Err(RpcError::internal_error()
                .data(serde_json::json!({
                    "reason": format!("provider returned a duplicate session id: {session_id}"),
                }))),
        }
    }

    /// Queues an `available_commands_update` for the session when the
    /// provider exposed initial commands; empty command lists emit nothing.
    fn emit_available_commands(
        &self,
        session_id: &SessionId,
        commands: Vec<AvailableCommand>,
    ) -> Result<(), RpcError> {
        if commands.is_empty() {
            return Ok(());
        }
        let update = SessionUpdate::AvailableCommandsUpdate(AvailableCommandsUpdate::new(commands));
        self.outbound_tx
            .send(OutboundEvent::Update {
                session_id: session_id.clone(),
                update: Box::new(update),
            })
            .map_err(|_| {
                RpcError::internal_error()
                    .data(serde_json::json!({ "reason": "outbound channel closed" }))
            })
    }

    /// Runs a provider call bounded by the configured request timeout.
    async fn with_provider_timeout<T>(
        &self,
        call: ProviderFuture<Result<T, ProviderError>>,
    ) -> Result<T, RpcError> {
        match tokio::time::timeout(self.config.request_timeout, call).await {
            Ok(Ok(value)) => Ok(value),
            Ok(Err(provider_error)) => {
                Err(AcpServerError::Provider(provider_error).into_rpc_error())
            }
            Err(_) => Err(AcpServerError::RequestTimeout { request_id: self.request_id.clone() }
                .into_rpc_error()),
        }
    }
}

/// Parses typed request params, rejecting malformed shapes before any
/// provider call.
fn parse_params<T: DeserializeOwned>(params: Value) -> Result<T, RpcError> {
    serde_json::from_value(params).map_err(|source| {
        RpcError::invalid_params().data(serde_json::json!({ "reason": source.to_string() }))
    })
}

/// Reads the `protocolVersion` the client requested from raw `initialize`
/// params, before any version-specific typed parse (v1 and v2 initialize
/// params have different shapes).
fn raw_protocol_version(params: &Value) -> Result<ProtocolVersion, RpcError> {
    params
        .get("protocolVersion")
        .cloned()
        .map(|value| {
            serde_json::from_value(value).map_err(|source| {
                RpcError::invalid_params().data(serde_json::json!({ "reason": source.to_string() }))
            })
        })
        .unwrap_or_else(|| {
            Err(RpcError::invalid_params()
                .data(serde_json::json!({ "reason": "missing protocolVersion" })))
        })
}

/// Rejects provider-returned session ids that fail framework validation
/// (empty ids) as an internal error: the client did nothing wrong — the
/// provider backend returned malformed output.
/// Converts v2 auth methods to the v1 wire shape (`methodId` → `id`).  Both
/// generations describe the same terminal/agent methods; unknown future
/// variants are dropped rather than failing initialize.
fn v2_auth_methods_to_v1(methods: &[v2::AuthMethod]) -> Vec<ee_agent_protocol::AuthMethod> {
    methods
        .iter()
        .filter_map(|method| {
            let value = serde_json::to_value(method).ok()?;
            let mut value = value;
            if let Some(map) = value.as_object_mut()
                && let Some(method_id) = map.remove("methodId")
            {
                map.insert(String::from("id"), method_id);
            }
            serde_json::from_value(value).ok()
        })
        .collect()
}

/// Parses a session/new request on the negotiated surface and converts the v2
/// shape (absolute-path newtypes, discriminated MCP transports) back to the
/// v1-typed context the provider contract uses.
fn new_session_request(params: Value, is_v2: bool) -> Result<NewSessionRequest, RpcError> {
    if !is_v2 {
        return parse_params(params);
    }
    let request: v2::NewSessionRequest = parse_params(params)?;
    Ok(NewSessionRequest::new(request.cwd.0)
        .additional_directories(
            request.additional_directories.iter().map(|path| path.0.clone()).collect(),
        )
        .mcp_servers(v2_mcp_servers_to_v1(&request.mcp_servers))
        .meta(request.meta))
}

/// Parses a session/resume request on the negotiated surface.  v2 adds the
/// optional `replayFrom` cursor, which the non-replay path ignores.
fn resume_session_request(params: Value, is_v2: bool) -> Result<ResumeSessionRequest, RpcError> {
    if !is_v2 {
        return parse_params(params);
    }
    let request: v2::ResumeSessionRequest = parse_params(params)?;
    Ok(ResumeSessionRequest::new(
        ee_agent_protocol::SessionId::new(request.session_id.0.to_string()),
        request.cwd.0,
    )
    .additional_directories(
        request.additional_directories.iter().map(|path| path.0.clone()).collect(),
    )
    .mcp_servers(v2_mcp_servers_to_v1(&request.mcp_servers))
    .meta(request.meta))
}

/// Converts v2 session MCP servers back to the v1-typed list the provider
/// contract carries.  Both generations describe the same three transports;
/// entries that fail conversion are dropped with a warning instead of taking
/// down the whole session request.
fn v2_mcp_servers_to_v1(servers: &[v2::McpServer]) -> Vec<ee_agent_protocol::McpServer> {
    servers
        .iter()
        .filter_map(|server| {
            let value = serde_json::to_value(server).ok()?;
            match serde_json::from_value(value) {
                Ok(converted) => Some(converted),
                Err(error) => {
                    tracing::warn!(%error, "dropping v2 MCP server with no v1 representation");
                    None
                }
            }
        })
        .collect()
}

fn reject_invalid_provider_session_id(session_id: &SessionId) -> Result<(), RpcError> {
    validate_session_id(session_id).map_err(|error| {
        RpcError::internal_error()
            .data(serde_json::json!({ "reason": format!("provider returned an invalid session id: {error}") }))
    })
}

fn concurrent_prompt_error(session_id: &SessionId) -> RpcError {
    RpcError::invalid_params().data(serde_json::json!({
        "reason": format!("a prompt or load is already active for session {session_id}"),
    }))
}

/// Builds the provider context for a freshly started prompt.
fn prompt_context(
    session_id: SessionId,
    request: PromptRequest,
    steer: Option<SteerInbox>,
) -> PromptContext {
    let mut ctx = PromptContext::new(session_id, request.prompt);
    ctx.metadata = request.meta;
    ctx.steer = steer;
    ctx
}

/// Maps an update-sink lookup failure onto the JSON-RPC error surface.
fn unknown_session_error(error: UpdateSinkError) -> RpcError {
    match error {
        UpdateSinkError::UnknownSession(session_id) => {
            AcpServerError::UnknownSession(session_id).into_rpc_error()
        }
        other => {
            RpcError::internal_error().data(serde_json::json!({ "reason": other.to_string() }))
        }
    }
}

/// Serializes a typed response; only fails on impossible SDK serialization
/// bugs.
fn to_value<T: serde::Serialize>(value: T) -> Result<Value, RpcError> {
    serde_json::to_value(value).map_err(|_| RpcError::internal_error())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::ClientBridge;
    use crate::ids::RequestIdGenerator;
    use crate::provider::{PromptResult, ProviderFuture, SessionInit};
    use crate::updates::UpdateSinkError;

    struct StubProvider;

    impl AgentProvider for StubProvider {
        fn info(&self) -> ee_agent_protocol::Implementation {
            ee_agent_protocol::Implementation::new("stub", "0")
        }

        fn capabilities(&self) -> ee_agent_protocol::AgentCapabilities {
            ee_agent_protocol::AgentCapabilities::default()
        }

        fn new_session(
            &self,
            _ctx: NewSessionContext,
        ) -> ProviderFuture<Result<SessionInit, ProviderError>> {
            Box::pin(async { unimplemented!("stub provider") })
        }

        fn load_session(
            &self,
            _ctx: LoadSessionContext,
        ) -> ProviderFuture<Result<SessionInit, ProviderError>> {
            Box::pin(async { unimplemented!("stub provider") })
        }

        fn prompt(
            &self,
            _ctx: PromptContext,
            _sink: crate::updates::UpdateSink,
            _client: ClientBridge,
            _cancel: watch::Receiver<bool>,
        ) -> ProviderFuture<Result<PromptResult, ProviderError>> {
            Box::pin(async { unimplemented!("stub provider") })
        }

        fn cancel_session(
            &self,
            _session_id: SessionId,
        ) -> ProviderFuture<Result<(), ProviderError>> {
            Box::pin(async { unimplemented!("stub provider") })
        }

        fn close_session(
            &self,
            _session_id: SessionId,
        ) -> ProviderFuture<Result<(), ProviderError>> {
            Box::pin(async { unimplemented!("stub provider") })
        }
    }

    fn dispatcher(sessions: Arc<SessionStore>) -> RequestDispatcher<StubProvider> {
        let (outbound_tx, _outbound_rx) = mpsc::unbounded_channel();
        let config = AcpAgentServerConfig::default();
        let client_factory = ClientBridgeFactory::new(
            std::sync::Mutex::new(RequestIdGenerator::new()),
            Arc::new(crate::client::PendingRequests::new()),
            outbound_tx.clone(),
            config.request_timeout,
            Arc::new(OnceLock::new()),
        );
        RequestDispatcher::new(
            Arc::new(StubProvider),
            Arc::new(config),
            sessions,
            Arc::new(ActivePrompts::new()),
            Arc::new(PromptInbox::new(true, 16, 256 * 1024)),
            outbound_tx,
            client_factory,
            Arc::new(OnceLock::new()),
            Arc::new(std::sync::Mutex::new(MessageIdGenerator::new("msg_user"))),
            RequestId::Number(1),
        )
    }

    fn known_session_store() -> Arc<SessionStore> {
        let sessions = Arc::new(SessionStore::new());
        sessions
            .insert_new(ServerSession {
                session_id: SessionId::new("known"),
                cwd: None,
                additional_directories: Vec::new(),
                mcp_servers: Vec::new(),
                title: None,
                modes: None,
                config_options: Vec::new(),
                metadata: Value::Null,
            })
            .expect("seeds store");
        sessions
    }

    #[test]
    fn update_sink_for_rejects_unknown_session() {
        let dispatcher = dispatcher(Arc::new(SessionStore::new()));
        match dispatcher.update_sink_for(&SessionId::new("ghost")) {
            Err(UpdateSinkError::UnknownSession(session_id)) => {
                assert_eq!(session_id, SessionId::new("ghost"));
            }
            Ok(_) => panic!("expected unknown-session rejection, got a sink"),
            Err(other) => panic!("expected unknown-session rejection, got {other:?}"),
        }
    }

    #[test]
    fn update_sink_for_accepts_known_session() {
        let dispatcher = dispatcher(known_session_store());
        let sink = dispatcher.update_sink_for(&SessionId::new("known")).expect("sink");
        assert_eq!(sink.session_id(), &SessionId::new("known"));
    }

    #[test]
    fn update_sink_error_variants_are_identifiable() {
        assert_eq!(
            UpdateSinkError::UnknownSession(SessionId::new("ghost")).to_string(),
            "unknown session: ghost"
        );
        assert_eq!(
            UpdateSinkError::EmptyId("message_id").to_string(),
            "message_id must not be empty"
        );
        assert_eq!(UpdateSinkError::Closed.to_string(), "update sink is closed");
    }
}
