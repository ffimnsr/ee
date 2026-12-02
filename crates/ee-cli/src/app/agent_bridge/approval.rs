//! Approval schema: kinds, choices, fingerprints, and session-decision mapping.

use std::collections::BTreeSet;
use std::path::PathBuf;

use ee_agent_protocol::CreateTerminalRequest;
use tokio_util::sync::CancellationToken;

use crate::app::agents_mcp::ProxyRoute;

use crate::policy::TrustRule;

// ── Policy constants ────────────────────────────────────────────────────────

/// The always-allow approval option label. Always-allow rules live in the
/// host-local workspace trust store, are workspace-wide (no agent binding),
/// and are offered only while the workspace trust decision is `trusted`.
pub(crate) const ALWAYS_ALLOW_LABEL: &str = "Allow always";

/// First-use native terminal opt-in: persists the simple terminal-execution
/// grant on the workspace trust document, offered only while the workspace
/// trust decision is `trusted` and the session is not read-only.
pub(crate) const WORKSPACE_TERMINAL_EXEC_LABEL: &str =
    "Always: terminal commands in this workspace";
/// One-click trust for a pinned MCP server manifest, offered only on MCP write
/// prompts while the workspace trust decision is `trusted`.
pub(crate) const TRUST_MCP_SERVER_LABEL: &str = "Trust MCP server (pinned tools)";
pub(crate) const TRUST_MCP_SERVER_EXEC_LABEL: &str = "Trust MCP server + terminal (run commands)";

// ── Approval prompt ──────────────────────────────────────────────────────────

/// The operation awaiting an explicit user decision.
#[derive(Debug, Clone)]
pub(crate) enum WriteExpectation {
    Blind,
    MustNotExist,
    ExpectRevision(String),
}

/// How the approved write is answered to the requester.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum WriteReplyKind {
    FsWrite,
    ProxyStructured,
}

/// One prepared text write awaiting approval.
#[derive(Debug)]
pub(crate) struct PreparedWrite {
    pub(crate) path: PathBuf,
    pub(crate) content: String,
    pub(crate) tool_call_id: Option<String>,
    pub(crate) expectation: WriteExpectation,
    pub(crate) reply_kind: WriteReplyKind,
    pub(crate) proxy_edit_count: u32,
}

#[derive(Debug)]
pub(super) struct ProxyWriteSpec {
    pub(super) title: String,
    pub(super) detail: String,
    pub(super) prepared: PreparedWrite,
}

pub(super) enum WebApprovalCall {
    Search { query: String },
    Fetch { url: String },
    BrowserRun { request: ee_mcp::BrowserRunRequest },
}

impl std::fmt::Debug for WebApprovalCall {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let action = match self {
            Self::Search { .. } => "search",
            Self::Fetch { .. } => "fetch",
            Self::BrowserRun { request } => request.action.as_str(),
        };
        formatter.debug_tuple("WebApprovalCall").field(&action).finish()
    }
}

#[derive(Debug, Clone, Copy)]
pub(super) enum WorkspaceMemoryApprovalOperation {
    Remember,
    Replace,
    Verify,
    Forget,
    Retract,
    Clear,
    DisableDelete,
    Export,
    Import,
}

impl WorkspaceMemoryApprovalOperation {
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Remember => "remember",
            Self::Replace => "replace",
            Self::Verify => "verify",
            Self::Forget => "forget",
            Self::Retract => "retract",
            Self::Clear => "clear",
            Self::DisableDelete => "disable --delete",
            Self::Export => "export",
            Self::Import => "import",
        }
    }
}

pub(super) enum WorkspaceMemoryApprovalTarget {
    ApprovalOnly,
    Remember { value: String },
    Replace { value: String },
    Forget,
    Retract,
    RetractKey { key: String },
    Clear,
    DisableDelete { config_path: PathBuf },
    Export { include_values: bool },
    ExportValue { include_values: bool },
    Import { export: Box<ee_agent_host::WorkspaceMemoryExportDto> },
}

impl std::fmt::Debug for WorkspaceMemoryApprovalTarget {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ApprovalOnly => formatter.write_str("ApprovalOnly"),
            Self::Remember { .. } => formatter.write_str("Remember { value: [redacted] }"),
            Self::Replace { .. } => formatter.write_str("Replace { value: [redacted] }"),
            Self::Forget => formatter.write_str("Forget"),
            Self::Retract => formatter.write_str("Retract"),
            Self::RetractKey { .. } => formatter.write_str("RetractKey { key: [redacted] }"),
            Self::Clear => formatter.write_str("Clear"),
            Self::DisableDelete { config_path } => {
                formatter.debug_struct("DisableDelete").field("config_path", config_path).finish()
            }
            Self::Export { .. } => formatter.write_str("Export { include_values: [redacted] }"),
            Self::ExportValue { .. } => {
                formatter.write_str("ExportValue { include_values: [redacted] }")
            }
            Self::Import { .. } => formatter.write_str("Import { export: [redacted] }"),
        }
    }
}

/// Read-only operation deferred until the user approves the external
/// directory (I21). The variant carries the original request so approval
/// resumes exactly that call through the shared read path.
pub(crate) enum DeferredExternalRead {
    /// MCP proxy read-class tool call.
    Proxy {
        call: Box<crate::app::agents_mcp::ProxyToolCall>,
        route: crate::app::agents_mcp::ProxyRoute,
    },
    /// Native `fs/read_text_file` client request.
    Fs(ee_agent_protocol::ReadTextFileRequest),
}

impl std::fmt::Debug for DeferredExternalRead {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Proxy { route, .. } => {
                formatter.debug_tuple("DeferredExternalRead::Proxy").field(route).finish()
            }
            Self::Fs(request) => {
                formatter.debug_tuple("DeferredExternalRead::Fs").field(&request.path).finish()
            }
        }
    }
}

#[derive(Debug)]
pub(super) enum ApprovalKind {
    Write {
        path: PathBuf,
        content: String,
        tool_call_id: Option<String>,
        expectation: WriteExpectation,
        reply_kind: WriteReplyKind,
        proxy_edit_count: u32,
    },
    WriteBatch {
        writes: Vec<PreparedWrite>,
        total_edit_count: u32,
    },
    Filesystem {
        operation: crate::app::agent_filesystem::FilesystemOperation,
    },
    TerminalCreate {
        request: CreateTerminalRequest,
    },
    /// External directory read (I21). Holds the deferred read-only call so the
    /// exact request resumes after approval; the payload is Debug-redacted
    /// because it may carry file paths the prompt must not re-render.
    ExternalRead {
        /// Canonical lexical ancestor directory being approved.
        directory: PathBuf,
        /// Read-only call awaiting approval.
        read: DeferredExternalRead,
    },
    /// External network approval carries only host/route in visible or
    /// persisted session state. Query and URL remain private call payloads.
    WorkspaceMemoryApproval {
        operation: WorkspaceMemoryApprovalOperation,
        key: String,
        target: WorkspaceMemoryApprovalTarget,
    },
    Network {
        route: ProxyRoute,
        /// Canonical host at original tool invocation.
        requested_host: String,
        /// Canonical host about to receive the current request/redirect.
        current_host: String,
        call: WebApprovalCall,
        approved_hosts: BTreeSet<String>,
        cancellation: CancellationToken,
    },
}

/// Session-local tool approval behavior selected from the agents TUI.
///
/// This controls only whether the UI approval dialog is shown. It never
/// bypasses request validation, workspace boundaries, revision checks, or ACP
/// permission and elicitation prompts.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum ToolApprovalMode {
    #[default]
    Default,
    Autopilot,
    Bypass,
}

impl ToolApprovalMode {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::Autopilot => "autopilot",
            Self::Bypass => "bypass",
        }
    }
}

/// One approval decision the user can pick (Phase 2 policy).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ApprovalChoice {
    /// Allow this operation only; identical future operations ask again.
    AllowOnce,
    /// Allow this and every identical operation for the rest of the session.
    AllowSession,
    /// Deny this operation only.
    DenyOnce,
    /// Deny this and every identical operation for the rest of the session.
    DenySession,
    /// Preview and persist the exact operation as a workspace-wide
    /// always-allow rule (no expiry, no use budget, trusted workspace only).
    AllowAlways,
    /// Preview and persist a command argv prefix ending at the selected token
    /// boundary as a workspace-wide always-allow rule.
    AllowAlwaysPrefix(usize),
    /// Preview and persist a pinned host-local trust grant for the invoking MCP
    /// server transport.
    AllowServer,
    /// Preview and persist the explicit terminal-execution opt-in for the
    /// invoking MCP server transport.
    AllowServerExecution,
    /// Persist the simple terminal-execution opt-in on the workspace trust
    /// document, then dispatch the original native request once.
    AllowWorkspaceTerminal,
    /// Preview and persist a narrow host-local deny rule before denying.
    DenyPersistent,
}

impl ApprovalChoice {
    pub(super) fn label(self) -> &'static str {
        match self {
            ApprovalChoice::AllowOnce => "Allow once",
            ApprovalChoice::AllowSession => "Allow session",
            ApprovalChoice::DenyOnce => "Deny",
            ApprovalChoice::DenySession => "Deny session",
            ApprovalChoice::AllowAlways => ALWAYS_ALLOW_LABEL,
            ApprovalChoice::AllowAlwaysPrefix(_) => "Allow always (token prefix)",
            ApprovalChoice::AllowServer => TRUST_MCP_SERVER_LABEL,
            ApprovalChoice::AllowServerExecution => TRUST_MCP_SERVER_EXEC_LABEL,
            ApprovalChoice::AllowWorkspaceTerminal => WORKSPACE_TERMINAL_EXEC_LABEL,
            ApprovalChoice::DenyPersistent => "Deny for this workspace",
        }
    }

    pub(super) fn allows(self) -> bool {
        matches!(
            self,
            ApprovalChoice::AllowOnce
                | ApprovalChoice::AllowSession
                | ApprovalChoice::AllowAlways
                | ApprovalChoice::AllowAlwaysPrefix(_)
                | ApprovalChoice::AllowServer
                | ApprovalChoice::AllowServerExecution
                | ApprovalChoice::AllowWorkspaceTerminal
        )
    }
}

/// Session-scoped approval policy (shared precedence contract, Phase 1
/// foundation).
///
/// `allow_once` / `deny_once` decisions are resolved by the approval UI
/// layer and never recorded; `allow_session` / `deny_session` decisions are
/// remembered per session, keyed by action kind and fingerprint (path for
/// writes, command+args fingerprint for terminals), and invalidated when the
/// session closes.  Always-allow persistence is separate from session state:
/// grants live only in the host-local trust store and are reused by matcher,
/// never recorded as session decisions.
pub(crate) use crate::policy::session::{SessionChoice, SessionPolicy as ApprovalPolicy};

/// Fingerprint for one approval operation: action kind + stable identity.
pub(super) fn approval_fingerprint(kind: &ApprovalKind) -> String {
    match kind {
        ApprovalKind::Write { path, .. } => format!("write:{}", path.display()),
        ApprovalKind::WriteBatch { writes, .. } => format!(
            "write-batch:{}",
            writes
                .iter()
                .map(|write| write.path.display().to_string())
                .collect::<Vec<_>>()
                .join("|")
        ),
        ApprovalKind::Filesystem { operation } => operation.fingerprint(),
        ApprovalKind::WorkspaceMemoryApproval { operation, key, .. } => {
            format!("workspace-memory:{operation:?}:{key}")
        }
        ApprovalKind::ExternalRead { directory, .. } => {
            format!("external-read:{}", directory.display())
        }
        ApprovalKind::TerminalCreate { request } => {
            let command = [request.command.clone()]
                .into_iter()
                .chain(request.args.clone())
                .collect::<Vec<_>>()
                .join("\u{1f}");
            format!("terminal:{command}")
        }
        ApprovalKind::Network { route, current_host, call, .. } => {
            let action = match call {
                WebApprovalCall::Search { .. } => "search",
                WebApprovalCall::Fetch { .. } => "fetch",
                WebApprovalCall::BrowserRun { request } => request.action.as_str(),
            };
            format!("network:{}:{action}:{current_host}", route.transport_identity())
        }
    }
}

/// Session-scoped counterpart of an approval choice; once-only choices are
/// never recorded (shared precedence contract, Phase 1 foundation), and
/// always-allow grants are host-local rules, not session decisions.
pub(super) fn session_decision(choice: ApprovalChoice) -> Option<SessionChoice> {
    match choice {
        ApprovalChoice::AllowOnce
        | ApprovalChoice::DenyOnce
        | ApprovalChoice::AllowAlways
        | ApprovalChoice::AllowAlwaysPrefix(_)
        | ApprovalChoice::AllowServer
        | ApprovalChoice::AllowServerExecution
        | ApprovalChoice::AllowWorkspaceTerminal
        | ApprovalChoice::DenyPersistent => None,
        ApprovalChoice::AllowSession => Some(SessionChoice::Allow),
        ApprovalChoice::DenySession => Some(SessionChoice::Deny),
    }
}

#[derive(Debug, Clone)]
pub(crate) struct DenyScopePreview {
    pub(crate) workspace: String,
    pub(crate) agent: String,
    pub(crate) matcher_fields: Vec<(String, String)>,
    pub(crate) expires: String,
}

#[derive(Debug)]
pub(super) struct PersistentDenyCandidate {
    pub(super) rule: TrustRule,
    pub(super) preview: DenyScopePreview,
}

#[derive(Debug, Clone)]
pub(crate) struct MandatoryConfirmation {
    pub(crate) rule_id: String,
    pub(crate) template_id: Option<String>,
}

#[cfg(test)]
#[cfg(test)]
#[cfg(test)]
use ee_agent_protocol::SessionId;

#[cfg(test)]
#[cfg(test)]
mod tests {
    use super::*;

    // ── Approval policy (Phase 1 foundation) ────────────────────────────────
    // Session state lives in `crate::policy::session`; these tests pin the
    // once/session precedence contract the shared evaluator consumes.

    fn write_kind(path: &str) -> ApprovalKind {
        ApprovalKind::Write {
            path: PathBuf::from(path),
            content: String::new(),
            tool_call_id: None,
            expectation: WriteExpectation::Blind,
            reply_kind: WriteReplyKind::FsWrite,
            proxy_edit_count: 0,
        }
    }

    #[test]
    fn once_choices_are_never_recorded() {
        let policy = ApprovalPolicy::default();
        let fp = approval_fingerprint(&write_kind("/work/a.txt"));
        assert_eq!(session_decision(ApprovalChoice::AllowOnce), None);
        assert_eq!(session_decision(ApprovalChoice::DenyOnce), None);
        assert!(policy.lookup("s1", &fp).is_none(), "once decisions must not persist");
    }

    #[test]
    fn session_choices_map_to_shared_policy_state() {
        assert_eq!(session_decision(ApprovalChoice::AllowSession), Some(SessionChoice::Allow));
        assert_eq!(session_decision(ApprovalChoice::DenySession), Some(SessionChoice::Deny));
    }

    #[test]
    fn policy_session_allow_and_deny_are_scoped_and_invalidated() {
        let mut policy = ApprovalPolicy::default();
        let fp = approval_fingerprint(&write_kind("/work/a.txt"));
        policy.record("s1", &fp, SessionChoice::Allow);
        assert_eq!(policy.lookup("s1", &fp), Some(SessionChoice::Allow));
        // A different session is unaffected.
        assert!(policy.lookup("s2", &fp).is_none());

        policy.record("s1", &fp, SessionChoice::Deny);
        // Deny wins over allow for the same key.
        assert_eq!(policy.lookup("s1", &fp), Some(SessionChoice::Deny));

        policy.invalidate_session("s1");
        assert!(policy.lookup("s1", &fp).is_none(), "policy dies with the session");
    }

    #[test]
    fn policy_deny_wins_over_allow_for_same_fingerprint() {
        let mut policy = ApprovalPolicy::default();
        let fp = approval_fingerprint(&write_kind("/work/a.txt"));
        policy.record("s1", &fp, SessionChoice::Allow);
        policy.record("s1", &fp, SessionChoice::Deny);
        assert_eq!(policy.lookup("s1", &fp), Some(SessionChoice::Deny));
    }

    #[test]
    fn approval_fingerprints_differ_by_kind_and_identity() {
        let write = approval_fingerprint(&write_kind("/work/a.txt"));
        let other = approval_fingerprint(&write_kind("/work/b.txt"));
        assert_ne!(write, other);
        let mut request = CreateTerminalRequest::new(SessionId::new("s1"), "cargo");
        request.args = vec![String::from("test")];
        let terminal = approval_fingerprint(&ApprovalKind::TerminalCreate { request });
        assert_ne!(write, terminal);
    }
}
