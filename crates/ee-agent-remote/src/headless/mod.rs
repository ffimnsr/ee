//! Headless agent→client request handler.
//!
//! This is the headless counterpart of the editor bridge: file reads, file
//! writes, and terminal primitives without a TUI. Behavior is intentionally
//! different from the editor path in one documented way: writes go straight to
//! disk after approval instead of routing through buffer/edit/save state.
//!
//! Fail-closed rules:
//!
//! - every path is absolute and contained by a configured root; inside-root
//!   reads are the headless equivalent of the `mcp_safe_read` trust grant,
//!   and paths outside every root are never auto-granted;
//! - writes and terminal creation require an [`ApprovalGate`] answer;
//! - terminals are owned by the session that created them;
//! - elicitation is not advertised and is answered as unsupported.

mod fs_ops;
mod terminal;

use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;

use ee_agent_host::AgentError;
use ee_agent_host::{
    ClientRequest, ClientRequestHandler, ClientRequestResponse, ClientRequestResult,
    HandlerCapabilities, ReqwestWebTransport, WebContextService,
};
use ee_agent_protocol::{
    CreateElicitationRequest, CreateElicitationResponse, CreateTerminalRequest,
    ElicitationAcceptAction, ElicitationAction, ElicitationContentValue, ElicitationMode,
    ElicitationPropertySchema, ReadTextFileRequest, WriteTextFileRequest,
};

use crate::permissions::{ApprovalGate, DenyAllGate, GateDecision, GateKind, GateRequest};

pub use fs_ops::{MAX_READ_BYTES, MAX_READ_RESPONSE_BYTES, MAX_WRITE_BYTES, PathPolicy};
pub use terminal::{
    DEFAULT_TERMINAL_OUTPUT_BYTES, DEFAULT_TERMINAL_WAIT_TIMEOUT, MAX_TERMINAL_ARGS,
    MAX_TERMINAL_COMMAND_CHARS, TerminalOptions, TerminalRegistry,
};

/// How a headless host answers agent elicitation requests when no interactive
/// client is attached.
///
/// The default declines every request, which lets agents handle a normal
/// decline instead of receiving a capability error. `accept-defaults` accepts
/// only forms whose required fields all declare defaults; it is opt-in because
/// it can approve memory/deletion flows without a human in the loop.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum HeadlessElicitationPolicy {
    /// Return a normal `decline` action.
    #[default]
    Decline,
    /// Return a normal `cancel` action.
    Cancel,
    /// Accept forms with defaults for every required field; decline otherwise.
    AcceptDefaults,
}

impl HeadlessElicitationPolicy {
    /// Parses the CLI/config label.
    ///
    /// # Errors
    ///
    /// Returns the rejected value in the message.
    pub fn parse(value: &str) -> Result<Self, String> {
        match value.trim().to_ascii_lowercase().as_str() {
            "decline" => Ok(Self::Decline),
            "cancel" => Ok(Self::Cancel),
            "accept-defaults" | "accept_defaults" => Ok(Self::AcceptDefaults),
            other => Err(format!(
                "headless elicitation policy must be decline, cancel, or accept-defaults, got {other:?}"
            )),
        }
    }

    /// Stable label for status reports.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Decline => "decline",
            Self::Cancel => "cancel",
            Self::AcceptDefaults => "accept-defaults",
        }
    }
}

/// Headless handler configuration.
#[derive(Clone)]
pub struct HeadlessHandler {
    policy: PathPolicy,
    gate: Arc<dyn ApprovalGate>,
    terminals: TerminalRegistry,
    terminal_sandbox: Option<ee_sandbox::SandboxPolicy>,
    elicitation: HeadlessElicitationPolicy,
    reference_roots: std::collections::BTreeMap<String, PathBuf>,
    web: Option<Arc<WebContextService<ReqwestWebTransport>>>,
}

impl std::fmt::Debug for HeadlessHandler {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("HeadlessHandler")
            .field("roots", &self.policy.roots())
            .field("terminals", &self.terminals)
            .finish_non_exhaustive()
    }
}

impl HeadlessHandler {
    /// Builds a handler over the allowed roots with a fail-closed gate.
    #[must_use]
    pub fn new(roots: Vec<PathBuf>, gate: Arc<dyn ApprovalGate>) -> Self {
        Self::with_terminal_options(roots, gate, TerminalOptions::default())
    }

    /// Builds a handler with explicit terminal bounds.
    #[must_use]
    pub fn with_terminal_options(
        roots: Vec<PathBuf>,
        gate: Arc<dyn ApprovalGate>,
        options: TerminalOptions,
    ) -> Self {
        Self {
            policy: PathPolicy::new(roots),
            gate,
            terminals: TerminalRegistry::new(options),
            terminal_sandbox: None,
            elicitation: HeadlessElicitationPolicy::default(),
            reference_roots: std::collections::BTreeMap::new(),
            web: None,
        }
    }

    /// Applies trusted `[agents.web_context]` settings. The config must already
    /// have frontend-resolved credentials; an invalid provider configuration
    /// fails closed.
    ///
    /// # Errors
    ///
    /// Returns a bounded reason when the transport or provider configuration is
    /// invalid.
    pub fn with_web_context(
        mut self,
        config: ee_agent_host::AgentWebContextConfig,
    ) -> Result<Self, String> {
        let transport = ReqwestWebTransport::new(&config.limits)
            .map_err(|error| format!("web context transport: {error}"))?;
        let service = WebContextService::new(config, transport)
            .map_err(|error| format!("web context config: {error}"))?;
        self.web = Some(Arc::new(service));
        Ok(self)
    }

    /// Applies named read-only reference roots. Reads resolve `<name>/<path>`
    /// and absolute paths under one of these roots; writes never consult them.
    #[must_use]
    pub fn with_reference_roots(
        mut self,
        roots: std::collections::BTreeMap<String, PathBuf>,
    ) -> Self {
        self.reference_roots = roots;
        self
    }

    /// Applies the headless elicitation policy.
    #[must_use]
    pub fn with_elicitation_policy(mut self, policy: HeadlessElicitationPolicy) -> Self {
        self.elicitation = policy;
        self
    }

    /// Applies the resolved terminal containment policy. Remote terminals
    /// are always gated, so any non-`off` terminal sandbox policy applies to
    /// every remote command; an unavailable backend fails the request closed.
    #[must_use]
    pub fn with_terminal_sandbox(mut self, sandbox: Option<ee_sandbox::SandboxPolicy>) -> Self {
        self.terminal_sandbox = sandbox;
        self
    }

    /// Builds a handler that denies every gated operation.
    #[must_use]
    pub fn deny_all(roots: Vec<PathBuf>) -> Self {
        Self::new(roots, Arc::new(DenyAllGate))
    }

    /// The canonical root policy.
    #[must_use]
    pub fn policy(&self) -> &PathPolicy {
        &self.policy
    }

    /// The terminal registry (status and tests).
    #[must_use]
    pub fn terminals(&self) -> &TerminalRegistry {
        &self.terminals
    }

    async fn read_text(&self, request: &ReadTextFileRequest) -> Result<String, AgentError> {
        let path = match self.resolve_reference_read(&request.path) {
            Some(path) => path,
            None => self.policy.contain_existing(&request.path)?,
        };
        let line = request.line;
        let limit = request.limit;
        tokio::task::spawn_blocking(move || fs_ops::read_text(&path, line, limit))
            .await
            .map_err(|error| AgentError::Io(format!("read task failed: {error}")))?
    }

    /// Resolves a read-only reference target. Absolute paths outside every
    /// reference root are left to the normal workspace containment check.
    fn resolve_reference_read(&self, raw: &std::path::Path) -> Option<PathBuf> {
        if raw.is_absolute() {
            let canonical = std::fs::canonicalize(raw).ok()?;
            return self
                .reference_roots
                .values()
                .any(|root| canonical.starts_with(root))
                .then_some(canonical);
        }
        let text = raw.to_string_lossy();
        let (name, relative) = text.split_once('/')?;
        let root = self.reference_roots.get(name)?;
        if relative.is_empty()
            || std::path::Path::new(relative)
                .components()
                .any(|component| !matches!(component, std::path::Component::Normal(_)))
        {
            return None;
        }
        let canonical = std::fs::canonicalize(root.join(relative)).ok()?;
        canonical.starts_with(root).then_some(canonical)
    }

    async fn write_text(&self, request: &WriteTextFileRequest) -> Result<(), AgentError> {
        if request.content.len() > MAX_WRITE_BYTES {
            return Err(AgentError::InvalidParams(format!(
                "write is {} bytes; the headless cap is {MAX_WRITE_BYTES}",
                request.content.len()
            )));
        }
        let path = self.policy.contain_new(&request.path)?;
        let summary =
            bounded_summary(&format!("write {} ({} bytes)", path.display(), request.content.len()));
        self.require_approval(
            &request.session_id,
            summary,
            GateKind::WriteFile { path: path.clone(), bytes: request.content.len() },
        )
        .await?;
        tokio::fs::write(&path, request.content.as_bytes())
            .await
            .map_err(|error| AgentError::Io(format!("{}: {error}", path.display())))
    }

    async fn create_terminal(&self, request: &CreateTerminalRequest) -> Result<String, AgentError> {
        let cwd = match &request.cwd {
            Some(cwd) => self.policy.contain_directory(cwd)?,
            None => self.default_cwd()?,
        };
        let sandbox = match &self.terminal_sandbox {
            Some(policy) => {
                let workspace =
                    self.policy.roots().iter().find(|root| cwd.starts_with(root)).ok_or_else(
                        || AgentError::PermissionDenied {
                            reason: String::from(
                                "terminal cwd is outside every configured workspace root",
                            ),
                        },
                    )?;
                Some(policy.spec_for(workspace, &cwd).map_err(|error| {
                    AgentError::PermissionDenied {
                        reason: format!("terminal sandbox cannot contain this command: {error}"),
                    }
                })?)
            }
            None => None,
        };
        let summary = bounded_summary(&format!("run {}", request.command));
        self.require_approval(
            &request.session_id,
            summary,
            GateKind::CreateTerminal {
                command: request.command.clone(),
                args: request.args.clone(),
                cwd: cwd.clone(),
            },
        )
        .await?;
        let response = self.terminals.create_with_sandbox(request, &cwd, sandbox.as_ref())?;
        Ok(response.terminal_id.0.to_string())
    }

    async fn web_search(
        &self,
        session_id: &ee_agent_protocol::SessionId,
        query: String,
    ) -> Result<serde_json::Value, AgentError> {
        let service = self.web_service()?;
        let mut approved = std::collections::BTreeSet::new();
        loop {
            let host = service
                .search_initial_host()
                .map_err(|error| AgentError::HandlerError(error.to_string()))?;
            if !approved.contains(&host) {
                self.require_network_approval(session_id, &host, "search").await?;
                approved.insert(host);
            }
            let response = match service
                .search_with_approved_hosts(
                    ee_agent_host::WebSearchRequest { query: query.clone() },
                    &approved,
                )
                .await
            {
                Ok(response) => response,
                Err(error)
                    if error.code
                        == ee_agent_host::WebContextErrorCode::NetworkApprovalRequired =>
                {
                    let Some(host) = error.host.clone() else {
                        return Err(AgentError::HandlerError(error.to_string()));
                    };
                    if approved.contains(&host) {
                        return Err(AgentError::HandlerError(error.to_string()));
                    }
                    self.require_network_approval(session_id, &host, "search").await?;
                    approved.insert(host);
                    continue;
                }
                Err(error) => return Err(AgentError::HandlerError(error.to_string())),
            };
            return serde_json::to_value(response)
                .map_err(|error| AgentError::HandlerError(format!("web search reply: {error}")));
        }
    }

    async fn web_fetch(
        &self,
        session_id: &ee_agent_protocol::SessionId,
        url: String,
    ) -> Result<serde_json::Value, AgentError> {
        let service = self.web_service()?;
        let request = ee_agent_host::WebFetchRequest { url };
        let host = service
            .fetch_initial_host(&request)
            .map_err(|error| AgentError::HandlerError(error.to_string()))?;
        self.require_network_approval(session_id, &host, "fetch").await?;
        let mut approved = std::collections::BTreeSet::new();
        approved.insert(host);
        let response = service
            .fetch_with_approved_hosts(request, &approved)
            .await
            .map_err(|error| AgentError::HandlerError(error.to_string()))?;
        serde_json::to_value(response)
            .map_err(|error| AgentError::HandlerError(format!("web fetch reply: {error}")))
    }

    async fn web_browser_run(
        &self,
        session_id: &ee_agent_protocol::SessionId,
        request: ee_mcp::BrowserRunRequest,
    ) -> Result<serde_json::Value, AgentError> {
        let service = self.web_service()?;
        let host = service
            .browser_run_initial_host(&request)
            .map_err(|error| AgentError::HandlerError(error.to_string()))?;
        self.require_network_approval(session_id, &host, "browser").await?;
        let mut approved = std::collections::BTreeSet::new();
        approved.insert(host);
        let response = service
            .browser_run_with_approved_hosts_and_cancellation(
                request,
                &approved,
                &tokio_util::sync::CancellationToken::new(),
            )
            .await
            .map_err(|error| AgentError::HandlerError(error.to_string()))?;
        serde_json::to_value(response)
            .map_err(|error| AgentError::HandlerError(format!("web browser reply: {error}")))
    }

    fn web_service(&self) -> Result<&Arc<WebContextService<ReqwestWebTransport>>, AgentError> {
        self.web.as_ref().ok_or(AgentError::PermissionDenied {
            reason: String::from("agents.web_context is disabled for this headless host"),
        })
    }

    async fn require_network_approval(
        &self,
        session_id: &ee_agent_protocol::SessionId,
        host: &str,
        action: &str,
    ) -> Result<(), AgentError> {
        if self.web.as_ref().is_some_and(|service| service.is_preapproved_host(host)) {
            return Ok(());
        }
        self.require_approval(
            session_id,
            bounded_summary(&format!("retrieve {host} ({action})")),
            GateKind::Network { host: host.to_string(), action: action.to_string() },
        )
        .await
    }

    fn default_cwd(&self) -> Result<PathBuf, AgentError> {
        self.policy.roots().first().cloned().ok_or_else(|| AgentError::PermissionDenied {
            reason: String::from("no workspace root is configured for headless terminals"),
        })
    }

    async fn require_approval(
        &self,
        session_id: &ee_agent_protocol::SessionId,
        summary: String,
        kind: GateKind,
    ) -> Result<(), AgentError> {
        let request = GateRequest { session_id: session_id.clone(), summary, kind };
        match self.gate.authorize(request).await {
            GateDecision::Allow => Ok(()),
            GateDecision::Deny => Err(AgentError::PermissionDenied {
                reason: String::from("headless operation was not approved"),
            }),
        }
    }

    fn answer_elicitation(&self, request: &CreateElicitationRequest) -> CreateElicitationResponse {
        let action = match self.elicitation {
            HeadlessElicitationPolicy::Decline => ElicitationAction::Decline,
            HeadlessElicitationPolicy::Cancel => ElicitationAction::Cancel,
            HeadlessElicitationPolicy::AcceptDefaults => match &request.mode {
                ElicitationMode::Form(form) => default_elicitation_content(&form.requested_schema)
                    .map_or(ElicitationAction::Decline, |content| {
                        ElicitationAction::Accept(
                            ElicitationAcceptAction::new().content(Some(content)),
                        )
                    }),
                // A URL must be opened by a human; headless never accepts one.
                _ => ElicitationAction::Decline,
            },
        };
        CreateElicitationResponse::new(action)
    }
}

/// Builds an accept payload only when every required field carries a schema
/// default; optional fields with defaults are included too.
fn default_elicitation_content(
    schema: &ee_agent_protocol::ElicitationSchema,
) -> Option<std::collections::BTreeMap<String, ElicitationContentValue>> {
    let required = schema.required.as_deref().unwrap_or_default();
    if required.iter().any(|name| schema.properties.get(name).and_then(property_default).is_none())
    {
        return None;
    }
    let mut content = std::collections::BTreeMap::new();
    for (name, property) in &schema.properties {
        if let Some(value) = property_default(property) {
            content.insert(name.clone(), value);
        }
    }
    Some(content)
}

fn property_default(property: &ElicitationPropertySchema) -> Option<ElicitationContentValue> {
    match property {
        ElicitationPropertySchema::String(property) => {
            property.default.clone().map(ElicitationContentValue::String)
        }
        ElicitationPropertySchema::Number(property) => {
            property.default.map(ElicitationContentValue::Number)
        }
        ElicitationPropertySchema::Integer(property) => {
            property.default.map(ElicitationContentValue::Integer)
        }
        ElicitationPropertySchema::Boolean(property) => {
            property.default.map(ElicitationContentValue::Boolean)
        }
        ElicitationPropertySchema::Array(property) => {
            property.default.clone().map(ElicitationContentValue::StringArray)
        }
        _ => None,
    }
}

fn bounded_summary(text: &str) -> String {
    const MAX_SUMMARY_CHARS: usize = 512;
    let mut chars = text.chars();
    let summary: String = chars.by_ref().take(MAX_SUMMARY_CHARS).collect();
    if chars.next().is_some() { format!("{summary}…") } else { summary }
}

fn unsupported(method: &str) -> AgentError {
    AgentError::CapabilityUnsupported { method: method.to_string() }
}

/// Proxy calls carry a logical connection scope, not an ACP session id. One
/// bounded synthetic id keeps approval bookkeeping session-shaped without
/// leaking across root sessions.
fn proxy_session() -> ee_agent_protocol::SessionId {
    ee_agent_protocol::SessionId::new("headless-mcp-proxy")
}

impl ClientRequestHandler for HeadlessHandler {
    fn capabilities(&self) -> HandlerCapabilities {
        HandlerCapabilities {
            fs_read: true,
            fs_write: true,
            terminal: true,
            // Forms are answered (declined/cancelled or accepted from
            // defaults) so agents receive a normal action instead of a
            // capability error. Headless never opens URLs.
            elicitation_form: true,
            web_context: self.web.is_some(),
            ..HandlerCapabilities::none()
        }
    }

    fn handle(
        &self,
        request: ClientRequest,
    ) -> Pin<Box<dyn Future<Output = ClientRequestResult> + Send + '_>> {
        Box::pin(async move {
            match request {
                ClientRequest::ReadTextFile(request) => Ok(ClientRequestResponse::ReadTextFile(
                    ee_agent_protocol::ReadTextFileResponse::new(self.read_text(&request).await?),
                )),
                ClientRequest::WriteTextFile(request) => {
                    self.write_text(&request).await?;
                    Ok(ClientRequestResponse::WriteTextFile(
                        ee_agent_protocol::WriteTextFileResponse::new(),
                    ))
                }
                ClientRequest::CreateTerminal(request) => {
                    let terminal_id = self.create_terminal(&request).await?;
                    Ok(ClientRequestResponse::CreateTerminal(
                        ee_agent_protocol::CreateTerminalResponse::new(
                            ee_agent_protocol::TerminalId::new(terminal_id),
                        ),
                    ))
                }
                ClientRequest::TerminalOutput(request) => {
                    let (output, truncated, exit_status) = self
                        .terminals
                        .output(&request.terminal_id, request.session_id.0.as_ref())?;
                    let mut response =
                        ee_agent_protocol::TerminalOutputResponse::new(output, truncated);
                    if let Some(exit_status) = exit_status {
                        response = response.exit_status(exit_status);
                    }
                    Ok(ClientRequestResponse::TerminalOutput(response))
                }
                ClientRequest::WaitForTerminalExit(request) => {
                    let status = self
                        .terminals
                        .wait(&request.terminal_id, request.session_id.0.as_ref())
                        .await?;
                    Ok(ClientRequestResponse::WaitForTerminalExit(
                        ee_agent_protocol::WaitForTerminalExitResponse::new(status),
                    ))
                }
                ClientRequest::KillTerminal(request) => {
                    self.terminals.kill(&request.terminal_id, request.session_id.0.as_ref())?;
                    Ok(ClientRequestResponse::KillTerminal(
                        ee_agent_protocol::KillTerminalResponse::new(),
                    ))
                }
                ClientRequest::ReleaseTerminal(request) => {
                    self.terminals.release(&request.terminal_id, request.session_id.0.as_ref())?;
                    Ok(ClientRequestResponse::ReleaseTerminal(
                        ee_agent_protocol::ReleaseTerminalResponse::new(),
                    ))
                }
                ClientRequest::ProxyWebSearch { query, .. } => {
                    Ok(ClientRequestResponse::ProxyValue(
                        self.web_search(&proxy_session(), query).await?,
                    ))
                }
                ClientRequest::ProxyFetchUrl { url, .. } => Ok(ClientRequestResponse::ProxyValue(
                    self.web_fetch(&proxy_session(), url).await?,
                )),
                ClientRequest::ProxyBrowserRun { request: browser, .. } => {
                    Ok(ClientRequestResponse::ProxyValue(
                        self.web_browser_run(&proxy_session(), browser).await?,
                    ))
                }
                ClientRequest::CreateElicitation(request) => {
                    Ok(ClientRequestResponse::CreateElicitation(self.answer_elicitation(&request)))
                }
                other => Err(unsupported(other.method())),
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::time::Duration;

    use ee_agent_protocol::SessionId;
    use tempfile::tempdir;

    use super::*;
    use crate::permissions::gate::GateDecision;

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum Answer {
        Allow,
        Deny,
        DenyAfter(Duration),
    }

    struct ScriptedGate(Answer);

    impl ApprovalGate for ScriptedGate {
        fn authorize(
            &self,
            _request: GateRequest,
        ) -> Pin<Box<dyn Future<Output = GateDecision> + Send + '_>> {
            Box::pin(async move {
                match self.0 {
                    Answer::Allow => GateDecision::Allow,
                    Answer::Deny => GateDecision::Deny,
                    Answer::DenyAfter(delay) => {
                        tokio::time::sleep(delay).await;
                        GateDecision::Deny
                    }
                }
            })
        }
    }

    fn handler(root: &Path, answer: Answer) -> HeadlessHandler {
        HeadlessHandler::new(vec![root.to_path_buf()], Arc::new(ScriptedGate(answer)))
    }

    async fn call(handler: &HeadlessHandler, request: ClientRequest) -> ClientRequestResult {
        handler.handle(request).await
    }

    #[tokio::test]
    async fn reads_inside_the_root_and_denies_outside() {
        let inside = tempdir().expect("inside");
        let outside = tempdir().expect("outside");
        let inside_file = inside.path().join("inside.txt");
        std::fs::write(&inside_file, "inside").expect("write");
        let outside_file = outside.path().join("outside.txt");
        std::fs::write(&outside_file, "outside").expect("write");
        let handler = handler(inside.path(), Answer::Deny);

        let response = call(
            &handler,
            ClientRequest::ReadTextFile(ReadTextFileRequest::new(
                SessionId::new("s-1"),
                &inside_file,
            )),
        )
        .await
        .expect("inside read");
        assert!(matches!(
            response,
            ClientRequestResponse::ReadTextFile(response) if response.content == "inside"
        ));

        let error = call(
            &handler,
            ClientRequest::ReadTextFile(ReadTextFileRequest::new(
                SessionId::new("s-1"),
                &outside_file,
            )),
        )
        .await
        .expect_err("outside read");
        assert!(matches!(error, AgentError::PermissionDenied { .. }));
    }

    #[tokio::test]
    async fn writes_require_approval() {
        let dir = tempdir().expect("dir");
        let target = dir.path().join("new.txt");

        let denied = handler(dir.path(), Answer::Deny);
        let error = call(
            &denied,
            ClientRequest::WriteTextFile(WriteTextFileRequest::new(
                SessionId::new("s-1"),
                &target,
                "data",
            )),
        )
        .await
        .expect_err("denied write");
        assert!(matches!(error, AgentError::PermissionDenied { .. }));
        assert!(!target.exists());

        let allowed = handler(dir.path(), Answer::Allow);
        call(
            &allowed,
            ClientRequest::WriteTextFile(WriteTextFileRequest::new(
                SessionId::new("s-1"),
                &target,
                "data",
            )),
        )
        .await
        .expect("allowed write");
        assert_eq!(std::fs::read_to_string(&target).expect("read"), "data");
    }

    #[tokio::test]
    async fn an_approval_that_never_answers_ends_denied() {
        let dir = tempdir().expect("dir");
        let target = dir.path().join("new.txt");
        let handler = handler(dir.path(), Answer::DenyAfter(Duration::from_millis(25)));
        let error = call(
            &handler,
            ClientRequest::WriteTextFile(WriteTextFileRequest::new(
                SessionId::new("s-1"),
                &target,
                "data",
            )),
        )
        .await
        .expect_err("timed-out approval");
        assert!(matches!(error, AgentError::PermissionDenied { .. }));
        assert!(!target.exists());
    }

    #[tokio::test]
    async fn terminal_sandbox_spec_failure_fails_closed() {
        let dir = tempdir().expect("dir");
        let missing = dir.path().join("missing-write-path");
        let policy = ee_sandbox::SandboxPolicy {
            write_paths: vec![missing],
            ..ee_sandbox::SandboxPolicy::default()
        };
        let handler = handler(dir.path(), Answer::Allow).with_terminal_sandbox(Some(policy));
        let request = CreateTerminalRequest::new(SessionId::new("s-1"), "/bin/sh")
            .args(vec!["-c".to_string(), "printf hello".to_string()]);
        let error = call(&handler, ClientRequest::CreateTerminal(request))
            .await
            .expect_err("uncontainable terminal must fail closed");
        assert!(
            matches!(error, AgentError::PermissionDenied { ref reason } if reason.contains("cannot contain")),
            "{error:?}"
        );
        assert!(handler.terminals().is_empty());
    }

    #[tokio::test]
    async fn terminal_creation_is_gated_and_owned() {
        let dir = tempdir().expect("dir");
        let request = CreateTerminalRequest::new(SessionId::new("s-1"), "/bin/sh")
            .args(vec!["-c".to_string(), "printf hello".to_string()]);

        let denied = handler(dir.path(), Answer::Deny);
        let error = call(&denied, ClientRequest::CreateTerminal(request.clone()))
            .await
            .expect_err("denied terminal");
        assert!(matches!(error, AgentError::PermissionDenied { .. }));
        assert!(denied.terminals().is_empty());

        let allowed = handler(dir.path(), Answer::Allow);
        let response =
            call(&allowed, ClientRequest::CreateTerminal(request)).await.expect("allowed terminal");
        let ClientRequestResponse::CreateTerminal(response) = response else {
            panic!("unexpected response");
        };
        let terminal_id = response.terminal_id;

        let status = allowed.terminals().wait(&terminal_id, "s-1").await.expect("wait");
        assert_eq!(status.exit_code, Some(0));

        let mut output = String::new();
        for _ in 0..50 {
            let (text, _, _) = allowed.terminals().output(&terminal_id, "s-1").expect("output");
            output = text;
            if output.contains("hello") {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(output.contains("hello"), "output was {output:?}");

        let error = allowed.terminals().output(&terminal_id, "s-2").expect_err("ownership");
        assert!(matches!(error, AgentError::PermissionDenied { .. }));
        assert!(!allowed.terminals().kill(&terminal_id, "s-1").expect("second kill"));
        assert!(!allowed.terminals().kill(&terminal_id, "s-1").expect("third kill"));

        allowed.terminals().release(&terminal_id, "s-1").expect("release");
        assert!(allowed.terminals().is_empty());
    }

    #[tokio::test]
    async fn unsupported_capabilities_fail_closed() {
        let dir = tempdir().expect("dir");
        let handler = handler(dir.path(), Answer::Allow);
        let error = handler
            .handle(ClientRequest::ApproveWorkspaceMemoryMutation {
                operation: ee_agent_host::WorkspaceMemoryMutationOperation::Remember,
                key: String::from("k"),
            })
            .await
            .expect_err("unsupported");
        assert!(matches!(error, AgentError::CapabilityUnsupported { .. }));
    }

    #[tokio::test]
    async fn reference_roots_allow_relative_reads_but_not_writes() {
        let root = tempdir().expect("root");
        let reference = tempdir().expect("reference");
        std::fs::write(reference.path().join("guide.md"), "reference text").unwrap();
        let handler = HeadlessHandler::deny_all(vec![root.path().to_path_buf()])
            .with_reference_roots(std::collections::BTreeMap::from([(
                String::from("docs"),
                std::fs::canonicalize(reference.path()).unwrap(),
            )]));
        let ClientRequestResponse::ReadTextFile(response) = handler
            .handle(ClientRequest::ReadTextFile(ReadTextFileRequest::new("s1", "docs/guide.md")))
            .await
            .expect("reference read")
        else {
            panic!("wrong response variant");
        };
        assert_eq!(response.content, "reference text");

        let error = handler
            .handle(ClientRequest::WriteTextFile(WriteTextFileRequest::new(
                "s1",
                reference.path().join("guide.md"),
                "changed",
            )))
            .await
            .expect_err("reference writes stay denied");
        assert!(matches!(error, AgentError::PermissionDenied { .. }));
    }

    #[test]
    fn capabilities_advertise_files_terminals_and_form_elicitation() {
        let capabilities = HeadlessHandler::deny_all(Vec::new()).capabilities();
        assert!(capabilities.fs_read);
        assert!(capabilities.fs_write);
        assert!(capabilities.terminal);
        assert!(capabilities.elicitation_form);
        assert!(!capabilities.elicitation_url);
        assert!(!capabilities.proxy_discovery);
    }

    fn form_request() -> ClientRequest {
        use ee_agent_protocol::{
            ElicitationFormMode, ElicitationSchema, ElicitationScope, ElicitationSessionScope,
        };
        let scope = ElicitationScope::Session(ElicitationSessionScope::new("s1"));
        ClientRequest::CreateElicitation(CreateElicitationRequest::new(
            ElicitationFormMode::new(scope, ElicitationSchema::new()),
            "approve?",
        ))
    }

    #[tokio::test]
    async fn elicitation_policy_declines_or_accepts_empty_form() {
        let dir = tempdir().expect("dir");
        let handler = HeadlessHandler::deny_all(vec![dir.path().to_path_buf()]);
        let ClientRequestResponse::CreateElicitation(response) =
            handler.handle(form_request()).await.expect("answered")
        else {
            panic!("wrong response variant");
        };
        assert!(matches!(response.action, ElicitationAction::Decline));

        let handler = HeadlessHandler::deny_all(vec![dir.path().to_path_buf()])
            .with_elicitation_policy(HeadlessElicitationPolicy::AcceptDefaults);
        let ClientRequestResponse::CreateElicitation(response) =
            handler.handle(form_request()).await.expect("answered")
        else {
            panic!("wrong response variant");
        };
        assert!(matches!(response.action, ElicitationAction::Accept(_)));
    }
}
