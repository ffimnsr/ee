//! Shared test harness for the integration test binaries: a recording fake
//! provider with per-session prompt behaviors, a server-over-memory-
//! transport spawner, and frame/response helpers.
//!
//! Each integration-test binary compiles this module separately and uses a
//! different subset, so dead-code tracking is module-wide here.
#![allow(dead_code)]

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::Duration;

pub use ee_agent_acp_server::{
    AcpAgentServer, AcpAgentServerConfig, AcpServerError, AgentProvider, ClientBridge,
    ForkSessionContext, JsonRpcFrame, LoadSessionContext, LoginContext, MemoryTransport,
    MemoryTransportHandle, NewSessionContext, PromptContext, PromptResult, ProviderError,
    ProviderFuture, SessionInit, SetConfigOptionContext, SetModeContext, SetModelContext,
    UpdateSink,
};
use ee_agent_protocol::{
    AgentCapabilities, AvailableCommand, ContentBlock, ContentChunk, CreateElicitationRequest,
    CreateTerminalRequest, ElicitationFormMode, ElicitationMode, ElicitationSchema,
    ElicitationScope, ElicitationSessionScope, ElicitationUrlMode, Error as RpcError,
    Implementation, McpCapabilities, MessageId, MessageMcpRequest, PlanEntry, PlanEntryPriority,
    PlanEntryStatus, RawJsonRpcMessage, RawJsonRpcParams, ReadTextFileRequest, RequestId, Response,
    SessionCapabilities, SessionCloseCapabilities, SessionConfigKind, SessionConfigOption,
    SessionConfigOptionValue, SessionForkCapabilities, SessionId, SessionListCapabilities,
    SessionModeState, SessionUpdate, StopReason, TextContent, ToolCallContent, ToolKind,
};
use serde_json::{Value, json};
use tokio::sync::watch;

/// How the fake provider behaves for one session's prompt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PromptBehavior {
    /// Returns immediately with `EndTurn`.
    Return,
    /// Returns a provider backend failure.
    Fail,
    /// Emits one agent message chunk, then returns `EndTurn`.
    EmitMessageThenReturn,
    /// Blocks until the cancellation signal flips, then returns
    /// `ProviderError::Cancellation`.
    AwaitCancelThenCancelled,
    /// Blocks until one steer message arrives through the prompt context's
    /// steer inbox, records it as `prompt:<id>:steer:<text>`, then returns
    /// `EndTurn`.
    AwaitSteerThenReturn,
    /// Sleeps for the given duration, then returns `EndTurn` (used to keep a
    /// turn running while another prompt is delivered).
    DelayThenReturn { millis: u64 },
    /// Blocks until the cancellation signal flips, then tries to emit one
    /// update and records whether the sink still works
    /// (`prompt:<id>:emit-after-cancel:emitted` or `err:<error>`) before
    /// returning `ProviderError::Cancellation`.  Used to prove updates for
    /// removed sessions are dropped and that the writer path closes after
    /// reader shutdown.
    AwaitCancelThenTryEmitThenCancelled,
    /// Calls `client.read_text_file` with the given path; records the
    /// outcome as `client:read_text_file:ok:<content>` or
    /// `client:read_text_file:err:<error>`, and fails the prompt with the
    /// bridge error when the call fails.
    ReadTextFile { path: String },
    /// Calls `client.read_text_file` with the given path; records the
    /// outcome, and always returns `EndTurn` (used to prove invalid input
    /// never reaches the transport and to exercise v2 foreground-state
    /// transitions while a client request is pending).
    ReadTextFileAndContinue { path: String },
    /// Emits one `tool_call_content_chunk` under an announced tool call and
    /// one provider-keyed `plan_update` (both v2-only sink helpers), then
    /// returns `EndTurn`.
    EmitV2ChunkAndPlanThenReturn,
    /// Calls `client.create_terminal` with a relative `cwd`; records the
    /// outcome, and always returns `EndTurn`.
    CreateTerminalRelativeCwd,
    /// Calls `client.mcp_message` once (`mcp/message` is the v2-native
    /// pending agent → client request); records the outcome as
    /// `client:mcp_message:ok`/`err:<error>`, and always returns `EndTurn`.
    McpMessageAndContinue { connection_id: String },
    /// Calls `client.create_elicitation` with a form-mode request; records the
    /// outcome as `client:elicitation:ok:<response>`/`err:<error>`, and always
    /// returns `EndTurn`.
    ElicitationFormAndContinue,
    /// Calls `client.create_elicitation` with a URL-mode request; records the
    /// outcome as `client:elicitation:ok:<response>`/`err:<error>`, and always
    /// returns `EndTurn`.
    ElicitationUrlAndContinue,
    /// Calls `client.create_elicitation` with a form-mode request and blocks
    /// until either the session cancellation flips or the client request is
    /// cancelled; records the outcome and returns `ProviderError::Cancellation`.
    ElicitationFormAndAwaitCancel,
}

/// Ordered call record for the fake provider.
#[derive(Clone)]
pub struct CallLog(Arc<Mutex<Vec<String>>>);

impl CallLog {
    pub fn new() -> Self {
        Self(Arc::new(Mutex::new(Vec::new())))
    }

    pub fn record(&self, entry: impl Into<String>) {
        self.0.lock().expect("call log poisoned").push(entry.into());
    }

    pub fn calls(&self) -> Vec<String> {
        self.0.lock().expect("call log poisoned").clone()
    }

    pub fn has_call(&self, prefix: &str) -> bool {
        self.calls().iter().any(|call| call.starts_with(prefix))
    }
}

/// Deterministic fake provider: each `session/new` takes the next id from a
/// per-test queue, `session/load` echoes the requested id, and prompts
/// follow the per-session [`PromptBehavior`] map.
#[derive(Clone)]
pub struct FakeProvider {
    pub log: CallLog,
    ids: Arc<Mutex<VecDeque<String>>>,
    /// Commands advertised in every `SessionInit` (empty by default).
    commands: Arc<Mutex<Vec<AvailableCommand>>>,
    /// Modes advertised in every `SessionInit` (absent by default).
    modes: Arc<Mutex<Option<SessionModeState>>>,
    /// Session config options advertised in every `SessionInit` (empty by
    /// default) and updated by `session/set_config_option`.
    config_options: Arc<Mutex<Vec<SessionConfigOption>>>,
    /// When set, `session/set_mode` fails with this message.
    set_mode_error: Arc<Mutex<Option<String>>>,
    /// `(role, text)` conversation messages replayed by `session/load`
    /// through the replay sink (empty by default).
    replay: Arc<Mutex<Vec<(String, String)>>>,
    /// When set, `session/load`/`session/resume` fail with this message
    /// (simulates "no persisted state").
    load_error: Arc<Mutex<Option<String>>>,
    /// When set, `session/load`/`session/resume` delay before returning
    /// (simulates slow replay for cancellation tests).
    load_delay: Arc<Mutex<Option<Duration>>>,
    /// v2 authentication methods advertised at `initialize` (empty by
    /// default).
    auth_methods: Arc<Mutex<Vec<ee_agent_protocol::v2::AuthMethod>>>,
    /// v1 MCP capability flags advertised in `capabilities()`.
    mcp_http: Arc<std::sync::atomic::AtomicBool>,
    mcp_acp: Arc<std::sync::atomic::AtomicBool>,
    pub behaviors: Arc<Mutex<HashMap<String, PromptBehavior>>>,
}

impl FakeProvider {
    pub fn new(ids: &[&str]) -> (Self, CallLog) {
        let log = CallLog::new();
        let provider = Self {
            log: log.clone(),
            ids: Arc::new(Mutex::new(ids.iter().map(|id| id.to_string()).collect())),
            commands: Arc::new(Mutex::new(Vec::new())),
            modes: Arc::new(Mutex::new(None)),
            config_options: Arc::new(Mutex::new(Vec::new())),
            set_mode_error: Arc::new(Mutex::new(None)),
            replay: Arc::new(Mutex::new(Vec::new())),
            load_error: Arc::new(Mutex::new(None)),
            load_delay: Arc::new(Mutex::new(None)),
            auth_methods: Arc::new(Mutex::new(Vec::new())),
            mcp_http: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            mcp_acp: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            behaviors: Arc::new(Mutex::new(HashMap::new())),
        };
        (provider, log)
    }

    /// Advertises the given commands in every session init (tests prove the
    /// framework forwards them as `available_commands_update`).
    pub fn with_commands(self, commands: Vec<AvailableCommand>) -> Self {
        *self.commands.lock().expect("fake provider commands poisoned") = commands;
        self
    }

    /// Advertises this caller-selected mode state in every session init.
    pub fn with_modes(self, modes: SessionModeState) -> Self {
        *self.modes.lock().expect("fake provider modes poisoned") = Some(modes);
        self
    }

    /// Advertises these session config options in every session init.
    pub fn with_config_options(self, options: Vec<SessionConfigOption>) -> Self {
        *self.config_options.lock().expect("fake provider config options poisoned") = options;
        self
    }

    /// Changes whether later `session/set_mode` calls fail.
    pub fn set_mode_error(&self, message: Option<&str>) {
        *self.set_mode_error.lock().expect("fake provider set mode error poisoned") =
            message.map(str::to_string);
    }

    /// Makes `session/load` replay the given `(role, text)` conversation
    /// messages through the replay sink before responding (tests prove the
    /// ACP v1 replay-before-response ordering).
    pub fn with_replay(self, messages: Vec<(&str, &str)>) -> Self {
        *self.replay.lock().expect("fake provider replay poisoned") =
            messages.into_iter().map(|(role, text)| (role.to_string(), text.to_string())).collect();
        self
    }

    /// Makes `session/load`/`session/resume` fail with `message` (simulates
    /// a provider with no persisted state to restore).
    pub fn with_load_error(self, message: &str) -> Self {
        *self.load_error.lock().expect("fake provider load error poisoned") =
            Some(message.to_string());
        self
    }

    /// Delays `session/load`/`session/resume` before they respond (used to
    /// keep a deferred resume in flight for `$/cancel_request` tests).
    pub fn with_load_delay(self, delay: Duration) -> Self {
        *self.load_delay.lock().expect("fake provider load delay poisoned") = Some(delay);
        self
    }

    /// Advertises the given v2 authentication methods at `initialize`.
    pub fn with_auth_methods(self, methods: Vec<ee_agent_protocol::v2::AuthMethod>) -> Self {
        *self.auth_methods.lock().expect("fake provider auth methods poisoned") = methods;
        self
    }

    /// Advertises the v1 `mcp_capabilities.http` flag.
    pub fn with_mcp_http(self) -> Self {
        self.mcp_http.store(true, std::sync::atomic::Ordering::Relaxed);
        self
    }

    /// Advertises the v1 `mcp_capabilities.acp` flag (MCP-over-ACP).
    pub fn with_mcp_acp(self) -> Self {
        self.mcp_acp.store(true, std::sync::atomic::Ordering::Relaxed);
        self
    }

    pub fn next_id(&self) -> String {
        self.ids
            .lock()
            .expect("fake provider ids poisoned")
            .pop_front()
            .expect("fake provider id queue exhausted")
    }

    pub fn set_prompt_behavior(&self, session_id: &str, behavior: PromptBehavior) {
        self.behaviors
            .lock()
            .expect("fake provider behaviors poisoned")
            .insert(session_id.to_string(), behavior);
    }
}

impl AgentProvider for FakeProvider {
    fn info(&self) -> Implementation {
        Implementation::new("fake-provider", "0.0.1").title("Fake Provider")
    }

    fn capabilities(&self) -> AgentCapabilities {
        AgentCapabilities::default()
            .load_session(true)
            .session_capabilities(
                SessionCapabilities::new()
                    .list(SessionListCapabilities::new())
                    .close(SessionCloseCapabilities::new())
                    .fork(SessionForkCapabilities::new()),
            )
            .mcp_capabilities(
                McpCapabilities::new()
                    .http(self.mcp_http.load(std::sync::atomic::Ordering::Relaxed))
                    .acp(self.mcp_acp.load(std::sync::atomic::Ordering::Relaxed)),
            )
    }

    fn auth_methods(&self) -> Vec<ee_agent_protocol::v2::AuthMethod> {
        self.auth_methods.lock().expect("fake provider auth methods poisoned").clone()
    }

    fn login(&self, ctx: LoginContext) -> ProviderFuture<Result<(), ProviderError>> {
        let log = self.log.clone();
        Box::pin(async move {
            log.record(format!("login:{}", ctx.method_id.0));
            Ok(())
        })
    }

    fn logout(&self) -> ProviderFuture<Result<(), ProviderError>> {
        let log = self.log.clone();
        Box::pin(async move {
            log.record("logout");
            Ok(())
        })
    }

    fn new_session(
        &self,
        ctx: NewSessionContext,
    ) -> ProviderFuture<Result<SessionInit, ProviderError>> {
        let log = self.log.clone();
        let id = self.next_id();
        let cwd = ctx.cwd.clone();
        let commands = self.commands.lock().expect("fake provider commands poisoned").clone();
        let modes = self.modes.lock().expect("fake provider modes poisoned").clone();
        let config_options =
            self.config_options.lock().expect("fake provider config options poisoned").clone();
        Box::pin(async move {
            log.record(format!("new_session:{}", cwd.display()));
            Ok(SessionInit::new(SessionId::new(id))
                .title("Test Session")
                .commands(commands)
                .modes(modes)
                .config_options((!config_options.is_empty()).then_some(config_options)))
        })
    }

    fn load_session(
        &self,
        ctx: LoadSessionContext,
    ) -> ProviderFuture<Result<SessionInit, ProviderError>> {
        let log = self.log.clone();
        let session_id = ctx.session_id.clone();
        let commands = self.commands.lock().expect("fake provider commands poisoned").clone();
        let modes = self.modes.lock().expect("fake provider modes poisoned").clone();
        let config_options =
            self.config_options.lock().expect("fake provider config options poisoned").clone();
        let replay = self.replay.lock().expect("fake provider replay poisoned").clone();
        let load_error = self.load_error.lock().expect("fake provider load error poisoned").clone();
        let load_delay = *self.load_delay.lock().expect("fake provider load delay poisoned");
        let mcp_names = ctx
            .mcp_servers
            .iter()
            .map(|server| match server {
                ee_agent_protocol::McpServer::Stdio(server) => server.name.clone(),
                ee_agent_protocol::McpServer::Http(server) => server.name.clone(),
                ee_agent_protocol::McpServer::Acp(server) => server.name.clone(),
                _ => String::new(),
            })
            .filter(|name| !name.is_empty())
            .collect::<Vec<_>>();
        let sink = ctx.replay_sink;
        Box::pin(async move {
            log.record(format!("load_session:{session_id}"));
            if !mcp_names.is_empty() {
                log.record(format!("load_mcp:{}", mcp_names.join(",")));
            }
            if let Some(message) = load_error {
                return Err(ProviderError::BackendFailure(message));
            }
            if let Some(delay) = load_delay {
                tokio::time::sleep(delay).await;
            }
            if let Some(sink) = sink {
                for (index, (role, text)) in replay.iter().enumerate() {
                    match role.as_str() {
                        "user" => {
                            let chunk = ContentChunk::new(ContentBlock::Text(TextContent::new(
                                text.clone(),
                            )))
                            .message_id(MessageId::new(format!("replay-u-{}", index + 1)));
                            sink.raw_update(SessionUpdate::UserMessageChunk(chunk)).map_err(
                                |error| ProviderError::BackendFailure(error.to_string()),
                            )?;
                        }
                        _ => {
                            sink.agent_message_chunk(format!("replay-a-{}", index + 1), text)
                                .map_err(|error| {
                                    ProviderError::BackendFailure(error.to_string())
                                })?;
                        }
                    }
                }
            }
            Ok(SessionInit::new(session_id)
                .commands(commands)
                .modes(modes)
                .config_options((!config_options.is_empty()).then_some(config_options)))
        })
    }

    fn fork_session(
        &self,
        ctx: ForkSessionContext,
    ) -> ProviderFuture<Result<SessionInit, ProviderError>> {
        let log = self.log.clone();
        let id = self.next_id();
        let commands = self.commands.lock().expect("fake provider commands poisoned").clone();
        let modes = self.modes.lock().expect("fake provider modes poisoned").clone();
        let config_options =
            self.config_options.lock().expect("fake provider config options poisoned").clone();
        Box::pin(async move {
            log.record(format!("fork_session:{}:{}", ctx.parent_session_id, ctx.cwd.display()));
            Ok(SessionInit::new(SessionId::new(id))
                .commands(commands)
                .modes(modes)
                .config_options((!config_options.is_empty()).then_some(config_options)))
        })
    }

    fn set_config_option(
        &self,
        ctx: SetConfigOptionContext,
    ) -> ProviderFuture<Result<Vec<SessionConfigOption>, ProviderError>> {
        let log = self.log.clone();
        let options = self.config_options.clone();
        Box::pin(async move {
            let new_value = match &ctx.value {
                SessionConfigOptionValue::ValueId { value } => value.0.to_string(),
                SessionConfigOptionValue::Boolean { value } => value.to_string(),
                _ => String::from("?"),
            };
            log.record(format!(
                "set_config_option:{}:{}:{new_value}",
                ctx.session_id, ctx.config_id.0
            ));
            let mut options = options.lock().expect("fake provider config options poisoned");
            let Some(option) = options.iter_mut().find(|option| option.id == ctx.config_id) else {
                return Err(ProviderError::InvalidRequest(format!(
                    "unknown config option {}",
                    ctx.config_id.0
                )));
            };
            match (&mut option.kind, ctx.value) {
                (
                    SessionConfigKind::Select(select),
                    SessionConfigOptionValue::ValueId { value },
                ) => {
                    select.current_value = value.clone();
                }
                (
                    SessionConfigKind::Boolean(boolean),
                    SessionConfigOptionValue::Boolean { value },
                ) => {
                    boolean.current_value = value;
                }
                _ => {
                    return Err(ProviderError::InvalidRequest(format!(
                        "config option {} received the wrong value shape",
                        ctx.config_id.0
                    )));
                }
            }
            Ok(options.clone())
        })
    }

    fn set_mode(&self, ctx: SetModeContext) -> ProviderFuture<Result<(), ProviderError>> {
        let log = self.log.clone();
        let set_mode_error =
            self.set_mode_error.lock().expect("fake provider set mode error poisoned").clone();
        Box::pin(async move {
            if let Some(message) = set_mode_error {
                log.record(format!("set_mode:{}:{}:failed", ctx.session_id, ctx.mode_id));
                return Err(ProviderError::BackendFailure(message));
            }
            log.record(format!("set_mode:{}:{}", ctx.session_id, ctx.mode_id));
            Ok(())
        })
    }

    fn set_model(&self, ctx: SetModelContext) -> ProviderFuture<Result<(), ProviderError>> {
        let log = self.log.clone();
        Box::pin(async move {
            log.record(format!("set_model:{}:{}", ctx.session_id, ctx.model_id));
            Ok(())
        })
    }

    fn prompt(
        &self,
        ctx: PromptContext,
        sink: UpdateSink,
        client: ClientBridge,
        mut cancel: watch::Receiver<bool>,
    ) -> ProviderFuture<Result<PromptResult, ProviderError>> {
        let log = self.log.clone();
        let session_id = ctx.session_id.to_string();
        let behavior = self
            .behaviors
            .lock()
            .expect("fake provider behaviors poisoned")
            .get(&session_id)
            .cloned()
            .unwrap_or(PromptBehavior::Return);
        Box::pin(async move {
            log.record(format!("prompt:{session_id}:started"));
            let prompt_text = ctx
                .prompt
                .iter()
                .filter_map(|block| match block {
                    ContentBlock::Text(text) => Some(text.text.as_str()),
                    _ => None,
                })
                .collect::<Vec<_>>()
                .join(" ");
            log.record(format!("prompt:{session_id}:text:{prompt_text}"));
            match behavior {
                PromptBehavior::Return => Ok(PromptResult::new(StopReason::EndTurn)),
                PromptBehavior::Fail => {
                    Err(ProviderError::BackendFailure("fake provider boom".into()))
                }
                PromptBehavior::EmitMessageThenReturn => {
                    sink.agent_message_chunk("m-1", "hello from provider").expect("sink emits");
                    Ok(PromptResult::new(StopReason::EndTurn))
                }
                PromptBehavior::AwaitSteerThenReturn => {
                    let text = match ctx.steer.as_ref() {
                        Some(inbox) => inbox
                            .recv()
                            .await
                            .map(|blocks| {
                                blocks
                                    .iter()
                                    .filter_map(|block| match block {
                                        ContentBlock::Text(text) => Some(text.text.clone()),
                                        _ => None,
                                    })
                                    .collect::<Vec<_>>()
                                    .join(" ")
                            })
                            .unwrap_or_default(),
                        None => String::new(),
                    };
                    log.record(format!("prompt:{session_id}:steer:{text}"));
                    Ok(PromptResult::new(StopReason::EndTurn))
                }
                PromptBehavior::DelayThenReturn { millis } => {
                    tokio::time::sleep(Duration::from_millis(millis)).await;
                    Ok(PromptResult::new(StopReason::EndTurn))
                }
                PromptBehavior::EmitV2ChunkAndPlanThenReturn => {
                    sink.tool_call_pending("tc-1", "Run tests", ToolKind::Execute)
                        .expect("tool call announced");
                    sink.tool_call_content_chunk_v2(
                        "tc-1",
                        ToolCallContent::from(ContentBlock::Text(TextContent::new("streamed"))),
                    )
                    .expect("tool call content chunk streams");
                    sink.plan_update_v2(
                        "plan-42",
                        vec![PlanEntry::new(
                            "pipeline",
                            PlanEntryPriority::High,
                            PlanEntryStatus::InProgress,
                        )],
                    )
                    .expect("plan update streams");
                    Ok(PromptResult::new(StopReason::EndTurn))
                }
                PromptBehavior::AwaitCancelThenCancelled => {
                    let _ = cancel.changed().await;
                    log.record(format!("prompt:{session_id}:cancelled"));
                    Err(ProviderError::Cancellation)
                }
                PromptBehavior::AwaitCancelThenTryEmitThenCancelled => {
                    let _ = cancel.changed().await;
                    let outcome = match sink.agent_message_chunk("m-after", "post-close") {
                        Ok(()) => "emitted".to_string(),
                        Err(error) => format!("err:{error}"),
                    };
                    log.record(format!("prompt:{session_id}:emit-after-cancel:{outcome}"));
                    Err(ProviderError::Cancellation)
                }
                PromptBehavior::ReadTextFile { path } => {
                    let request = ReadTextFileRequest::new(session_id.clone(), path);
                    match client.read_text_file(request).await {
                        Ok(response) => {
                            log.record(format!("client:read_text_file:ok:{}", response.content));
                            Ok(PromptResult::new(StopReason::EndTurn))
                        }
                        Err(error) => {
                            log.record(format!("client:read_text_file:err:{error}"));
                            Err(error)
                        }
                    }
                }
                PromptBehavior::ReadTextFileAndContinue { path } => {
                    let request = ReadTextFileRequest::new(session_id.clone(), path);
                    let outcome = match client.read_text_file(request).await {
                        Ok(response) => format!("ok:{}", response.content),
                        Err(error) => format!("err:{error}"),
                    };
                    log.record(format!("client:read_text_file:{outcome}"));
                    Ok(PromptResult::new(StopReason::EndTurn))
                }
                PromptBehavior::CreateTerminalRelativeCwd => {
                    let request = CreateTerminalRequest::new(session_id.clone(), "echo hi")
                        .cwd(std::path::PathBuf::from("relative/dir"));
                    let outcome = match client.create_terminal(request).await {
                        Ok(_) => "ok".to_string(),
                        Err(error) => format!("err:{error}"),
                    };
                    log.record(format!("client:create_terminal:{outcome}"));
                    Ok(PromptResult::new(StopReason::EndTurn))
                }
                PromptBehavior::McpMessageAndContinue { connection_id } => {
                    let request = MessageMcpRequest::new(connection_id, "tools/list");
                    let outcome = match client.mcp_message(request).await {
                        Ok(_) => "ok".to_string(),
                        Err(error) => format!("err:{error}"),
                    };
                    log.record(format!("client:mcp_message:{outcome}"));
                    Ok(PromptResult::new(StopReason::EndTurn))
                }
                PromptBehavior::ElicitationFormAndContinue => {
                    let mode = ElicitationMode::Form(ElicitationFormMode::new(
                        ElicitationScope::Session(ElicitationSessionScope::new(session_id.clone())),
                        ElicitationSchema::new().string("name", true),
                    ));
                    let request = CreateElicitationRequest::new(mode, "Please enter your name");
                    let outcome = match client.create_elicitation(request).await {
                        Ok(response) => {
                            format!("ok:{}", serde_json::to_value(&response).unwrap_or_default())
                        }
                        Err(error) => format!("err:{error}"),
                    };
                    log.record(format!("client:elicitation:{outcome}"));
                    Ok(PromptResult::new(StopReason::EndTurn))
                }
                PromptBehavior::ElicitationUrlAndContinue => {
                    let mode = ElicitationMode::Url(ElicitationUrlMode::new(
                        ElicitationScope::Session(ElicitationSessionScope::new(session_id.clone())),
                        "el-1",
                        "https://example.com/authorize",
                    ));
                    let request = CreateElicitationRequest::new(mode, "Please authorize");
                    let outcome = match client.create_elicitation(request).await {
                        Ok(response) => {
                            format!("ok:{}", serde_json::to_value(&response).unwrap_or_default())
                        }
                        Err(error) => format!("err:{error}"),
                    };
                    log.record(format!("client:elicitation:{outcome}"));
                    Ok(PromptResult::new(StopReason::EndTurn))
                }
                PromptBehavior::ElicitationFormAndAwaitCancel => {
                    let mode = ElicitationMode::Form(ElicitationFormMode::new(
                        ElicitationScope::Session(ElicitationSessionScope::new(session_id.clone())),
                        ElicitationSchema::new().string("name", true),
                    ));
                    let request = CreateElicitationRequest::new(mode, "Please enter your name");
                    tokio::select! {
                        _ = cancel.changed() => {
                            log.record(format!("prompt:{session_id}:cancel-observed"));
                            Err(ProviderError::Cancellation)
                        }
                        result = client.create_elicitation(request) => {
                            let outcome = match result {
                                Ok(response) => format!(
                                    "ok:{}",
                                    serde_json::to_value(&response).unwrap_or_default()
                                ),
                                Err(error) => format!("err:{error}"),
                            };
                            log.record(format!("client:elicitation:{outcome}"));
                            Err(ProviderError::Cancellation)
                        }
                    }
                }
            }
        })
    }

    fn cancel_session(&self, session_id: SessionId) -> ProviderFuture<Result<(), ProviderError>> {
        let log = self.log.clone();
        Box::pin(async move {
            log.record(format!("cancel_session:{session_id}"));
            Ok(())
        })
    }

    fn close_session(&self, session_id: SessionId) -> ProviderFuture<Result<(), ProviderError>> {
        let log = self.log.clone();
        Box::pin(async move {
            log.record(format!("close_session:{session_id}"));
            Ok(())
        })
    }
}

// ── Server harness ───────────────────────────────────────────────────────

/// Server-over-memory-transport harness with a non-destructive frame pump.
///
/// Outbound frames accumulate in a per-harness queue, so frames arriving in
/// separate batches (e.g. an update queued before a slow prompt round
/// finishes) are never lost between [`Harness::next_frames`] calls.
pub struct Harness {
    handle: MemoryTransportHandle,
    pending: Arc<Mutex<VecDeque<JsonRpcFrame>>>,
}

impl Harness {
    /// Wraps a raw memory-transport handle.
    pub fn new(handle: MemoryTransportHandle) -> Self {
        Self { handle, pending: Arc::new(Mutex::new(VecDeque::new())) }
    }

    /// Queues one inbound frame for the server.
    pub fn send(&self, frame: RawJsonRpcMessage) -> bool {
        self.handle.send(JsonRpcFrame::Single(frame))
    }

    /// Queues one inbound JSON-RPC batch for the server.
    pub fn send_batch(&self, entries: Vec<RawJsonRpcMessage>) -> bool {
        self.handle.send(JsonRpcFrame::Batch(entries))
    }

    /// Waits (without sleeping) for the next outbound frame.
    pub async fn next_frame(&self) -> RawJsonRpcMessage {
        self.next_frames(1).await.remove(0)
    }

    /// Waits for one outbound batch response and returns its entries.
    pub async fn next_batch(&self) -> Vec<RawJsonRpcMessage> {
        for _ in 0..5_000 {
            let batch = {
                let mut pending = self.pending.lock().expect("harness pending poisoned");
                if pending.is_empty() {
                    pending.extend(self.handle.take_outbound());
                }
                match pending.pop_front() {
                    Some(JsonRpcFrame::Batch(entries)) => Some(entries),
                    Some(other) => {
                        panic!("expected a batch response, got {other:?}")
                    }
                    None => None,
                }
            };
            if let Some(batch) = batch {
                return batch;
            }
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        panic!("no outbound batch within budget");
    }

    /// Waits for exactly `count` outbound frames, in order, keeping any
    /// overflow queued for the next call.
    ///
    /// The wait yields to the scheduler with a real 1 ms tick: a pure
    /// `yield_now` spin burns its budget in microseconds, so a loaded CI
    /// runner can delay the responder past it and the suite fails with empty
    /// queues. Under paused time the tick advances instantly.
    pub async fn next_frames(&self, count: usize) -> Vec<RawJsonRpcMessage> {
        for _ in 0..5_000 {
            let frames = {
                let mut pending = self.pending.lock().expect("harness pending poisoned");
                if pending.len() < count {
                    pending.extend(self.handle.take_outbound());
                }
                // Drain only a full batch: returning a partial one makes callers
                // that index `frames[count - 1]` panic when the responder is slow.
                // Partial frames stay queued for the next attempt.
                if pending.len() < count {
                    Vec::new()
                } else {
                    let mut collected = Vec::with_capacity(count);
                    while collected.len() < count {
                        match pending.pop_front() {
                            Some(JsonRpcFrame::Single(message)) => collected.push(message),
                            Some(batch) => {
                                panic!(
                                    "a batch response is queued; use next_batch instead: {batch:?}"
                                )
                            }
                            None => break,
                        }
                    }
                    collected
                }
            };
            if !frames.is_empty() {
                return frames;
            }
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        panic!(
            "not enough outbound frames within budget; wanted {count}, pending={:?}, fresh={:?}",
            self.pending.lock().expect("harness pending poisoned"),
            self.handle.outbound()
        );
    }

    /// Snapshot of frames not yet consumed by the harness.
    pub fn outbound(&self) -> Vec<JsonRpcFrame> {
        self.handle.outbound()
    }

    /// Injects EOF: the server shuts down cleanly once queued messages are
    /// drained.
    pub fn close(self) {
        drop(self.handle);
    }

    /// Closes the transport and asserts the server shuts down cleanly.
    pub async fn shutdown(self, task: tokio::task::JoinHandle<Result<(), AcpServerError>>) {
        drop(self.handle);
        task.await.expect("server task joins").expect("server exits cleanly on EOF");
    }
}

/// Spawns a server over an in-memory transport and returns the harness (to
/// inject frames and read responses) plus the task.
pub async fn spawn_server(
    provider: FakeProvider,
) -> (Harness, tokio::task::JoinHandle<Result<(), AcpServerError>>) {
    spawn_server_with_config(provider, Default::default()).await
}

/// Spawns a server with a custom config (e.g. short bridge timeouts).
pub async fn spawn_server_with_config(
    provider: FakeProvider,
    config: AcpAgentServerConfig,
) -> (Harness, tokio::task::JoinHandle<Result<(), AcpServerError>>) {
    let server = AcpAgentServer::new(provider, config);
    let (transport, handle) = MemoryTransport::new();
    let task = tokio::spawn(async move { server.run_with_transport(transport).await });
    (Harness::new(handle), task)
}

/// Waits until a predicate over the provider call log holds, then returns
/// the log.
///
/// Uses a real 1 ms tick instead of a `yield_now` spin so a loaded runner
/// cannot exhaust the budget before the provider task is scheduled.
pub async fn wait_for_log(log: &CallLog, predicate: impl Fn(&[String]) -> bool) -> Vec<String> {
    for _ in 0..5_000 {
        let calls = log.calls();
        if predicate(&calls) {
            return calls;
        }
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
    panic!("call log predicate not satisfied; calls={:?}", log.calls());
}

pub fn request(id: i64, method: &str, params: Value) -> RawJsonRpcMessage {
    RawJsonRpcMessage::request(method.to_string(), params, RequestId::Number(id))
        .expect("test request builds")
}

pub fn notification(method: &str, params: Value) -> RawJsonRpcMessage {
    RawJsonRpcMessage::notification(method.to_string(), params).expect("test notification builds")
}

pub fn request_result(frame: RawJsonRpcMessage) -> Value {
    let Response::Result { result, .. } = unwrap_response(frame) else {
        panic!("expected a result response");
    };
    result
}

pub fn request_error(frame: RawJsonRpcMessage) -> RpcError {
    let Response::Error { error, .. } = unwrap_response(frame) else {
        panic!("expected an error response");
    };
    error
}

fn unwrap_response(frame: RawJsonRpcMessage) -> Response<Value> {
    let RawJsonRpcMessage::Response(response) = frame else {
        panic!("expected a response frame, got {frame:?}");
    };
    response
}

/// Extracts the `reason` detail attached to validation errors.
pub fn error_reason(error: &RpcError) -> String {
    error
        .data
        .as_ref()
        .and_then(|data| data.get("reason"))
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

pub fn session_new_params(cwd: &str) -> Value {
    json!({
        "cwd": cwd,
        "additionalDirectories": [],
        "mcpServers": [],
    })
}

pub fn prompt_params(session_id: &str) -> Value {
    json!({
        "sessionId": session_id,
        "prompt": [{ "type": "text", "text": "hello" }],
    })
}

/// Converts raw JSON-RPC params into a plain JSON value (mirrors the
/// server's own conversion; `RawJsonRpcParams` has no `Serialize`).
pub fn raw_params_to_value(params: Option<RawJsonRpcParams>) -> Value {
    match params {
        None => Value::Null,
        Some(RawJsonRpcParams::Object(map)) => Value::Object(map),
        Some(RawJsonRpcParams::Array(array)) => Value::Array(array),
    }
}
