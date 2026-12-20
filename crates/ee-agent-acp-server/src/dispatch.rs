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
use crate::elicitation::ClientElicitationSupport;
use crate::error::{AcpServerError, ProviderError};
use crate::ids::MessageIdGenerator;
use crate::inbox::{DeliveryOutcome, PromptInbox, SteerInbox};
use crate::provider::{
    AgentProvider, LoadSessionContext, LoginContext, NewSessionContext, PromptContext,
    ProviderFuture, SetModeContext, SetModelContext,
};
use crate::request_cancel::PendingRequestCancellations;
use crate::runner::{PromptRunner, PromptRunnerContext};
use crate::server::{ActivePromptError, ActivePrompts, OutboundEvent};
use crate::session::{ServerSession, SessionStore, SessionStoreError};
use crate::updates::{UpdateSink, UpdateSinkError};
use crate::v2 as translate;
use crate::validate::{validate_absolute_paths, validate_protocol_version, validate_session_id};

/// v2 method names (the facade registry carries v1 names only; these mirror
/// the SDK's v2 agent method registry).
const V2_AUTH_LOGIN_METHOD_NAME: &str = "auth/login";
const V2_AUTH_LOGOUT_METHOD_NAME: &str = "auth/logout";

mod auth;
mod config_option;
mod prompt_flow;
mod session_actions;
mod turn_diff;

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
    /// Shared bridge factory carrying the client's advertised elicitation
    /// modes recorded during `initialize`.
    client_factory: ClientBridgeFactory,
    /// Deferred client → agent requests that can be cancelled with
    /// `$/cancel_request`.
    request_cancels: Arc<PendingRequestCancellations>,
    /// Agent-owned user message ids for v2 prompt acknowledgments.
    message_ids: Arc<Mutex<MessageIdGenerator>>,
    request_id: RequestId,
}

/// Connection-wide dependencies for constructing one [`RequestDispatcher`].
pub(crate) struct RequestDispatcherContext<P> {
    pub(crate) provider: Arc<P>,
    pub(crate) config: Arc<AcpAgentServerConfig>,
    pub(crate) sessions: Arc<SessionStore>,
    pub(crate) active_prompts: Arc<ActivePrompts>,
    pub(crate) inbox: Arc<PromptInbox>,
    pub(crate) outbound_tx: mpsc::UnboundedSender<OutboundEvent>,
    pub(crate) client_factory: ClientBridgeFactory,
    pub(crate) request_cancels: Arc<PendingRequestCancellations>,
    pub(crate) negotiated: Arc<OnceLock<ProtocolVersion>>,
    pub(crate) message_ids: Arc<Mutex<MessageIdGenerator>>,
    pub(crate) request_id: RequestId,
}

impl<P: AgentProvider> RequestDispatcher<P> {
    // Internal constructor wiring one connection's shared state (provider,
    // store, negotiated version, message ids) into the per-request dispatcher.
    pub(crate) fn new(context: RequestDispatcherContext<P>) -> Self {
        let RequestDispatcherContext {
            provider,
            config,
            sessions,
            active_prompts,
            inbox,
            outbound_tx,
            client_factory,
            request_cancels,
            negotiated,
            message_ids,
            request_id,
        } = context;
        let runner = PromptRunner::new(PromptRunnerContext {
            provider: provider.clone(),
            sessions: sessions.clone(),
            active_prompts: active_prompts.clone(),
            outbound_tx: outbound_tx.clone(),
            client_factory: client_factory.clone(),
            inbox: inbox.clone(),
            negotiated: negotiated.clone(),
        });
        Self {
            provider,
            config,
            sessions,
            active_prompts,
            inbox,
            runner,
            outbound_tx,
            negotiated,
            client_factory,
            request_cancels,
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
            ee_agent_protocol::SESSION_TURN_DIFF_METHOD_NAME => {
                DispatchOutcome::Immediate(turn_diff::dispatch(self, params).await)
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

    /// Routes one notification; `session/cancel` cancels active session work
    /// and `$/cancel_request` cancels a deferred request id.  Everything else
    /// is ignored with tracing debug.
    pub(crate) async fn dispatch_notification(&self, method: &str, params: Value) {
        if method == v2::PROTOCOL_LEVEL_METHOD_NAMES.cancel_request {
            match serde_json::from_value::<v2::CancelRequestNotification>(params) {
                Ok(notification) => {
                    let cancelled = self.request_cancels.cancel(&notification.request_id);
                    tracing::debug!(
                        request_id = ?notification.request_id,
                        cancelled,
                        "handled $/cancel_request"
                    );
                }
                Err(error) => {
                    tracing::warn!(%error, "ignoring invalid $/cancel_request notification");
                }
            }
            return;
        }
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
        let request: InitializeRequest = parse_params(params)?;
        self.client_factory.record_client_elicitation(ClientElicitationSupport::from_v1(
            request.client_capabilities.elicitation.as_ref(),
        ));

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
        let request: v2::InitializeRequest = parse_params(params)?;
        self.client_factory.record_client_elicitation(ClientElicitationSupport::from_v2(
            request.capabilities.elicitation.as_ref(),
        ));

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
        // Advertise the provider's initial commands and context usage after
        // the session is registered; updates travel the FIFO outbound path, so
        // they reach the client right after the response.
        self.emit_available_commands(&session_id, init.commands.clone())?;
        self.emit_usage(&session_id, init.usage.clone())?;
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

    /// Queues a `usage_update` notification when the provider reported a
    /// context-window snapshot for the session.
    pub(super) fn emit_usage(
        &self,
        session_id: &SessionId,
        usage: Option<ee_agent_protocol::UsageUpdate>,
    ) -> Result<(), RpcError> {
        let Some(usage) = usage else {
            return Ok(());
        };
        let update = SessionUpdate::UsageUpdate(usage);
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
    use crate::provider::{PromptResult, ProviderFuture, SessionInit, SessionTurnDiffContext};
    use crate::updates::UpdateSinkError;
    use ee_agent_protocol::{SessionTurnDiffChange, SessionTurnDiffFile, SessionTurnDiffResponse};

    struct StubProvider;

    impl AgentProvider for StubProvider {
        fn info(&self) -> ee_agent_protocol::Implementation {
            ee_agent_protocol::Implementation::new("stub", "0")
        }

        fn capabilities(&self) -> ee_agent_protocol::AgentCapabilities {
            let mut meta = serde_json::Map::new();
            meta.insert(String::from("ee"), serde_json::json!({ "mentions": true }));
            ee_agent_protocol::AgentCapabilities::default().meta(Some(meta))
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

        fn session_turn_diff(
            &self,
            ctx: SessionTurnDiffContext,
        ) -> ProviderFuture<Result<SessionTurnDiffResponse, ProviderError>> {
            Box::pin(async move {
                Ok(SessionTurnDiffResponse::new(ctx.session_id, 5).files(vec![
                    SessionTurnDiffFile::new("src/a.rs", SessionTurnDiffChange::Modified, 2, 1),
                ]))
            })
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
        RequestDispatcher::new(RequestDispatcherContext {
            provider: Arc::new(StubProvider),
            config: Arc::new(config),
            sessions,
            active_prompts: Arc::new(ActivePrompts::new()),
            inbox: Arc::new(PromptInbox::new(true, 16, 256 * 1024)),
            outbound_tx,
            client_factory,
            request_cancels: Arc::new(crate::request_cancel::PendingRequestCancellations::new()),
            negotiated: Arc::new(OnceLock::new()),
            message_ids: Arc::new(std::sync::Mutex::new(MessageIdGenerator::new("msg_user"))),
            request_id: RequestId::Number(1),
        })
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

    #[tokio::test]
    async fn initialize_v2_preserves_provider_capability_meta() {
        let dispatcher = dispatcher(Arc::new(SessionStore::new()));
        let outcome = dispatcher
            .dispatch(
                INITIALIZE_METHOD_NAME,
                serde_json::json!({
                    "protocolVersion": 2,
                    "info": { "name": "test-client", "title": "Test Client", "version": "1.0.0" },
                    "capabilities": {}
                }),
            )
            .await;
        let DispatchOutcome::Immediate(Ok(value)) = outcome else {
            panic!("expected v2 initialize response");
        };
        assert_eq!(
            value["capabilities"]["_meta"]["ee"]["mentions"],
            serde_json::json!(true),
            "provider extension meta must survive the v2 initialize translation"
        );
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

    #[tokio::test]
    async fn turn_diff_dispatch_validates_session_and_returns_bounded_rows() {
        let dispatcher = dispatcher(known_session_store());
        match dispatcher
            .dispatch(
                ee_agent_protocol::SESSION_TURN_DIFF_METHOD_NAME,
                serde_json::json!({ "sessionId": "known" }),
            )
            .await
        {
            DispatchOutcome::Immediate(Ok(value)) => {
                assert_eq!(value["sessionId"], "known");
                assert_eq!(value["turn"], 5);
                assert_eq!(value["files"][0]["path"], "src/a.rs");
                assert_eq!(value["files"][0]["additions"], 2);
                assert_eq!(value["files"][0]["deletions"], 1);
            }
            _ => panic!("expected immediate turn_diff response"),
        }

        match dispatcher
            .dispatch(
                ee_agent_protocol::SESSION_TURN_DIFF_METHOD_NAME,
                serde_json::json!({ "sessionId": "ghost" }),
            )
            .await
        {
            DispatchOutcome::Immediate(Err(error)) => {
                assert_eq!(error.code, ee_agent_protocol::ErrorCode::InvalidParams);
            }
            _ => panic!("expected unknown-session rejection"),
        }
    }
}
