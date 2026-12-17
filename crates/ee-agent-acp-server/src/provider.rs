//! Provider-facing API.
//!
//! Providers implement [`AgentProvider`] to supply business logic; the
//! framework owns JSON-RPC dispatch, version negotiation, the session store,
//! and typed response shaping.  The trait is deliberately independent of
//! OpenRouter or any specific backend.
//!
//! Context structs carry validated request data; [`SessionInit`] and
//! [`PromptResult`] are the provider-side results the server converts into
//! SDK wire responses.  None of these are ACP wire structs — all wire types
//! stay SDK-backed via [`ee_agent_protocol`] re-exports.

use std::future::Future;
use std::pin::Pin;

use ee_agent_protocol::{
    AgentCapabilities, AvailableCommand, ContentBlock, Implementation, McpServer, Meta,
    SessionConfigId, SessionConfigOption, SessionConfigOptionValue, SessionId, SessionModeId,
    SessionModeState, SessionTurnDiffResponse, UsageUpdate,
};
use tokio::sync::watch;

use crate::client::ClientBridge;
use crate::error::ProviderError;
use crate::inbox::SteerInbox;
use crate::updates::UpdateSink;

/// Boxed future returned by provider trait methods.
///
/// The box keeps the trait object-safe without depending on `async-trait`.
pub type ProviderFuture<T> = Pin<Box<dyn Future<Output = T> + Send + 'static>>;

/// Validated input for [`AgentProvider::new_session`].
///
/// Constructed by the framework; providers only read it.  Non-exhaustive so
/// future request metadata can be added without breaking providers.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct NewSessionContext {
    /// The session working directory.  Always absolute (validated before the
    /// provider is invoked).
    pub cwd: std::path::PathBuf,
    /// Additional workspace roots.  Always absolute (validated before the
    /// provider is invoked).
    pub additional_directories: Vec<std::path::PathBuf>,
    /// MCP servers the client asked the session to connect to.
    pub mcp_servers: Vec<McpServer>,
    /// Raw `_meta` from the `session/new` request, if present.
    pub metadata: Option<Meta>,
}

impl NewSessionContext {
    /// Creates a context with the given working directory and no additional
    /// directories, MCP servers, or metadata.
    #[must_use]
    pub fn new(cwd: impl Into<std::path::PathBuf>) -> Self {
        Self {
            cwd: cwd.into(),
            additional_directories: Vec::new(),
            mcp_servers: Vec::new(),
            metadata: None,
        }
    }
}

/// Validated input for [`AgentProvider::load_session`].
///
/// Constructed by the framework; providers only read it.  Non-exhaustive so
/// future request metadata can be added without breaking providers.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct LoadSessionContext {
    /// The session id the client wants to load.
    pub session_id: SessionId,
    /// The session working directory.  Always absolute (validated before the
    /// provider is invoked).
    pub cwd: std::path::PathBuf,
    /// Additional workspace roots.  Always absolute (validated before the
    /// provider is invoked).
    pub additional_directories: Vec<std::path::PathBuf>,
    /// MCP servers the client asked the session to connect to.
    pub mcp_servers: Vec<McpServer>,
    /// Raw `_meta` from the `session/load` request, if present.
    pub metadata: Option<Meta>,
    /// Sink for ACP v1 conversation replay: the provider streams the whole
    /// conversation as `session/update` notifications before the load
    /// response is sent.  `session/resume` (which must NOT replay) leaves
    /// this unset.
    pub replay_sink: Option<UpdateSink>,
}

impl LoadSessionContext {
    /// Creates a context with the given session id and working directory and
    /// no additional directories, MCP servers, or metadata.
    #[must_use]
    pub fn new(session_id: impl Into<SessionId>, cwd: impl Into<std::path::PathBuf>) -> Self {
        Self {
            session_id: session_id.into(),
            cwd: cwd.into(),
            additional_directories: Vec::new(),
            mcp_servers: Vec::new(),
            metadata: None,
            replay_sink: None,
        }
    }

    /// Sets the conversation-replay sink (ACP v1 `session/load`).
    #[must_use]
    pub fn with_replay_sink(mut self, sink: UpdateSink) -> Self {
        self.replay_sink = Some(sink);
        self
    }
}

/// Input for [`AgentProvider::fork_session`].
///
/// Constructed by the framework; providers only read it.  Non-exhaustive so
/// future fork metadata can be added without breaking providers.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct ForkSessionContext {
    /// The existing session whose context is copied.
    pub parent_session_id: SessionId,
    /// The working directory for the forked session.  Always absolute.
    pub cwd: std::path::PathBuf,
    /// Additional workspace roots.  Always absolute.
    pub additional_directories: Vec<std::path::PathBuf>,
    /// MCP servers the client asked the forked session to connect to.
    pub mcp_servers: Vec<McpServer>,
    /// Raw `_meta` from the `session/fork` request, if present.
    pub metadata: Option<Meta>,
}

impl ForkSessionContext {
    /// Creates a context with the parent session id and working directory.
    #[must_use]
    pub fn new(
        parent_session_id: impl Into<SessionId>,
        cwd: impl Into<std::path::PathBuf>,
    ) -> Self {
        Self {
            parent_session_id: parent_session_id.into(),
            cwd: cwd.into(),
            additional_directories: Vec::new(),
            mcp_servers: Vec::new(),
            metadata: None,
        }
    }
}

/// Validated input for [`AgentProvider::prompt`] (prompt dispatch lands in a later
/// phase).
///
/// Constructed by the framework; providers only read it.  Non-exhaustive so
/// future prompt metadata can be added without breaking providers.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct PromptContext {
    /// The session receiving the prompt.
    pub session_id: SessionId,
    /// The content blocks composing the user's message.
    pub prompt: Vec<ContentBlock>,
    /// Raw `_meta` from the `session/prompt` request, if present.
    pub metadata: Option<Meta>,
    /// Mid-turn steer channel.  The provider drains it at each step boundary;
    /// `None` means the server's prompt inbox is disabled.
    pub steer: Option<SteerInbox>,
}

impl PromptContext {
    /// Creates a context with the given session id and prompt content and no
    /// metadata or steer channel.
    #[must_use]
    pub fn new(session_id: impl Into<SessionId>, prompt: Vec<ContentBlock>) -> Self {
        Self { session_id: session_id.into(), prompt, metadata: None, steer: None }
    }

    /// Attaches the running turn's steer channel.
    #[must_use]
    pub fn with_steer(mut self, steer: SteerInbox) -> Self {
        self.steer = Some(steer);
        self
    }
}

/// Validated input for [`AgentProvider::set_mode`].
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct SetModeContext {
    /// Session receiving the selected mode.
    pub session_id: SessionId,
    /// Advertised mode identifier selected by the client.
    pub mode_id: SessionModeId,
    /// Raw `_meta` from the `session/set_mode` request, if present.
    pub metadata: Option<Meta>,
}

impl SetModeContext {
    /// Creates a context with the selected mode and no metadata.
    #[must_use]
    pub fn new(session_id: impl Into<SessionId>, mode_id: impl Into<SessionModeId>) -> Self {
        Self { session_id: session_id.into(), mode_id: mode_id.into(), metadata: None }
    }
}

/// Validated input for [`AgentProvider::set_model`].
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct SetModelContext {
    /// Session whose model changes.
    pub session_id: SessionId,
    /// Registry id of the target model.
    pub model_id: String,
    /// Raw `_meta` from the `session/set_model` request, if present.
    pub metadata: Option<Meta>,
}

impl SetModelContext {
    /// Creates a context with the target model and no metadata.
    #[must_use]
    pub fn new(session_id: impl Into<SessionId>, model_id: impl Into<String>) -> Self {
        Self { session_id: session_id.into(), model_id: model_id.into(), metadata: None }
    }
}

/// Validated input for [`AgentProvider::session_turn_diff`].
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct SessionTurnDiffContext {
    /// Session whose captured turn is queried.
    pub session_id: SessionId,
    /// Turn sequence; `None` selects the latest captured turn.
    pub turn: Option<u64>,
    /// Whether the provider should include unified patches.
    pub include_patches: bool,
    /// Optional display-path filter for one changed file.
    pub path: Option<String>,
    /// Raw `_meta` from the `session/turn_diff` request, if present.
    pub metadata: Option<Meta>,
}

impl SessionTurnDiffContext {
    /// Creates a summary request for the latest settled turn.
    #[must_use]
    pub fn new(session_id: impl Into<SessionId>) -> Self {
        Self {
            session_id: session_id.into(),
            turn: None,
            include_patches: false,
            path: None,
            metadata: None,
        }
    }
}

/// Validated input for [`AgentProvider::set_config_option`].
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct SetConfigOptionContext {
    /// Session whose configuration changes.
    pub session_id: SessionId,
    /// The advertised configuration option id.
    pub config_id: SessionConfigId,
    /// The new value, already shaped by the client's selection.
    pub value: SessionConfigOptionValue,
    /// Raw `_meta` from the request, if present.
    pub metadata: Option<Meta>,
}

impl SetConfigOptionContext {
    /// Creates a context with no metadata.
    #[must_use]
    pub fn new(
        session_id: impl Into<SessionId>,
        config_id: impl Into<SessionConfigId>,
        value: impl Into<SessionConfigOptionValue>,
    ) -> Self {
        Self {
            session_id: session_id.into(),
            config_id: config_id.into(),
            value: value.into(),
            metadata: None,
        }
    }
}

/// Validated input for [`AgentProvider::login`] (v2 `auth/login`).
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct LoginContext {
    /// The advertised authentication method the client selected.
    pub method_id: ee_agent_protocol::v2::AuthMethodId,
    /// Raw `_meta` from the `auth/login` request, if present.
    pub metadata: Option<Meta>,
}

impl LoginContext {
    /// Creates a context for the selected authentication method.
    #[must_use]
    pub fn new(method_id: impl Into<ee_agent_protocol::v2::AuthMethodId>) -> Self {
        Self { method_id: method_id.into(), metadata: None }
    }
}

/// Result of creating or loading a session.
///
/// The server converts this into the SDK `NewSessionResponse` /
/// `LoadSessionResponse` wire shape and registers the session in its store.
/// The SDK has no `SessionInit` wire struct, so this is a provider-contract
/// type, not a wire type.  Non-exhaustive so future session metadata can be
/// added without breaking providers; construct with [`SessionInit::new`].
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct SessionInit {
    /// The resolved session id, used in all subsequent requests.
    pub session_id: SessionId,
    /// Human-readable session title (surfaced in `session/list`).
    pub title: Option<String>,
    /// Available commands for this session, advertised through an
    /// `available_commands_update` after the session is registered.
    pub commands: Vec<AvailableCommand>,
    /// Initial mode state, when the SDK advertises mode support.
    pub modes: Option<SessionModeState>,
    /// Initial session configuration options, when the SDK advertises them.
    pub config_options: Option<Vec<SessionConfigOption>>,
    /// Initial context-window usage snapshot, emitted as a `usage_update`
    /// notification once the session is registered.
    pub usage: Option<UsageUpdate>,
}

impl SessionInit {
    /// Builds a session init with the resolved session id.
    #[must_use]
    pub fn new(session_id: impl Into<SessionId>) -> Self {
        Self {
            session_id: session_id.into(),
            title: None,
            commands: Vec::new(),
            modes: None,
            config_options: None,
            usage: None,
        }
    }

    /// Sets the human-readable session title.
    #[must_use]
    pub fn title(mut self, title: impl Into<String>) -> Self {
        self.title = Some(title.into());
        self
    }

    /// Sets the available commands for this session (advertised through
    /// `available_commands_update` after the session is registered).
    #[must_use]
    pub fn commands(mut self, commands: Vec<AvailableCommand>) -> Self {
        self.commands = commands;
        self
    }

    /// Sets the initial mode state.
    #[must_use]
    pub fn modes(mut self, modes: impl Into<Option<SessionModeState>>) -> Self {
        self.modes = modes.into();
        self
    }

    /// Sets the initial session configuration options.
    #[must_use]
    pub fn config_options(
        mut self,
        config_options: impl Into<Option<Vec<SessionConfigOption>>>,
    ) -> Self {
        self.config_options = config_options.into();
        self
    }

    /// Sets the initial context-window usage snapshot (emitted as a
    /// `usage_update` once the session is registered).
    #[must_use]
    pub fn usage(mut self, usage: impl Into<Option<UsageUpdate>>) -> Self {
        self.usage = usage.into();
        self
    }
}

/// Result of one prompt turn.
///
/// The SDK's `PromptResponse` carries exactly the ACP stop reason and (when
/// enabled) usage metadata, so the provider returns it directly; the server
/// shapes the wire response in the prompt-dispatch phase.
pub type PromptResult = ee_agent_protocol::PromptResponse;

/// Business logic for one agent.
///
/// All methods are async and boxed ([`ProviderFuture`]); the framework
/// applies timeouts and converts failures into JSON-RPC errors.  Providers
/// must be `Send + Sync + 'static` so the server can move them across tasks.
pub trait AgentProvider: Send + Sync + 'static {
    /// Agent identity advertised in `initialize` responses.
    fn info(&self) -> Implementation;

    /// Agent capabilities advertised in `initialize` responses.
    fn capabilities(&self) -> AgentCapabilities;

    /// Creates a new session from validated request data.
    fn new_session(
        &self,
        ctx: NewSessionContext,
    ) -> ProviderFuture<Result<SessionInit, ProviderError>>;

    /// Loads an existing session from validated request data.
    fn load_session(
        &self,
        ctx: LoadSessionContext,
    ) -> ProviderFuture<Result<SessionInit, ProviderError>>;

    /// Resumes an existing session without replaying the conversation (ACP
    /// v1 `session/resume`): restores the session context so the client can
    /// continue sending prompts.  Providers with no distinct resume path may
    /// rely on the default, which restores exactly like [`Self::load_session`]
    /// (minus replay).
    fn resume_session(
        &self,
        ctx: LoadSessionContext,
    ) -> ProviderFuture<Result<SessionInit, ProviderError>> {
        self.load_session(ctx)
    }

    /// Forks an existing session into a new one (`session/fork`).  Providers
    /// that advertise `session.fork` must implement this; the default rejects
    /// the request.
    fn fork_session(
        &self,
        _ctx: ForkSessionContext,
    ) -> ProviderFuture<Result<SessionInit, ProviderError>> {
        Box::pin(async {
            Err(ProviderError::InvalidRequest(
                "session/fork is not supported by this provider".to_string(),
            ))
        })
    }

    /// Processes one prompt turn, streaming updates through `sink` and
    /// making agent → client requests through `client` (see
    /// [`ClientBridge`]); `cancel` flips when the session is closed or the
    /// prompt is cancelled.
    fn prompt(
        &self,
        ctx: PromptContext,
        sink: UpdateSink,
        client: ClientBridge,
        cancel: watch::Receiver<bool>,
    ) -> ProviderFuture<Result<PromptResult, ProviderError>>;

    /// Applies an advertised session mode. Providers that do not implement
    /// mode behavior reject mode changes rather than accepting inert state.
    fn set_mode(&self, _ctx: SetModeContext) -> ProviderFuture<Result<(), ProviderError>> {
        Box::pin(async {
            Err(ProviderError::InvalidRequest(
                "session/set_mode is not supported by this provider".to_string(),
            ))
        })
    }

    /// Switches the session's model on an idle session. Providers that do not
    /// support mid-session switching keep the default rejection.
    fn set_model(&self, _ctx: SetModelContext) -> ProviderFuture<Result<(), ProviderError>> {
        Box::pin(async {
            Err(ProviderError::InvalidRequest(
                "session/set_model is not supported by this provider".to_string(),
            ))
        })
    }

    /// Reports changed files and bounded diffs for one settled workspace
    /// snapshot turn. Providers without per-turn snapshots keep the default
    /// rejection.
    fn session_turn_diff(
        &self,
        _ctx: SessionTurnDiffContext,
    ) -> ProviderFuture<Result<SessionTurnDiffResponse, ProviderError>> {
        Box::pin(async {
            Err(ProviderError::InvalidRequest(
                "per-turn workspace changes are not supported by this provider".to_string(),
            ))
        })
    }

    /// Applies one advertised session configuration option and returns the
    /// updated option list. Providers that advertise no options keep the
    /// default rejection.
    fn set_config_option(
        &self,
        _ctx: SetConfigOptionContext,
    ) -> ProviderFuture<Result<Vec<SessionConfigOption>, ProviderError>> {
        Box::pin(async {
            Err(ProviderError::InvalidRequest(
                "session/set_config_option is not supported by this provider".to_string(),
            ))
        })
    }

    /// Current context-window usage snapshot for a live session, used to
    /// re-emit `usage_update` after model switches.
    fn session_usage(&self, _session_id: &SessionId) -> Option<UsageUpdate> {
        None
    }

    /// Authentication methods advertised in the v2 `initialize` response.
    /// Empty (the default) means the agent advertises no auth surface and v2
    /// clients must not call `auth/login` / `auth/logout`.
    fn auth_methods(&self) -> Vec<ee_agent_protocol::v2::AuthMethod> {
        Vec::new()
    }

    /// Handles v2 `auth/login` for one advertised method.  Providers that
    /// advertise [`Self::auth_methods`] must implement this; the default
    /// rejects the login.
    fn login(&self, _ctx: LoginContext) -> ProviderFuture<Result<(), ProviderError>> {
        Box::pin(async {
            Err(ProviderError::InvalidRequest(
                "auth/login is not supported by this provider".to_string(),
            ))
        })
    }

    /// Handles v2 `auth/logout`.  Providers that advertise
    /// [`Self::auth_methods`] must implement this; the default rejects logout.
    fn logout(&self) -> ProviderFuture<Result<(), ProviderError>> {
        Box::pin(async {
            Err(ProviderError::InvalidRequest(
                "auth/logout is not supported by this provider".to_string(),
            ))
        })
    }

    /// Releases provider state for a cancelled session (prompt dispatch
    /// calls this when `session/cancel` arrives).
    fn cancel_session(&self, session_id: SessionId) -> ProviderFuture<Result<(), ProviderError>>;

    /// Releases provider state for a closed session.
    fn close_session(&self, session_id: SessionId) -> ProviderFuture<Result<(), ProviderError>>;
}
