//! `ApprovalPrompt` construction and approval option helpers.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use ee_agent_host::ClientRequestResult;
use ee_agent_protocol::{CreateTerminalRequest, SessionId, WriteTextFileRequest};
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;

use crate::app::agents_mcp::ProxyRoute;
use crate::app::write_leases::{WriteLeaseId, WriteLeaseOwner};

use crate::policy::{
    AlwaysRuleCandidate, AlwaysRulePreview, McpInvocation, McpServerTrustCandidate,
};

use super::approval::{
    ALWAYS_ALLOW_LABEL, ApprovalChoice, ApprovalKind, DeferredExternalRead, DenyScopePreview,
    MandatoryConfirmation, PersistentDenyCandidate, PreparedWrite, ProxyWriteSpec, WebApprovalCall,
    WorkspaceMemoryApprovalOperation, WorkspaceMemoryApprovalTarget, WriteExpectation,
    WriteReplyKind,
};
use super::terminal::redact_env_display;
use super::write_diff::WriteDiffPreview;

/// A pending file-write or terminal-create approval.
#[derive(Debug)]
pub(crate) struct PtyApprovalOptions {
    pub(crate) cols: Option<u16>,
    pub(crate) rows: Option<u16>,
    pub(crate) name: Option<String>,
    /// True when `ee_terminal_open` omitted `command` and resolved the default shell.
    pub(crate) default_shell: bool,
}

#[derive(Debug)]
pub(crate) struct ApprovalPrompt {
    pub(crate) thread_index: Option<usize>,
    pub(crate) session_id: String,
    /// Owning MCP proxy connection scope for connection-scoped cleanup
    /// (`proxy-N` or an ACP-native connection id); `None` for direct ACP
    /// bridge prompts.
    pub(super) proxy_scope: Option<String>,
    /// Agent id of the requesting session (rule scoping; `None` for the
    /// MCP proxy session).
    pub(super) agent_id: Option<String>,
    pub(super) write_lease: Option<WriteLeaseId>,
    pub(super) write_lease_owner: Option<WriteLeaseOwner>,
    pub(crate) title: String,
    pub(crate) detail: String,
    /// Bounded unified diff preview for write prompts.
    pub(crate) diff_preview: Option<WriteDiffPreview>,
    /// The user expanded the diff preview with ctrl-o.
    pub(crate) diff_expanded: bool,
    /// `(label, choice)` option list; the user picks one with Enter.
    pub(crate) options: Vec<(String, ApprovalChoice)>,
    pub(crate) selected: usize,
    /// Clock time this prompt first reached the approval queue; assigned by
    /// the prompt timeout sweep.
    pub(super) started_at: Option<SystemTime>,
    pub(super) kind: ApprovalKind,
    /// Phase 3: validated generic MCP invocation behind this prompt, when
    /// the request is an eligible proxy tool call.  Presence gates the
    /// persistent `Allow always` option.
    pub(super) mcp: Option<McpInvocation>,
    /// Pinned server-trust candidate for this MCP transport, when one can be
    /// generated. Persisted only after the explicit preview confirmation.
    pub(super) mcp_server_candidate: Option<McpServerTrustCandidate>,
    pub(super) allow_candidates: Vec<(ApprovalChoice, AlwaysRuleCandidate)>,
    pub(super) confirming_allow: Option<ApprovalChoice>,
    pub(super) deny_candidate: Option<PersistentDenyCandidate>,
    pub(super) confirming_deny: bool,
    pub(super) mandatory_confirmation: Option<MandatoryConfirmation>,
    /// The owning orchestrator agent's risk classifier auto-approved this call.
    pub(super) classifier_auto: bool,
    /// Auto-dispatched terminals run inside the OS sandbox when available.
    pub(super) auto_sandboxed: bool,
    /// Literal patch edits behind an `ee_apply_patch` write prompt. Kept
    /// separate from the prepared content so agent-permission alignment can
    /// match the agent's original ordered edit list.
    pub(super) patch_edits: Option<Vec<(String, String)>>,
    /// Present for an interactive PTY open request; `None` preserves command
    /// terminal creation behavior.
    pub(super) terminal_pty: Option<PtyApprovalOptions>,
    pub(crate) reply: oneshot::Sender<ClientRequestResult>,
}

struct WritePromptInput<'a> {
    thread_index: Option<usize>,
    session_id: &'a SessionId,
    title: String,
    detail: String,
    prepared: PreparedWrite,
    mcp: Option<McpInvocation>,
    always_allowed: bool,
    reply: oneshot::Sender<ClientRequestResult>,
}

/// Inputs for one network approval prompt.
pub(super) struct WebApprovalPrompt {
    pub(super) route: ProxyRoute,
    pub(super) network_session_id: String,
    pub(super) requested_host: String,
    pub(super) current_host: String,
    pub(super) provider_label: Option<String>,
    pub(super) call: WebApprovalCall,
    pub(super) approved_hosts: BTreeSet<String>,
    pub(super) cancellation: CancellationToken,
    pub(super) reply: oneshot::Sender<ClientRequestResult>,
}

impl ApprovalPrompt {
    pub(super) fn write(
        thread_index: Option<usize>,
        session_id: &SessionId,
        request: &WriteTextFileRequest,
        always_allowed: bool,
        reply: oneshot::Sender<ClientRequestResult>,
    ) -> Self {
        Self::write_with(WritePromptInput {
            thread_index,
            session_id,
            title: String::from("fs/write_text_file"),
            detail: format!("{} ({} bytes)", request.path.display(), request.content.len()),
            prepared: PreparedWrite {
                path: request.path.clone(),
                content: request.content.clone(),
                tool_call_id: None,
                expectation: WriteExpectation::Blind,
                reply_kind: WriteReplyKind::FsWrite,
                proxy_edit_count: 0,
            },
            mcp: None,
            always_allowed,
            reply,
        })
    }

    /// Attaches the validated MCP invocation behind this prompt.
    pub(super) fn with_mcp(mut self, mcp: Option<McpInvocation>) -> Self {
        self.mcp = mcp;
        self
    }

    /// Records the MCP proxy connection that owns this prompt so closing that
    /// connection can drop its pending terminal approval without touching
    /// other connections or sessions.
    pub(super) fn with_proxy_scope(mut self, scope: impl Into<String>) -> Self {
        self.proxy_scope = Some(scope.into());
        self
    }

    pub(super) fn workspace_memory(
        operation: ee_agent_host::WorkspaceMemoryMutationOperation,
        key: String,
        target: WorkspaceMemoryApprovalTarget,
        reply: oneshot::Sender<ClientRequestResult>,
    ) -> Self {
        let operation = match operation {
            ee_agent_host::WorkspaceMemoryMutationOperation::Remember => {
                WorkspaceMemoryApprovalOperation::Remember
            }
            ee_agent_host::WorkspaceMemoryMutationOperation::Replace => {
                WorkspaceMemoryApprovalOperation::Replace
            }
            ee_agent_host::WorkspaceMemoryMutationOperation::Verify => {
                WorkspaceMemoryApprovalOperation::Verify
            }
            ee_agent_host::WorkspaceMemoryMutationOperation::Forget => {
                WorkspaceMemoryApprovalOperation::Forget
            }
        };
        Self::workspace_memory_management(operation, key, target, reply)
    }

    pub(super) fn workspace_memory_management(
        operation: WorkspaceMemoryApprovalOperation,
        key: String,
        target: WorkspaceMemoryApprovalTarget,
        reply: oneshot::Sender<ClientRequestResult>,
    ) -> Self {
        let operation_label = operation.label();
        Self {
            thread_index: None,
            session_id: SessionId::new("workspace-memory").0.to_string(),
            proxy_scope: None,
            agent_id: None,
            write_lease: None,
            write_lease_owner: None,
            title: String::from("workspace memory mutation"),
            detail: format!("operation: {operation_label}\nkey: {key}"),
            options: vec![
                (String::from("Allow once"), ApprovalChoice::AllowOnce),
                (String::from("Deny"), ApprovalChoice::DenyOnce),
            ],
            selected: 0,
            started_at: None,
            kind: ApprovalKind::WorkspaceMemoryApproval { operation, key, target },
            mcp: None,
            mcp_server_candidate: None,
            allow_candidates: Vec::new(),
            confirming_allow: None,
            deny_candidate: None,
            confirming_deny: false,
            mandatory_confirmation: None,
            classifier_auto: false,
            diff_preview: None,
            diff_expanded: false,
            auto_sandboxed: false,
            patch_edits: None,
            terminal_pty: None,
            reply,
        }
    }

    pub(super) fn workspace_memory_proxy(
        operation: WorkspaceMemoryApprovalOperation,
        target: WorkspaceMemoryApprovalTarget,
        reply: oneshot::Sender<ClientRequestResult>,
    ) -> Self {
        let mut prompt =
            Self::workspace_memory_management(operation, String::from("[redacted]"), target, reply);
        prompt.detail = format!("operation: {}\npayload: [redacted]", operation.label());
        prompt
    }

    pub(super) fn filesystem(
        operation: crate::app::agent_filesystem::FilesystemOperation,
        reply: oneshot::Sender<ClientRequestResult>,
    ) -> Self {
        Self {
            thread_index: None,
            session_id: SessionId::new("proxy").0.to_string(),
            proxy_scope: None,
            agent_id: None,
            write_lease: None,
            write_lease_owner: None,
            title: operation.tool_name().to_string(),
            detail: operation.detail(),
            options: approval_options(false),
            selected: 0,
            started_at: None,
            kind: ApprovalKind::Filesystem { operation },
            mcp: None,
            mcp_server_candidate: None,
            allow_candidates: Vec::new(),
            confirming_allow: None,
            deny_candidate: None,
            confirming_deny: false,
            mandatory_confirmation: None,
            classifier_auto: false,
            diff_preview: None,
            diff_expanded: false,
            auto_sandboxed: false,
            patch_edits: None,
            terminal_pty: None,
            reply,
        }
    }

    pub(super) fn proxy_write(
        spec: ProxyWriteSpec,
        mcp: Option<McpInvocation>,
        always_allowed: bool,
        reply: oneshot::Sender<ClientRequestResult>,
    ) -> Self {
        let session_id = SessionId::new("proxy");
        let detail = mcp.as_ref().map(mcp_approval_detail).unwrap_or(spec.detail);
        Self::write_with(WritePromptInput {
            thread_index: None,
            session_id: &session_id,
            title: spec.title,
            detail,
            prepared: spec.prepared,
            mcp,
            always_allowed,
            reply,
        })
    }

    fn write_with(input: WritePromptInput<'_>) -> Self {
        let WritePromptInput {
            thread_index,
            session_id,
            title,
            detail,
            prepared,
            mcp,
            always_allowed,
            reply,
        } = input;
        Self {
            thread_index,
            session_id: session_id.0.to_string(),
            proxy_scope: None,
            agent_id: None,
            write_lease: None,
            write_lease_owner: None,
            title,
            detail,
            options: approval_options(always_allowed),
            selected: 0,
            started_at: None,
            kind: ApprovalKind::Write {
                path: prepared.path,
                content: prepared.content,
                tool_call_id: prepared.tool_call_id,
                expectation: prepared.expectation,
                reply_kind: prepared.reply_kind,
                proxy_edit_count: prepared.proxy_edit_count,
            },
            mcp,
            mcp_server_candidate: None,
            allow_candidates: Vec::new(),
            confirming_allow: None,
            deny_candidate: None,
            confirming_deny: false,
            mandatory_confirmation: None,
            classifier_auto: false,
            diff_preview: None,
            diff_expanded: false,
            auto_sandboxed: false,
            patch_edits: None,
            terminal_pty: None,
            reply,
        }
    }

    pub(super) fn proxy_write_batch(
        title: String,
        detail: String,
        writes: Vec<PreparedWrite>,
        total_edit_count: u32,
        mcp: Option<McpInvocation>,
        always_allowed: bool,
        reply: oneshot::Sender<ClientRequestResult>,
    ) -> Self {
        Self {
            thread_index: None,
            session_id: SessionId::new("proxy").0.to_string(),
            proxy_scope: None,
            agent_id: None,
            write_lease: None,
            write_lease_owner: None,
            title,
            detail: mcp.as_ref().map(mcp_approval_detail).unwrap_or(detail),
            options: approval_options(always_allowed),
            selected: 0,
            started_at: None,
            kind: ApprovalKind::WriteBatch { writes, total_edit_count },
            mcp,
            mcp_server_candidate: None,
            allow_candidates: Vec::new(),
            confirming_allow: None,
            deny_candidate: None,
            confirming_deny: false,
            mandatory_confirmation: None,
            classifier_auto: false,
            diff_preview: None,
            diff_expanded: false,
            auto_sandboxed: false,
            patch_edits: None,
            terminal_pty: None,
            reply,
        }
    }

    pub(super) fn web(prompt: WebApprovalPrompt) -> Self {
        let WebApprovalPrompt {
            route,
            network_session_id,
            requested_host,
            current_host,
            provider_label,
            call,
            approved_hosts,
            cancellation,
            reply,
        } = prompt;
        let action = match &call {
            WebApprovalCall::Search { .. } => "web search",
            WebApprovalCall::Fetch { .. } => "fetch URL",
            WebApprovalCall::BrowserRun { request } => match request.action {
                ee_mcp::BrowserRunAction::Content => "Browser Run content",
                ee_mcp::BrowserRunAction::Screenshot => "Browser Run screenshot",
                ee_mcp::BrowserRunAction::Markdown => "Browser Run markdown",
                ee_mcp::BrowserRunAction::Scrape => "Browser Run scrape",
                ee_mcp::BrowserRunAction::Json => "Browser Run JSON extraction",
                ee_mcp::BrowserRunAction::Links => "Browser Run links",
            },
        };
        Self {
            thread_index: None,
            // Network grants bind both transport and opaque connection scope.
            // A later stdio or ACP connection cannot reuse this decision.
            session_id: network_session_id,
            proxy_scope: None,
            agent_id: None,
            write_lease: None,
            write_lease_owner: None,
            title: format!("network/{action}"),
            detail: match provider_label.as_deref() {
                Some(provider) => format!("provider: {provider} · host: {current_host}"),
                None => format!("host: {current_host}"),
            },
            options: approval_options(false),
            selected: 0,
            started_at: None,
            kind: ApprovalKind::Network {
                route,
                requested_host,
                current_host,
                call,
                approved_hosts,
                cancellation,
            },
            mcp: None,
            mcp_server_candidate: None,
            allow_candidates: Vec::new(),
            confirming_allow: None,
            deny_candidate: None,
            confirming_deny: false,
            mandatory_confirmation: None,
            classifier_auto: false,
            diff_preview: None,
            diff_expanded: false,
            auto_sandboxed: false,
            patch_edits: None,
            terminal_pty: None,
            reply,
        }
    }

    /// One external directory read awaiting approval (I21). The detail is
    /// bounded to the directory and requested path; no file contents or
    /// environment values are rendered.
    pub(super) fn external_read(
        session_id: &str,
        directory: PathBuf,
        requested: &Path,
        read: DeferredExternalRead,
        reply: oneshot::Sender<ClientRequestResult>,
    ) -> Self {
        Self {
            thread_index: None,
            session_id: session_id.to_string(),
            proxy_scope: None,
            agent_id: None,
            write_lease: None,
            write_lease_owner: None,
            title: String::from("external directory read"),
            detail: format!("directory: {}\npath: {}", directory.display(), requested.display()),
            // A session grant is the widest scope offered; there is no
            // always-allow here because external reads never persist to disk.
            options: vec![
                (String::from("Allow once"), ApprovalChoice::AllowOnce),
                (String::from("Allow directory for session"), ApprovalChoice::AllowSession),
                (String::from("Deny"), ApprovalChoice::DenyOnce),
            ],
            selected: 0,
            started_at: None,
            kind: ApprovalKind::ExternalRead { directory, read },
            mcp: None,
            mcp_server_candidate: None,
            allow_candidates: Vec::new(),
            confirming_allow: None,
            deny_candidate: None,
            confirming_deny: false,
            mandatory_confirmation: None,
            classifier_auto: false,
            diff_preview: None,
            diff_expanded: false,
            auto_sandboxed: false,
            patch_edits: None,
            terminal_pty: None,
            reply,
        }
    }

    pub(super) fn terminal(
        thread_index: Option<usize>,
        agent_id: Option<String>,
        session_id: &SessionId,
        request: &CreateTerminalRequest,
        reply: oneshot::Sender<ClientRequestResult>,
        always_allowed: bool,
    ) -> Self {
        Self::terminal_with_pty(
            thread_index,
            agent_id,
            session_id,
            request,
            reply,
            always_allowed,
            None,
        )
    }

    pub(super) fn terminal_open(
        thread_index: Option<usize>,
        agent_id: Option<String>,
        session_id: &SessionId,
        request: &CreateTerminalRequest,
        pty: PtyApprovalOptions,
        reply: oneshot::Sender<ClientRequestResult>,
        always_allowed: bool,
    ) -> Self {
        Self::terminal_with_pty(
            thread_index,
            agent_id,
            session_id,
            request,
            reply,
            always_allowed,
            Some(pty),
        )
    }

    fn terminal_with_pty(
        thread_index: Option<usize>,
        agent_id: Option<String>,
        session_id: &SessionId,
        request: &CreateTerminalRequest,
        reply: oneshot::Sender<ClientRequestResult>,
        always_allowed: bool,
        terminal_pty: Option<PtyApprovalOptions>,
    ) -> Self {
        let command = if request.args.is_empty() {
            request.command.clone()
        } else {
            format!("{} {}", request.command, request.args.join(" "))
        };
        let cwd = request
            .cwd
            .as_ref()
            .map(|path| path.display().to_string())
            .unwrap_or_else(|| String::from("(default)"));
        let env = redact_env_display(&request.env);
        let env_text = if env.is_empty() {
            String::from("(inherited, secrets filtered)")
        } else {
            env.iter().map(|(name, value)| format!("{name}={value}")).collect::<Vec<_>>().join(" ")
        };
        let (title, pty_detail) = match &terminal_pty {
            Some(pty) => {
                let mut parts = Vec::new();
                if let Some(cols) = pty.cols {
                    parts.push(format!("cols:{cols}"));
                }
                if let Some(rows) = pty.rows {
                    parts.push(format!("rows:{rows}"));
                }
                if let Some(name) = &pty.name {
                    parts.push(format!("name:{name}"));
                }
                let detail = if parts.is_empty() {
                    String::new()
                } else {
                    format!(" · {}", parts.join(" "))
                };
                (String::from("terminal/open"), detail)
            }
            None => (String::from("terminal/create"), String::new()),
        };
        Self {
            thread_index,
            session_id: session_id.0.to_string(),
            proxy_scope: None,
            agent_id,
            write_lease: None,
            write_lease_owner: None,
            title,
            detail: format!("{command} · cwd: {cwd} · env: {env_text}{pty_detail}"),
            options: approval_options(always_allowed),
            selected: 0,
            started_at: None,
            kind: ApprovalKind::TerminalCreate { request: request.clone() },
            mcp: None,
            mcp_server_candidate: None,
            allow_candidates: Vec::new(),
            confirming_allow: None,
            deny_candidate: None,
            confirming_deny: false,
            mandatory_confirmation: None,
            classifier_auto: false,
            diff_preview: None,
            diff_expanded: false,
            auto_sandboxed: false,
            patch_edits: None,
            terminal_pty,
            reply,
        }
    }

    pub(crate) fn allow_confirmation_preview(&self) -> Option<&AlwaysRulePreview> {
        let choice = self.confirming_allow?;
        if matches!(choice, ApprovalChoice::AllowServer | ApprovalChoice::AllowServerExecution) {
            return self.mcp_server_candidate.as_ref().map(|candidate| &candidate.preview);
        }
        self.allow_candidates.iter().find_map(|(candidate_choice, candidate)| {
            (*candidate_choice == choice).then_some(&candidate.preview)
        })
    }

    pub(crate) fn deny_confirmation_preview(&self) -> Option<&DenyScopePreview> {
        self.confirming_deny
            .then(|| self.deny_candidate.as_ref().map(|candidate| &candidate.preview))
            .flatten()
    }

    pub(crate) fn is_confirming_rule(&self) -> bool {
        self.confirming_deny || self.confirming_allow.is_some()
    }

    pub(crate) fn confirming_allow_choice(&self) -> Option<ApprovalChoice> {
        self.confirming_allow
    }

    pub(crate) fn mandatory_confirmation(&self) -> Option<&MandatoryConfirmation> {
        self.mandatory_confirmation.as_ref()
    }

    /// Marks a prompt as eligible for classifier auto-approval.
    pub(super) fn with_classifier_auto(mut self, auto: bool) -> Self {
        self.classifier_auto = auto;
        self
    }

    /// Carries the original ordered patch edits for alignment matching.
    pub(super) fn with_patch_edits(mut self, edits: Vec<(String, String)>) -> Self {
        self.patch_edits = Some(edits);
        self
    }
}

/// The approval option list.  `always_allowed` adds the workspace-wide
/// always-allow option (persisted to the host-local trust store).  Callers
/// pass it only for eligible operations while the workspace trust decision is
/// `trusted`; deny/session options never depend on it.
fn approval_options(always_allowed: bool) -> Vec<(String, ApprovalChoice)> {
    let mut options = [
        ApprovalChoice::AllowOnce,
        ApprovalChoice::AllowSession,
        ApprovalChoice::DenyOnce,
        ApprovalChoice::DenySession,
    ]
    .into_iter()
    .map(|choice| (choice.label().to_string(), choice))
    .collect::<Vec<_>>();
    if always_allowed {
        options.push((ALWAYS_ALLOW_LABEL.to_string(), ApprovalChoice::AllowAlways));
    }
    options
}

/// Redacted MCP approval text: server, tool, side-effect class, and bounded
/// canonical arguments only (Phase 3); never renders secrets, environment
/// values, or file contents.
fn mcp_approval_detail(invocation: &McpInvocation) -> String {
    format!(
        "server: {} · tool: {} · class: {} · args: {}",
        invocation.server,
        invocation.tool,
        invocation.category.as_str(),
        redact_arguments_display(&invocation.arguments_json),
    )
}

/// Bounded argument display; oversized canonical payloads are truncated.
fn redact_arguments_display(arguments: &str) -> String {
    const MAX_DISPLAY_BYTES: usize = 200;
    if arguments.len() <= MAX_DISPLAY_BYTES {
        arguments.to_string()
    } else {
        format!("{}…", &arguments[..MAX_DISPLAY_BYTES])
    }
}

// ── Action log ───────────────────────────────────────────────────────────────

/// Redacted lifecycle metadata about a matched persistent grant (Phase 6).
pub(super) struct TrustGrantStatus {
    pub(super) remaining_uses: Option<u64>,
    pub(super) expires_at: Option<SystemTime>,
}

/// UTC RFC3339 display for a grant expiry; no paths or secrets.
pub(super) fn format_expiry_utc(time: SystemTime) -> String {
    let datetime: chrono::DateTime<chrono::Utc> = time.into();
    datetime.to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}

#[cfg(test)]
use super::approval::ApprovalPolicy;
#[cfg(test)]
use super::approval::SessionChoice;
#[cfg(test)]
use super::approval::approval_fingerprint;
#[cfg(test)]
use super::approval::session_decision;
#[cfg(test)]
use super::bridge_ui::BridgeUiHandler;
#[cfg(test)]
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn network_approval_exposes_only_route_and_canonical_host() {
        let query = "private search query";
        let url = "https://docs.example/private/path?token=super-secret";
        let (reply, _receiver) = oneshot::channel();
        let prompt = ApprovalPrompt::web(WebApprovalPrompt {
            route: ProxyRoute::Stdio,
            network_session_id: String::from("proxy-network:stdio:ee --mcp-proxy:test"),
            requested_host: String::from("docs.example"),
            current_host: String::from("docs.example"),
            provider_label: None,
            call: WebApprovalCall::Fetch { url: String::from(url) },
            approved_hosts: BTreeSet::new(),
            cancellation: CancellationToken::new(),
            reply,
        });
        let rendered = format!("{prompt:?}");
        assert_eq!(prompt.title, "network/fetch URL");
        assert_eq!(prompt.detail, "host: docs.example");
        assert!(!rendered.contains(query));
        assert!(!rendered.contains(url));
        assert!(!rendered.contains("super-secret"));
        assert_eq!(prompt.options.len(), 4);
        assert!(prompt.options.iter().all(|(_, choice)| *choice != ApprovalChoice::AllowAlways));
    }

    #[test]
    fn network_redirect_prompt_keeps_requested_host_but_scopes_grant_to_current_host() {
        let (reply, _receiver) = oneshot::channel();
        let prompt = ApprovalPrompt::web(WebApprovalPrompt {
            route: ProxyRoute::Stdio,
            network_session_id: String::from("proxy-network:stdio:ee --mcp-proxy:test"),
            requested_host: String::from("origin.example"),
            current_host: String::from("redirect.example"),
            provider_label: Some(String::from("Exa")),
            call: WebApprovalCall::Search { query: String::from("private") },
            approved_hosts: BTreeSet::from([String::from("origin.example")]),
            cancellation: CancellationToken::new(),
            reply,
        });
        assert_eq!(prompt.detail, "provider: Exa · host: redirect.example");
        let rendered = format!("{prompt:?}");
        assert!(!rendered.contains("private"));
        assert_eq!(
            approval_fingerprint(&prompt.kind),
            "network:stdio:ee --mcp-proxy:search:redirect.example"
        );
        match &prompt.kind {
            ApprovalKind::Network { requested_host, current_host, approved_hosts, .. } => {
                assert_eq!(requested_host, "origin.example");
                assert_eq!(current_host, "redirect.example");
                assert!(approved_hosts.contains("origin.example"));
                assert!(!approved_hosts.contains("redirect.example"));
            }
            _ => panic!("expected network prompt"),
        }
    }

    #[test]
    fn network_search_and_fetch_grants_are_scoped_to_their_actions() {
        let (search_reply, _search_receiver) = oneshot::channel();
        let search = ApprovalPrompt::web(WebApprovalPrompt {
            route: ProxyRoute::Stdio,
            network_session_id: String::from("proxy-network:stdio:ee --mcp-proxy:test"),
            requested_host: String::from("api.exa.ai"),
            current_host: String::from("api.exa.ai"),
            provider_label: Some(String::from("Exa")),
            call: WebApprovalCall::Search { query: String::from("private") },
            approved_hosts: BTreeSet::new(),
            cancellation: CancellationToken::new(),
            reply: search_reply,
        });
        let (fetch_reply, _fetch_receiver) = oneshot::channel();
        let fetch = ApprovalPrompt::web(WebApprovalPrompt {
            route: ProxyRoute::Stdio,
            network_session_id: String::from("proxy-network:stdio:ee --mcp-proxy:test"),
            requested_host: String::from("api.exa.ai"),
            current_host: String::from("api.exa.ai"),
            provider_label: None,
            call: WebApprovalCall::Fetch { url: String::from("https://api.exa.ai/source") },
            approved_hosts: BTreeSet::new(),
            cancellation: CancellationToken::new(),
            reply: fetch_reply,
        });

        assert_ne!(approval_fingerprint(&search.kind), approval_fingerprint(&fetch.kind));
    }

    #[test]
    fn network_session_fingerprints_are_route_and_connection_scoped() {
        let make_prompt = |route, scope: &str| {
            let (reply, _receiver) = oneshot::channel();
            ApprovalPrompt::web(WebApprovalPrompt {
                route,
                network_session_id: format!("proxy-network:{}:{scope}", route.transport_identity()),
                requested_host: String::from("docs.example"),
                current_host: String::from("docs.example"),
                provider_label: Some(String::from("Exa")),
                call: WebApprovalCall::Search { query: String::from("must stay private") },
                approved_hosts: BTreeSet::new(),
                cancellation: CancellationToken::new(),
                reply,
            })
        };
        let stdio = make_prompt(ProxyRoute::Stdio, "connection-a");
        let second_stdio = make_prompt(ProxyRoute::Stdio, "connection-b");
        let acp = make_prompt(ProxyRoute::AcpNative, "connection-a");
        let stdio_fingerprint = approval_fingerprint(&stdio.kind);
        let acp_fingerprint = approval_fingerprint(&acp.kind);
        assert_ne!(stdio_fingerprint, acp_fingerprint);
        assert_ne!(stdio.session_id, second_stdio.session_id);
        assert!(!stdio_fingerprint.contains("must stay private"));
        assert!(!acp_fingerprint.contains("must stay private"));

        let mut policy = ApprovalPolicy::default();
        policy.record(&stdio.session_id, &stdio_fingerprint, SessionChoice::Allow);
        assert_eq!(
            policy.lookup(&acp.session_id, &acp_fingerprint),
            None,
            "stdio host decision must not apply to ACP-native route"
        );
        assert_eq!(
            policy.lookup(&second_stdio.session_id, &stdio_fingerprint),
            None,
            "one stdio connection must not reuse another connection's network grant"
        );
    }

    #[test]
    fn workspace_memory_approval_is_one_time_and_redacts_value() {
        let secret = "do-not-show-this-value";
        let (reply, _receiver) = oneshot::channel();
        let prompt = ApprovalPrompt::workspace_memory(
            ee_agent_host::WorkspaceMemoryMutationOperation::Remember,
            String::from("build.command"),
            WorkspaceMemoryApprovalTarget::Remember { value: String::from(secret) },
            reply,
        );

        assert_eq!(prompt.detail, "operation: remember\nkey: build.command");
        assert_eq!(
            prompt.options,
            vec![
                (String::from("Allow once"), ApprovalChoice::AllowOnce),
                (String::from("Deny"), ApprovalChoice::DenyOnce),
            ]
        );
        let rendered = format!("{prompt:?}");
        assert!(!rendered.contains(secret));
        assert!(!prompt.options.iter().any(|(_, choice)| matches!(
            choice,
            ApprovalChoice::AllowSession
                | ApprovalChoice::AllowAlways
                | ApprovalChoice::AllowAlwaysPrefix(_)
        )));
        assert!(BridgeUiHandler::editor_capabilities().workspace_memory_mutation_approval);
    }

    #[test]
    fn workspace_memory_management_approvals_are_one_time_and_redact_import_values() {
        let secret = "imported-secret-value";
        let export = ee_agent_host::WorkspaceMemoryExportDto {
            schema_version: 1,
            workspace_id: String::from("workspace"),
            redacted: false,
            facts: vec![ee_agent_host::WorkspaceMemoryExportedFact {
                namespace: String::from("default"),
                key: String::from("build.command"),
                value: Some(secret.to_string()),
                kind: String::from("command"),
                authority: String::from("user_asserted"),
                freshness: String::from("current"),
                provenance: ee_agent_host::WorkspaceMemoryExportProvenance {
                    source_kind: String::from("user"),
                    source_id: String::from("import"),
                    revision: None,
                    fingerprint: None,
                    verified_at: None,
                },
                expires_at: None,
                content_hash: String::from("hash"),
            }],
        };
        let operations = [
            (WorkspaceMemoryApprovalOperation::Clear, WorkspaceMemoryApprovalTarget::Clear),
            (
                WorkspaceMemoryApprovalOperation::DisableDelete,
                WorkspaceMemoryApprovalTarget::DisableDelete {
                    config_path: PathBuf::from(".ee.toml"),
                },
            ),
            (
                WorkspaceMemoryApprovalOperation::Export,
                WorkspaceMemoryApprovalTarget::Export { include_values: true },
            ),
            (
                WorkspaceMemoryApprovalOperation::Import,
                WorkspaceMemoryApprovalTarget::Import { export: Box::new(export) },
            ),
        ];

        for (operation, target) in operations {
            let (reply, _receiver) = oneshot::channel();
            let prompt = ApprovalPrompt::workspace_memory_management(
                operation,
                String::from("explicit scope"),
                target,
                reply,
            );
            assert_eq!(
                prompt.options,
                vec![
                    (String::from("Allow once"), ApprovalChoice::AllowOnce),
                    (String::from("Deny"), ApprovalChoice::DenyOnce),
                ]
            );
            assert!(!format!("{prompt:?}").contains(secret));
        }

        for (operation, target, hidden) in [
            (
                WorkspaceMemoryApprovalOperation::Retract,
                WorkspaceMemoryApprovalTarget::RetractKey { key: secret.to_string() },
                secret,
            ),
            (
                WorkspaceMemoryApprovalOperation::Export,
                WorkspaceMemoryApprovalTarget::ExportValue { include_values: true },
                "true",
            ),
        ] {
            let (reply, _receiver) = oneshot::channel();
            let prompt = ApprovalPrompt::workspace_memory_proxy(operation, target, reply);
            assert_eq!(
                prompt.detail,
                format!("operation: {}\npayload: [redacted]", operation.label())
            );
            assert!(!format!("{prompt:?}").contains(hidden));
            assert_eq!(
                prompt.options,
                vec![
                    (String::from("Allow once"), ApprovalChoice::AllowOnce),
                    (String::from("Deny"), ApprovalChoice::DenyOnce),
                ]
            );
        }
    }

    #[test]
    fn approval_options_offer_always_only_when_eligible() {
        // Ineligible prompts never get the always-allow option; the option
        // list stays at four choices.
        let base = approval_options(false);
        assert_eq!(base.len(), 4);
        for (label, _) in &base {
            assert!(!label.contains("Always"), "always option requires eligibility: {label}");
        }
        // Eligible prompts append the always-allow option.
        let always = approval_options(true);
        assert_eq!(always.len(), 5);
        assert_eq!(always.last().unwrap().0, ALWAYS_ALLOW_LABEL);
        assert_eq!(always.last().unwrap().1, ApprovalChoice::AllowAlways);
        assert!(ApprovalChoice::AllowAlways.allows());
        // Always-allow grants are host-local rules, never session decisions.
        assert_eq!(session_decision(ApprovalChoice::AllowAlways), None);
    }
}
