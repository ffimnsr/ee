//! `impl App`: workspace terminal execution trust for native ACP v1
//! `terminal/create`.
//!
//! This is a separate explicit opt-in on top of the host-local workspace
//! trust decision. It never applies to MCP-originated terminal tools (those
//! keep their own workspace terminal grant) to ACP v2
//! agent-owned command permissions (the agent runs those itself), or to
//! commands whose validated identity leaves the primary workspace.

use ee_agent_host::AgentError;
use ee_agent_protocol::CreateTerminalRequest;

use super::super::*;
use super::ActionLogEntry;
use crate::policy::TrustStoreError;

use super::approval::{ApprovalChoice, ApprovalKind};
use super::prompt::ApprovalPrompt;
use crate::policy::{
    CommandInvocation, is_bare_executable, is_shell_wrapper, terminal_operand_stays_in_workspace,
};
use crate::workspace_trust::WorkspaceTrustStore;
use ee_sandbox::{SandboxError, SandboxSpec};

/// Environment names that would let the agent change which program a
/// validated command line actually executes. The grant authorizes the visible
/// command, not a loader/path hijack.
const DENIED_ENV_NAMES: &[&str] = &[
    "PATH",
    "BASH_ENV",
    "ENV",
    "NODE_OPTIONS",
    "PYTHONHOME",
    "PYTHONPATH",
    "PYTHONSTARTUP",
    "RUBYOPT",
    "RUSTC_WRAPPER",
    "RUSTFLAGS",
    "CARGO_BUILD_RUSTFLAGS",
];

impl App {
    /// Whether one pending native terminal request may skip its prompt because
    /// the workspace is trusted, carries the explicit terminal execution
    /// grant, the agent mode is not read-only, and the command normalizes to a
    /// simple in-workspace invocation.
    pub(super) fn terminal_execution_trust_eligible(&self, prompt: &ApprovalPrompt) -> bool {
        let ApprovalKind::TerminalCreate { request } = &prompt.kind else {
            return false;
        };
        // One terminal authority: native ACP v1 and the built-in
        // `ee_terminal_create`/`ee_terminal_open` tools share the workspace
        // terminal grant. External MCP servers can never inherit it.
        if prompt.mcp.as_ref().is_some_and(|invocation| !is_builtin_terminal_invocation(invocation))
        {
            return false;
        }
        if !self.workspace_trusted() || !self.workspace_terminal_execution_granted() {
            return false;
        }
        if !self.terminal_auto_gates_allow(&prompt.session_id, prompt) {
            return false;
        }
        if self.workspace_terminal_unrestricted_granted() {
            // Unrestricted grant: any command text, but keep the workspace cwd
            // scope so the grant never turns an explicit outside cwd into
            // prompt-free execution.
            if prompt.terminal_pty.is_some() && !terminal_env_allows_trust(request) {
                return false;
            }
            return self.terminal_cwd_within_primary(request);
        }
        if let Some(pty) = &prompt.terminal_pty {
            if !terminal_env_allows_trust(request) || !self.terminal_cwd_within_primary(request) {
                return false;
            }
            if pty.default_shell {
                // The default interactive shell is direct argv with no shell
                // text; the workspace terminal grant covers it explicitly.
                return true;
            }
        }
        self.terminal_trust_invocation(request).is_some()
    }

    /// Common gates for every auto-dispatched terminal approval: non-read-only
    /// agent mode and a ready sandbox when the sandbox mode is not off.
    pub(super) fn terminal_auto_gates_allow(
        &self,
        session_id: &str,
        prompt: &ApprovalPrompt,
    ) -> bool {
        self.trusted_mode_allows(session_id) && self.terminal_auto_dispatch_allowed(prompt)
    }

    /// Common gates for unrestricted terminal grants (workspace `--unrestricted` and
    /// MCP unrestricted execute pins): auto gates plus a workspace-contained
    /// cwd, because these paths skip command-shape validation.
    pub(super) fn unrestricted_terminal_gates_allow(
        &self,
        session_id: &str,
        prompt: &ApprovalPrompt,
    ) -> bool {
        let ApprovalKind::TerminalCreate { request } = &prompt.kind else {
            return false;
        };
        self.terminal_auto_gates_allow(session_id, prompt)
            && self.terminal_cwd_within_primary(request)
    }

    /// Whether a terminal request's cwd stays inside the primary workspace.
    /// Used by unrestricted grants that skip command-shape validation.
    pub(super) fn terminal_cwd_within_primary(&self, request: &CreateTerminalRequest) -> bool {
        let Some(primary) = self.primary_workspace_root() else {
            return false;
        };
        let default_cwd = self.current_workspace_root();
        let raw_cwd = request.cwd.as_deref().unwrap_or(&default_cwd);
        let Ok(canonical_cwd) =
            crate::policy::resolve_command_cwd(raw_cwd, &self.canonical_workspace_roots())
        else {
            return false;
        };
        canonical_cwd.starts_with(&primary)
    }

    /// Builds the sandbox spec for one native terminal request.
    pub(crate) fn terminal_sandbox_spec(
        &self,
        request: &CreateTerminalRequest,
    ) -> Result<SandboxSpec, SandboxError> {
        let policy = &self.config.agents.sandbox.terminal;
        let workspace = self.primary_workspace_root().ok_or_else(|| {
            SandboxError::Invalid(String::from("primary workspace root is unavailable"))
        })?;
        let cwd = request.cwd.clone().unwrap_or_else(|| self.current_workspace_root());
        let mut spec = SandboxSpec::new(&workspace, &cwd)?
            .with_network(policy.network)
            .with_read(policy.read)
            .with_limits(policy.limits);
        for path in &policy.write_paths {
            spec = spec.with_write_path(path)?;
        }
        Ok(spec)
    }

    /// Validated invocation eligible for the terminal execution grant: simple
    /// command text, no shell wrapper or assignment, a bare PATH-resolved
    /// executable, a canonical cwd inside the primary workspace root, no
    /// execution-affecting environment overrides, and path-like argv operands
    /// that resolve inside the primary workspace root. Ambiguous or external
    /// paths fall back to approval.
    pub(crate) fn terminal_trust_invocation(
        &self,
        request: &CreateTerminalRequest,
    ) -> Option<CommandInvocation> {
        let invocation = self
            .command_invocation_for_request(request)
            .ok()
            .or_else(|| self.cd_prefixed_trust_invocation(request))?;
        let primary = self.primary_workspace_root()?;
        if !invocation.canonical_cwd.starts_with(&primary) {
            return None;
        }
        if !is_bare_executable(&invocation.executable) {
            return None;
        }
        if !terminal_env_allows_trust(request) {
            return None;
        }
        if invocation.argv.iter().any(|token| is_shell_wrapper(token)) {
            return None;
        }
        if !invocation.argv.iter().all(|token| {
            terminal_operand_stays_in_workspace(token, &invocation.canonical_cwd, &primary)
        }) {
            return None;
        }
        Some(invocation)
    }

    /// Accepts the common `cd <workspace-dir> && <simple command>` shape the
    /// agent uses to pick a subdirectory. The prefix is normalized only for
    /// eligibility: the host still executes the original command line, and the
    /// remainder must pass the same strict simple-command parser. A leading
    /// `cd` may not leave the primary workspace.
    fn cd_prefixed_trust_invocation(
        &self,
        request: &CreateTerminalRequest,
    ) -> Option<CommandInvocation> {
        if !request.args.is_empty() {
            return None;
        }
        let command = request.command.trim();
        let after_cd = command.strip_prefix("cd ")?.trim_start();
        let (directory, rest) = after_cd.split_once(" && ")?;
        let directory = std::path::Path::new(directory.trim());
        if !directory.is_absolute() {
            return None;
        }
        let canonical = std::fs::canonicalize(directory).ok()?;
        if !canonical.is_dir() {
            return None;
        }
        let primary = self.primary_workspace_root()?;
        if !canonical.starts_with(&primary) {
            return None;
        }
        let (executable, argv) = crate::policy::parse_terminal_command(rest.trim(), &[]).ok()?;
        Some(CommandInvocation {
            workspace: crate::policy::WorkspaceIdentity::from_canonical_root_bytes(
                primary.as_os_str().as_encoded_bytes(),
            ),
            executable,
            argv,
            canonical_cwd: canonical,
        })
    }

    fn sandbox_backend_available(&self) -> bool {
        #[cfg(test)]
        if let Some(available) = self.agents.test_sandbox_available {
            return available;
        }
        ee_sandbox::cached_probe().available
    }

    /// Actionable reason for the `on_unavailable = "deny"` fail-closed path.
    /// Names whether the backend is missing or this command cannot be
    /// contained, instead of reporting both as "unavailable".
    pub(super) fn terminal_sandbox_deny_reason(&self, prompt: &ApprovalPrompt) -> String {
        let ApprovalKind::TerminalCreate { request } = &prompt.kind else {
            return String::from("terminal sandbox unavailable");
        };
        self.terminal_sandbox_deny_reason_for(request)
    }

    /// Actionable fail-closed reason for one concrete terminal request.
    pub(super) fn terminal_sandbox_deny_reason_for(
        &self,
        request: &CreateTerminalRequest,
    ) -> String {
        if !self.sandbox_backend_available() {
            return format!(
                "terminal sandbox unavailable: {}",
                ee_sandbox::cached_probe().summary()
            );
        }
        match self.terminal_sandbox_spec(request) {
            Ok(_) => String::from("terminal sandbox unavailable"),
            Err(error) => format!("terminal sandbox cannot contain this command: {error}"),
        }
    }

    /// One gate for every auto-resolved terminal path. Returns false when the
    /// configured sandbox is required but its backend/spec is unavailable, so
    /// the caller must fall through to the explicit approval prompt. `mode =
    /// off` explicitly permits unsandboxed auto-dispatch, `on_unavailable =
    /// "warn"` permits an explicitly-warned unsandboxed run, and
    /// non-terminal prompts have no sandbox requirement.
    pub(super) fn terminal_auto_dispatch_allowed(&self, prompt: &ApprovalPrompt) -> bool {
        let ApprovalKind::TerminalCreate { request } = &prompt.kind else {
            return true;
        };
        terminal_sandbox_dispatch_allowed(
            self.config.agents.sandbox.terminal.mode,
            self.config.agents.sandbox.terminal.on_unavailable,
            self.sandbox_backend_available(),
            self.terminal_sandbox_spec(request).is_ok(),
        )
    }

    /// Whether the sandbox backend and spec are ready for one terminal.
    pub(super) fn terminal_sandbox_ready(&self, request: &CreateTerminalRequest) -> bool {
        self.sandbox_backend_available() && self.terminal_sandbox_spec(request).is_ok()
    }

    /// Whether one auto-dispatched terminal prompt runs in the OS sandbox.
    /// Manual explicit approvals stay on the persistent-shell path unless
    /// `mode = "all"`; every prompt-free path must set this from the same
    /// decision so a terminal can never auto-run unsandboxed while the
    /// configured sandbox is available.
    pub(super) fn terminal_auto_sandboxed(&self, prompt: &ApprovalPrompt) -> bool {
        let ApprovalKind::TerminalCreate { request } = &prompt.kind else {
            return false;
        };
        self.config.agents.sandbox.terminal.mode != crate::config::TerminalSandboxMode::Off
            && self.terminal_sandbox_ready(request)
    }

    /// Host-local terminal execution opt-in for the primary workspace. Any
    /// missing, malformed, or untrusted decision fails closed.
    /// Persists the simple terminal-execution opt-in chosen from the
    /// first-use approval option onto the workspace trust document.
    pub(super) fn persist_workspace_terminal_execution(&mut self) -> Result<(), TrustStoreError> {
        let store =
            self.workspace_terminal_trust_store().ok_or(TrustStoreError::StateDirUnavailable)?;
        store.set_terminal_execution(true)?;
        self.reload_workspace_trust_store()?;
        self.agents.action_log.push(ActionLogEntry::TrustRuleMutation {
            rule_id: None,
            action: "workspace-terminal-grant".into(),
            source: "approval-workspace-terminal".into(),
        });
        Ok(())
    }

    /// Resolves the first-use workspace terminal opt-in: persist the grant on
    /// the workspace trust document, then dispatch the original request once.
    pub(super) fn resolve_workspace_terminal_choice(&mut self, mut prompt: ApprovalPrompt) {
        if let Err(error) = self.persist_workspace_terminal_execution() {
            self.release_prompt_write_lease(&mut prompt);
            let _ = prompt.reply.send(Err(AgentError::PermissionDenied {
                reason: format!("workspace terminal trust unavailable: {error}"),
            }));
            if let Some(thread) = prompt.thread_index
                && let Some(thread) = self.agents.threads.get_mut(thread)
            {
                thread.push_system("approval denied");
            }
            return;
        }
        self.backend.status_message = Some(String::from("workspace terminal execution granted"));
        prompt.auto_sandboxed = self.terminal_auto_sandboxed(&prompt);
        self.resolve_approval(prompt, ApprovalChoice::AllowOnce);
    }

    pub(crate) fn workspace_terminal_execution_granted(&self) -> bool {
        self.cached_workspace_trust().is_some_and(|entry| entry.terminal_execution)
    }

    /// Whether the terminal grant covers unrestricted command text.
    pub(crate) fn workspace_terminal_unrestricted_granted(&self) -> bool {
        self.cached_workspace_trust().is_some_and(|entry| entry.terminal_unrestricted)
    }

    pub(crate) fn workspace_terminal_trust_store(&self) -> Option<WorkspaceTrustStore> {
        let root = self.current_workspace_root();
        #[cfg(test)]
        if let Some(base) = self.agents.test_trust_store_base.as_deref() {
            return WorkspaceTrustStore::at(base, &root).ok();
        }
        WorkspaceTrustStore::default_for(&root).ok()
    }
}

fn terminal_sandbox_dispatch_allowed(
    mode: crate::config::TerminalSandboxMode,
    on_unavailable: crate::config::SandboxUnavailable,
    backend_available: bool,
    spec_ok: bool,
) -> bool {
    match mode {
        crate::config::TerminalSandboxMode::Off => true,
        _ if backend_available && spec_ok => true,
        _ => on_unavailable == crate::config::SandboxUnavailable::Warn,
    }
}

/// Whether an MCP invocation is the application-owned terminal tool. Only
/// this tool may consume the workspace terminal grant; every other MCP
/// execute tool keeps its own pinned server grant.
pub(super) fn is_builtin_terminal_invocation(invocation: &crate::policy::McpInvocation) -> bool {
    invocation.server == "ee"
        && matches!(invocation.tool.as_str(), "ee_terminal_create" | "ee_terminal_open")
        && invocation.category == crate::policy::TrustCategory::Execute
}

fn terminal_env_allows_trust(request: &CreateTerminalRequest) -> bool {
    request.env.iter().all(|variable| {
        if !super::terminal::validate_env_name(&variable.name)
            || super::terminal::is_reserved_env_name(&variable.name)
        {
            return false;
        }
        let upper = variable.name.to_ascii_uppercase();
        !DENIED_ENV_NAMES.contains(&upper.as_str())
            && !upper.starts_with("LD_")
            && !upper.starts_with("DYLD_")
    })
}

#[cfg(test)]
mod tests {
    use super::{is_builtin_terminal_invocation, terminal_sandbox_dispatch_allowed};
    use crate::config::{SandboxUnavailable, TerminalSandboxMode};
    use crate::policy::{McpInvocation, TransportKind, TrustCategory, WorkspaceIdentity};

    fn invocation(server: &str, tool: &str, category: TrustCategory) -> McpInvocation {
        McpInvocation {
            workspace: WorkspaceIdentity::from_canonical_root_bytes(b"/workspace"),
            agent: None,
            transport: TransportKind::McpStdio,
            transport_identity: String::from("stdio:test"),
            server: server.to_string(),
            tool: tool.to_string(),
            tool_schema_version: 1,
            category,
            arguments_json: String::from("{}"),
        }
    }

    #[test]
    fn builtin_terminal_invocation_accepts_only_ee_create_and_open_execute() {
        for tool in ["ee_terminal_create", "ee_terminal_open"] {
            assert!(
                is_builtin_terminal_invocation(&invocation("ee", tool, TrustCategory::Execute)),
                "{tool}"
            );
            assert!(
                !is_builtin_terminal_invocation(&invocation("other", tool, TrustCategory::Execute)),
                "{tool} from an external server"
            );
            assert!(
                !is_builtin_terminal_invocation(&invocation("ee", tool, TrustCategory::Read)),
                "{tool} outside execute authority"
            );
        }
        for tool in
            ["ee_terminal_list", "ee_terminal_input", "ee_terminal_resize", "ee_write_text_file"]
        {
            assert!(
                !is_builtin_terminal_invocation(&invocation("ee", tool, TrustCategory::Execute)),
                "{tool}"
            );
        }
    }

    #[test]
    fn sandbox_dispatch_gate_matrix() {
        for mode in [TerminalSandboxMode::Granted, TerminalSandboxMode::All] {
            assert!(terminal_sandbox_dispatch_allowed(
                mode,
                SandboxUnavailable::Prompt,
                true,
                true
            ));
            assert!(!terminal_sandbox_dispatch_allowed(
                mode,
                SandboxUnavailable::Prompt,
                false,
                true
            ));
            assert!(!terminal_sandbox_dispatch_allowed(
                mode,
                SandboxUnavailable::Deny,
                true,
                false
            ));
            assert!(!terminal_sandbox_dispatch_allowed(
                mode,
                SandboxUnavailable::Deny,
                false,
                false
            ));
            assert!(
                terminal_sandbox_dispatch_allowed(mode, SandboxUnavailable::Warn, false, false),
                "warn runs explicitly unsandboxed instead of blocking"
            );
        }
        assert!(terminal_sandbox_dispatch_allowed(
            TerminalSandboxMode::Off,
            SandboxUnavailable::Deny,
            false,
            false
        ));
    }
}
