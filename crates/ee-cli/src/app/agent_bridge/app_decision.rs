//! `impl App`: approval decision resolution and persistent rules.

use std::path::{Path, PathBuf};

use ee_agent_host::{AgentError, ClientRequestResponse, ClientRequestResult};
use ee_agent_protocol::CreateTerminalRequest;
use tokio::sync::oneshot;

use super::super::*;

use crate::policy::{
    DecisionReason, MAX_WRITE_FILE_BYTES, MAX_WRITE_FILES, MAX_WRITE_TOTAL_BYTES,
    OperationIdentity, PathPrefix, TrustCategory, TrustDecision, TrustStoreError,
    WriteOperationKind, is_protected_relative_path,
};

use super::app_web::WebDispatchRequest;
use super::approval::{
    ApprovalChoice, ApprovalKind, PreparedWrite, WebApprovalCall, WorkspaceMemoryApprovalTarget,
    WriteExpectation, approval_fingerprint, session_decision,
};
use super::prompt::{ApprovalPrompt, PtyApprovalOptions};
use super::write::ActionLogEntry;

struct TrustedTerminalDispatch<'a> {
    request: &'a CreateTerminalRequest,
    session_id: &'a str,
    evidence_session_id: &'a str,
    agent_id: Option<&'a str>,
    rule_id: Option<String>,
    reply: oneshot::Sender<ClientRequestResult>,
    sandboxed: bool,
    pty: Option<&'a PtyApprovalOptions>,
    /// Owning MCP proxy connection scope when the terminal was created
    /// through a connection-scoped proxy; `None` for direct ACP bridge calls.
    proxy_scope: Option<&'a str>,
}

impl App {
    pub(super) fn resolve_policy_deny(
        &mut self,
        mut prompt: ApprovalPrompt,
        decision: &TrustDecision,
    ) {
        let summary = if decision.reason == DecisionReason::BuiltInDeny {
            let rule_id = decision.rule_id.as_deref().unwrap_or("builtin.unknown");
            format!("blocked by non-overridable safeguard {rule_id}")
        } else {
            decision
                .rule_id
                .as_deref()
                .map(|rule_id| format!("blocked by workspace deny rule {rule_id}"))
                .unwrap_or_else(|| format!("operation denied ({})", decision.reason.as_str()))
        };
        let evidence_session_id = self.evidence_session_id_for_prompt(&prompt);
        self.record_denied_write(&evidence_session_id, &prompt.kind);
        self.record_denied_validation(&evidence_session_id, &prompt.kind);
        if let ApprovalKind::Network { current_host, call, .. } = &prompt.kind {
            let action = match call {
                WebApprovalCall::Search { .. } => "search",
                WebApprovalCall::Fetch { .. } => "fetch",
                WebApprovalCall::BrowserRun { request } => request.action.as_str(),
            };
            self.record_web_failure(action, current_host, "denied");
        }
        let error = if decision.reason == DecisionReason::BuiltInDeny {
            AgentError::NonOverridableDenied {
                rule_id: decision.rule_id.clone().unwrap_or_else(|| "builtin.unknown".into()),
                category: self
                    .built_in_safeguard_for_prompt(&prompt)
                    .map(|matched| matched.category.as_str().to_string())
                    .unwrap_or_else(|| "unknown".into()),
            }
        } else {
            AgentError::PermissionDenied { reason: summary.clone() }
        };
        self.release_prompt_write_lease(&mut prompt);
        let _ = prompt.reply.send(Err(error));
        if let Some(thread_index) = prompt.thread_index
            && let Some(thread) = self.agents.threads.get_mut(thread_index)
        {
            thread.push_system(summary.clone());
        }
        self.backend.status_message = Some(summary);
    }

    fn persist_deny_rule(&mut self, prompt: &ApprovalPrompt) -> Result<String, TrustStoreError> {
        let candidate = prompt.deny_candidate.as_ref().ok_or_else(|| {
            TrustStoreError::ValidationFailure(
                "approval has no narrow persistent deny scope".into(),
            )
        })?;
        let rule_id = candidate.rule.id().to_string();
        let store = self.rules_trust_store().ok_or(TrustStoreError::StateDirUnavailable)?;
        store.add_rule(candidate.rule.clone())?;
        self.reload_workspace_trust_store()?;
        self.agents.action_log.push(ActionLogEntry::TrustRuleMutation {
            rule_id: Some(rule_id.clone()),
            action: "create".into(),
            source: "approval-deny".into(),
        });
        Ok(rule_id)
    }

    fn resolve_persistent_deny_choice(&mut self, mut prompt: ApprovalPrompt) {
        let evidence_session_id = self.evidence_session_id_for_prompt(&prompt);
        self.record_denied_write(&evidence_session_id, &prompt.kind);
        self.record_denied_validation(&evidence_session_id, &prompt.kind);
        if let ApprovalKind::Network { current_host, call, .. } = &prompt.kind {
            let action = match call {
                WebApprovalCall::Search { .. } => "search",
                WebApprovalCall::Fetch { .. } => "fetch",
                WebApprovalCall::BrowserRun { request } => request.action.as_str(),
            };
            self.record_web_failure(action, current_host, "denied");
        }
        let (reason, summary) = match self.persist_deny_rule(&prompt) {
            Ok(rule_id) => (
                format!("denied and saved workspace rule {rule_id}"),
                format!("workspace deny rule saved: {rule_id}"),
            ),
            Err(_) => (
                "user denied the operation; workspace deny rule was not saved".to_string(),
                "operation denied; workspace deny rule was not saved".to_string(),
            ),
        };
        self.release_prompt_write_lease(&mut prompt);
        let _ = prompt.reply.send(Err(AgentError::PermissionDenied { reason }));
        if let Some(thread_index) = prompt.thread_index
            && let Some(thread) = self.agents.threads.get_mut(thread_index)
        {
            thread.push_system(summary.clone());
        }
        self.backend.status_message = Some(summary);
    }

    /// Resolves one approval with the chosen policy decision.
    pub(super) fn resolve_approval(&mut self, mut prompt: ApprovalPrompt, choice: ApprovalChoice) {
        // A disconnected proxy client has dropped its receiver. Do not record
        // approval state or dispatch a side effect without a live requester.
        if prompt.reply.is_closed() {
            self.release_prompt_write_lease(&mut prompt);
            return;
        }

        if matches!(choice, ApprovalChoice::AllowServer | ApprovalChoice::AllowServerExecution) {
            self.resolve_server_trust_choice(prompt);
            return;
        }
        if matches!(choice, ApprovalChoice::AllowWorkspaceTerminal) {
            self.resolve_workspace_terminal_choice(prompt);
            return;
        }

        if matches!(prompt.kind, ApprovalKind::WorkspaceMemoryApproval { .. }) {
            let approved = choice == ApprovalChoice::AllowOnce;
            let ApprovalKind::WorkspaceMemoryApproval { key, target, .. } = prompt.kind else {
                unreachable!()
            };
            let result = if !approved {
                match target {
                    WorkspaceMemoryApprovalTarget::ApprovalOnly => {
                        Ok(ClientRequestResponse::WorkspaceMemoryApproval { approved: false })
                    }
                    WorkspaceMemoryApprovalTarget::Remember { .. }
                    | WorkspaceMemoryApprovalTarget::Replace { .. }
                    | WorkspaceMemoryApprovalTarget::Forget
                    | WorkspaceMemoryApprovalTarget::Retract
                    | WorkspaceMemoryApprovalTarget::RetractKey { .. }
                    | WorkspaceMemoryApprovalTarget::Clear
                    | WorkspaceMemoryApprovalTarget::DisableDelete { .. }
                    | WorkspaceMemoryApprovalTarget::Export { .. }
                    | WorkspaceMemoryApprovalTarget::ExportValue { .. }
                    | WorkspaceMemoryApprovalTarget::Import { .. } => {
                        Err(AgentError::PermissionDenied {
                            reason: String::from("user denied workspace memory operation"),
                        })
                    }
                }
            } else {
                match target {
                    WorkspaceMemoryApprovalTarget::ApprovalOnly => {
                        Ok(ClientRequestResponse::WorkspaceMemoryApproval { approved: true })
                    }
                    WorkspaceMemoryApprovalTarget::Remember { value } => self
                        .workspace_memory_remember(&key, &value)
                        .map(ClientRequestResponse::ProxyValue),
                    WorkspaceMemoryApprovalTarget::Replace { value } => self
                        .workspace_memory_replace(&key, &value)
                        .map(ClientRequestResponse::ProxyValue),
                    WorkspaceMemoryApprovalTarget::Forget => {
                        self.workspace_memory_forget(&key).map(ClientRequestResponse::ProxyValue)
                    }
                    WorkspaceMemoryApprovalTarget::Retract => {
                        self.workspace_memory_retract(&key).map(ClientRequestResponse::ProxyValue)
                    }
                    WorkspaceMemoryApprovalTarget::RetractKey { key } => {
                        self.workspace_memory_retract(&key).map(ClientRequestResponse::ProxyValue)
                    }
                    WorkspaceMemoryApprovalTarget::Clear => {
                        self.workspace_memory_clear().map(ClientRequestResponse::ProxyValue)
                    }
                    WorkspaceMemoryApprovalTarget::DisableDelete { config_path } => self
                        .workspace_memory_disable_delete(&config_path)
                        .map(ClientRequestResponse::ProxyValue),
                    WorkspaceMemoryApprovalTarget::Export { include_values } => self
                        .workspace_memory_export(include_values)
                        .map(ClientRequestResponse::ProxyValue),
                    WorkspaceMemoryApprovalTarget::ExportValue { include_values } => self
                        .workspace_memory_export_value(include_values)
                        .map(ClientRequestResponse::ProxyValue),
                    WorkspaceMemoryApprovalTarget::Import { export } => {
                        self.workspace_memory_import(*export).map(ClientRequestResponse::ProxyValue)
                    }
                }
            };
            let _ = prompt.reply.send(result);
            self.backend.status_message = Some(if approved {
                String::from("workspace memory mutation approved once")
            } else {
                String::from("workspace memory mutation denied")
            });
            return;
        }

        if matches!(prompt.kind, ApprovalKind::ExternalRead { .. }) {
            if !choice.allows() {
                let directory = match &prompt.kind {
                    ApprovalKind::ExternalRead { directory, .. } => directory.clone(),
                    _ => unreachable!(),
                };
                self.release_prompt_write_lease(&mut prompt);
                let reason =
                    format!("external directory read denied (I21): {}", directory.display());
                let _ =
                    prompt.reply.send(Err(AgentError::PermissionDenied { reason: reason.clone() }));
                self.backend.status_message = Some(reason);
                return;
            }
            let ApprovalKind::ExternalRead { directory, read } = prompt.kind else {
                unreachable!()
            };
            // `AllowSession` persists the directory for the app session;
            // every other allowing choice covers only this one call.
            let persist = choice == ApprovalChoice::AllowSession;
            self.dispatch_external_read(read, &directory, persist, prompt.reply);
            return;
        }

        if choice == ApprovalChoice::DenyPersistent {
            self.resolve_persistent_deny_choice(prompt);
            return;
        }

        let fingerprint = approval_fingerprint(&prompt.kind);
        if let Some(decision) = session_decision(choice) {
            self.agents.approval_policy.record(&prompt.session_id, &fingerprint, decision);
            // The ACP preflight decider snapshots `SessionPolicy`; rebuild it so
            // an allow/deny for this session reaches agent-owned permission
            // requests too.
            self.reload_host_permission_rules();
        }
        if matches!(choice, ApprovalChoice::AllowAlways | ApprovalChoice::AllowAlwaysPrefix(_)) {
            self.resolve_always_choice(prompt, choice);
            return;
        }
        let allow = choice.allows();
        if !allow {
            let evidence_session_id = self.evidence_session_id_for_prompt(&prompt);
            self.record_denied_write(&evidence_session_id, &prompt.kind);
            self.record_denied_validation(&evidence_session_id, &prompt.kind);
            if let ApprovalKind::Network { current_host, call, .. } = &prompt.kind {
                let action = match call {
                    WebApprovalCall::Search { .. } => "search",
                    WebApprovalCall::Fetch { .. } => "fetch",
                    WebApprovalCall::BrowserRun { request } => request.action.as_str(),
                };
                self.record_web_failure(action, current_host, "denied");
            }
            self.release_prompt_write_lease(&mut prompt);
            let _ = prompt.reply.send(Err(AgentError::PermissionDenied {
                reason: String::from("user denied the operation"),
            }));
            if let Some(thread) = prompt.thread_index
                && let Some(thread) = self.agents.threads.get_mut(thread)
            {
                thread.push_system("approval denied");
            }
            return;
        }
        if let Err(error) = self.validate_prompt_write_lease(&prompt) {
            self.release_prompt_write_lease(&mut prompt);
            let _ = prompt.reply.send(Err(error));
            return;
        }
        let write_lease = prompt.write_lease.take();
        prompt.write_lease_owner = None;
        let evidence_session_id = self.evidence_session_id_for_prompt(&prompt);
        match prompt.kind {
            ApprovalKind::Write {
                path,
                content,
                tool_call_id,
                expectation,
                reply_kind,
                proxy_edit_count,
            } => {
                self.apply_bridge_write(
                    PreparedWrite {
                        path,
                        content,
                        tool_call_id,
                        expectation,
                        reply_kind,
                        proxy_edit_count,
                    },
                    &prompt.session_id,
                    &evidence_session_id,
                    None,
                    prompt.reply,
                );
            }
            ApprovalKind::WriteBatch { writes, total_edit_count } => {
                self.apply_bridge_write_batch(
                    writes,
                    total_edit_count,
                    &prompt.session_id,
                    &evidence_session_id,
                    None,
                    prompt.reply,
                );
            }
            ApprovalKind::TerminalCreate { request } => {
                self.spawn_trusted_terminal(TrustedTerminalDispatch {
                    request: &request,
                    session_id: &prompt.session_id,
                    evidence_session_id: &evidence_session_id,
                    agent_id: prompt.agent_id.as_deref(),
                    rule_id: None,
                    reply: prompt.reply,
                    sandboxed: prompt.auto_sandboxed,
                    pty: prompt.terminal_pty.as_ref(),
                    proxy_scope: prompt.proxy_scope.as_deref(),
                });
            }
            ApprovalKind::Filesystem { operation } => {
                self.apply_proxy_filesystem(operation, prompt.reply);
            }
            ApprovalKind::WorkspaceMemoryApproval { .. } => unreachable!(),
            ApprovalKind::ExternalRead { .. } => unreachable!(),
            ApprovalKind::Network {
                route,
                requested_host,
                current_host,
                call,
                mut approved_hosts,
                cancellation,
            } => {
                approved_hosts.insert(current_host);
                self.dispatch_web_call(WebDispatchRequest {
                    route,
                    network_session_id: prompt.session_id,
                    requested_host,
                    call,
                    approved_hosts,
                    cancellation,
                    reply: prompt.reply,
                });
            }
        }
        if let Some(id) = write_lease {
            self.agents.write_leases.release(id);
        }
    }

    /// Auto-resolves a prompt matched by a persisted host-local rule: the
    /// operation dispatches through the existing pipeline and the successful
    /// dispatch consumes one rule use.
    pub(super) fn resolve_persistent_allow(&mut self, mut prompt: ApprovalPrompt, rule_id: String) {
        let session_id = prompt.session_id.clone();
        let evidence_session_id = self.evidence_session_id_for_prompt(&prompt);
        match &prompt.kind {
            ApprovalKind::TerminalCreate { .. } => {
                if !self.terminal_auto_dispatch_allowed(&prompt) {
                    self.agents.alignment_stats.prompts_queued += 1;
                    self.agents.approvals.push_back(prompt);
                    self.backend.status_message = Some(String::from(
                        "terminal sandbox unavailable; explicit approval required",
                    ));
                    return;
                }
                match prompt.kind {
                    ApprovalKind::TerminalCreate { request } => {
                        self.spawn_trusted_terminal(TrustedTerminalDispatch {
                            request: &request,
                            session_id: &session_id,
                            evidence_session_id: &evidence_session_id,
                            agent_id: prompt.agent_id.as_deref(),
                            rule_id: Some(rule_id),
                            reply: prompt.reply,
                            sandboxed: true,
                            pty: prompt.terminal_pty.as_ref(),
                            proxy_scope: prompt.proxy_scope.as_deref(),
                        });
                    }
                    _ => unreachable!(),
                }
            }
            ApprovalKind::Write { .. } | ApprovalKind::WriteBatch { .. } => {
                self.dispatch_write_prompt(prompt, Some(rule_id));
            }
            ApprovalKind::Network { .. } => match prompt.kind {
                ApprovalKind::Network {
                    route,
                    requested_host,
                    current_host,
                    call,
                    mut approved_hosts,
                    cancellation,
                } => {
                    // Network dispatch completion is asynchronous. Consume before
                    // dispatch so failed/cancelled attempts cannot expand authority.
                    self.agents.usage_ledger.record_use(
                        self.primary_workspace_identity(),
                        &session_id,
                        &rule_id,
                    );
                    approved_hosts.insert(current_host);
                    self.dispatch_web_call(WebDispatchRequest {
                        route,
                        network_session_id: session_id,
                        requested_host,
                        call,
                        approved_hosts,
                        cancellation,
                        reply: prompt.reply,
                    });
                }
                _ => unreachable!(),
            },
            ApprovalKind::WorkspaceMemoryApproval { .. } => unreachable!(),
            ApprovalKind::ExternalRead { .. } => unreachable!(),
            ApprovalKind::Filesystem { .. } => {
                self.release_prompt_write_lease(&mut prompt);
                let _ = prompt.reply.send(Err(AgentError::PermissionDenied {
                    reason: String::from("persistent filesystem approval is not supported"),
                }));
            }
        }
    }

    /// Dispatches an approved write or write batch and consumes the matched
    /// persistent rule use only after the write succeeds.
    pub(super) fn dispatch_write_prompt(
        &mut self,
        mut prompt: ApprovalPrompt,
        rule_id: Option<String>,
    ) {
        if let Err(error) = self.validate_prompt_write_lease(&prompt) {
            self.release_prompt_write_lease(&mut prompt);
            let _ = prompt.reply.send(Err(error));
            return;
        }
        let session_id = prompt.session_id.clone();
        let evidence_session_id = self.evidence_session_id_for_prompt(&prompt);
        let write_lease = prompt.write_lease.take();
        prompt.write_lease_owner = None;
        match prompt.kind {
            ApprovalKind::Write {
                path,
                content,
                tool_call_id,
                expectation,
                reply_kind,
                proxy_edit_count,
            } => self.apply_bridge_write(
                PreparedWrite {
                    path,
                    content,
                    tool_call_id,
                    expectation,
                    reply_kind,
                    proxy_edit_count,
                },
                &session_id,
                &evidence_session_id,
                rule_id.as_deref(),
                prompt.reply,
            ),
            ApprovalKind::WriteBatch { writes, total_edit_count } => {
                self.apply_bridge_write_batch(
                    writes,
                    total_edit_count,
                    &session_id,
                    &evidence_session_id,
                    rule_id.as_deref(),
                    prompt.reply,
                );
            }
            _ => {
                let _ = prompt.reply.send(Err(AgentError::PermissionDenied {
                    reason: String::from("persistent approval not available for this operation"),
                }));
            }
        }
        if let Some(id) = write_lease {
            self.agents.write_leases.release(id);
        }
    }

    // ── Phase 5: native write normalization and always-allow write grants ─────

    /// Canonical path identity shared by workspace validation, write leases,
    /// and policy normalization.
    pub(super) fn canonical_workspace_write_target(&self, path: &Path) -> Option<PathBuf> {
        let candidate = if path.exists() {
            std::fs::canonicalize(path).ok()?
        } else {
            let parent = std::fs::canonicalize(path.parent()?).ok()?;
            parent.join(path.file_name()?)
        };
        self.workspace_relative_segments(&candidate)?;
        Some(candidate)
    }

    /// Canonical in-workspace target eligible for always-allow native-write trust.
    /// Protected and secret-store targets never qualify.
    pub(super) fn canonical_native_write_target(&self, path: &Path) -> Option<PathBuf> {
        let candidate = self.canonical_workspace_write_target(path)?;
        let relative = self.workspace_relative_segments(&candidate)?;
        if is_protected_relative_path(&relative) || self.is_secret_store_path(&candidate) {
            return None;
        }
        Some(candidate)
    }

    /// Canonical root that keys the host-local workspace trust decision.  The
    /// decision is resolved from the active workspace, so the trusted-write
    /// built-in allow must be scoped to that same root; extra workspace roots
    /// stay out of scope.
    pub(crate) fn primary_workspace_root(&self) -> Option<PathBuf> {
        std::fs::canonicalize(self.current_workspace_root()).ok()
    }

    /// Canonical write target inside the primary workspace, outside protected
    /// paths and the secret store: the only shape the trusted-write built-in
    /// allow accepts.
    pub(super) fn canonical_primary_write_target(&self, path: &Path) -> Option<PathBuf> {
        let candidate = self.canonical_native_write_target(path)?;
        let primary = self.primary_workspace_root()?;
        candidate.starts_with(&primary).then_some(candidate)
    }

    /// Whether an MCP-originated prompt may consume a pinned server grant.
    /// Content-bearing writes keep the same application safety maxima and
    /// canonical in-workspace targets as the workspace-trusted built-in write
    /// allow; protected, external, and oversized requests fall back to
    /// per-operation approval.
    pub(super) fn server_trust_prompt_eligible(&self, prompt: &ApprovalPrompt) -> bool {
        if prompt.mcp.is_none() {
            return false;
        }
        match &prompt.kind {
            ApprovalKind::Write { path, content, .. } => {
                self.canonical_primary_write_target(path).is_some()
                    && content.len() as u64 <= MAX_WRITE_FILE_BYTES
            }
            ApprovalKind::WriteBatch { writes, .. } => {
                !writes.is_empty()
                    && writes.len() as u64 <= MAX_WRITE_FILES
                    && writes.iter().all(|write| {
                        self.canonical_primary_write_target(&write.path).is_some()
                            && write.content.len() as u64 <= MAX_WRITE_FILE_BYTES
                    })
                    && writes.iter().map(|write| write.content.len() as u64).sum::<u64>()
                        <= MAX_WRITE_TOTAL_BYTES
            }
            ApprovalKind::TerminalCreate { request } => {
                // Built-in terminal execution authority comes only from the
                // workspace terminal grant. A pinned server grant never
                // covers `ee_terminal_create` or `ee_terminal_open`.
                if prompt
                    .mcp
                    .as_ref()
                    .is_some_and(super::app_terminal_trust::is_builtin_terminal_invocation)
                {
                    return false;
                }
                self.command_invocation_for_request(request).is_ok()
            }
            _ => true,
        }
    }

    /// Whether a pending approval may skip the prompt because the host-local
    /// workspace decision is `trusted`.  Only native writes and non-exact MCP
    /// content writes whose every target canonicalizes inside the primary
    /// workspace qualify; exact-trust MCP invocations, external paths, symlink
    /// escapes, protected paths, and the secret store always stay on the
    /// explicit approval path.  Requests beyond the write safety maxima
    /// (files, per-file bytes, total bytes) also stay explicit: trust is
    /// implicit consent for routine writes, not for unbounded ones.  Read-only
    /// or unclassified agent modes (built-in `ask`/`plan` and
    /// `agents.read_only_modes` ids) also stay explicit.
    pub(super) fn trusted_write_eligible(&self, prompt: &ApprovalPrompt) -> bool {
        if prompt
            .mcp
            .as_ref()
            .is_some_and(|invocation| ee_mcp::classify::exact_trust_eligible(&invocation.tool))
            || !self.workspace_trusted()
            || !self.trusted_mode_allows(&prompt.session_id)
        {
            return false;
        }
        match &prompt.kind {
            ApprovalKind::Write { path, content, .. } => {
                self.canonical_primary_write_target(path).is_some()
                    && content.len() as u64 <= MAX_WRITE_FILE_BYTES
            }
            ApprovalKind::WriteBatch { writes, .. } => {
                !writes.is_empty()
                    && writes.len() as u64 <= MAX_WRITE_FILES
                    && writes.iter().all(|write| {
                        self.canonical_primary_write_target(&write.path).is_some()
                            && write.content.len() as u64 <= MAX_WRITE_FILE_BYTES
                    })
                    && writes.iter().map(|write| write.content.len() as u64).sum::<u64>()
                        <= MAX_WRITE_TOTAL_BYTES
            }
            _ => false,
        }
    }

    /// Whether the prompting session's active agent mode permits implicit
    /// consent for writes or terminal execution. The classification comes from
    /// one shared mode descriptor: built-in `ask`/`plan` are read-only, `write`
    /// is writable, ids listed in `agents.read_only_modes` are read-only, and
    /// any other advertised id is unclassified and fails closed. Prompts that
    /// map to no live thread (proxy-originated app tools) fall back to the
    /// active thread's mode; with no mode information at all the agent backend
    /// still decides, so the trusted paths stay enabled.
    pub(crate) fn trusted_mode_allows(&self, session_id: &str) -> bool {
        let mode = self.prompt_mode_id(session_id);
        crate::mode_vocabulary::classify(mode.as_deref(), &self.config.agents.read_only_modes)
            .permits_trusted_side_effects()
    }

    /// Fail-closed mode gate for consuming a pinned server grant: unlike the
    /// built-in trusted-write allow (where a mode-less agent backend still
    /// decides), a session with no advertised mode is treated as read-only so
    /// grants never dispatch before the mode is known.
    pub(crate) fn session_mode_permits_server_grant(&self, session_id: &str) -> bool {
        let mode = self.prompt_mode_id(session_id);
        crate::mode_vocabulary::classify(mode.as_deref(), &self.config.agents.read_only_modes)
            .permits_server_grant()
    }

    /// Advertised agent mode for the prompting session, falling back to the
    /// active thread when the prompt carries no session id of its own.
    fn prompt_mode_id(&self, session_id: &str) -> Option<String> {
        let resolved = self
            .agents
            .proxy_terminal_owners
            .get(session_id)
            .map_or(session_id, |owner| owner.session_id.as_str());
        let thread = self
            .agents
            .thread_index(resolved)
            .and_then(|index| self.agents.threads.get(index))
            .or_else(|| {
                self.agents.active_thread_index().and_then(|index| self.agents.threads.get(index))
            })?;
        thread.host.current_mode().map(|mode| mode.0.to_string())
    }

    /// Normalized native write operation: canonical in-workspace target,
    /// create/modify category from the file-existence expectation, and the
    /// exact file count and byte deltas of this request.  Ineligible targets
    /// (external, traversal, symlink escape, protected) normalize to `None`
    /// and can never match a persistent rule.
    pub(super) fn native_write_operation(
        &self,
        path: &Path,
        content: &str,
        expectation: &WriteExpectation,
    ) -> Option<(TrustCategory, OperationIdentity)> {
        let candidate = self.canonical_native_write_target(path)?;
        let relative_path = self.workspace_relative_segments(&candidate)?;
        let exists = candidate.is_file();
        let category = match expectation {
            WriteExpectation::MustNotExist => TrustCategory::WriteCreate,
            WriteExpectation::ExpectRevision(_) => TrustCategory::WriteModify,
            WriteExpectation::Blind if exists => TrustCategory::WriteModify,
            WriteExpectation::Blind => TrustCategory::WriteCreate,
        };
        let bytes = content.len() as u64;
        Some((
            category,
            OperationIdentity::Write {
                relative_path,
                file_count: 1,
                total_bytes: Some(bytes),
                max_file_bytes: Some(bytes),
            },
        ))
    }

    /// Normalized native write-batch operation: every target must resolve
    /// canonically in-workspace, share one canonical parent directory, and
    /// agree on create vs modify; otherwise the batch is unknown and can
    /// never match a persistent rule.
    pub(crate) fn native_write_batch_operation(
        &self,
        writes: &[PreparedWrite],
    ) -> Option<(TrustCategory, OperationIdentity)> {
        if writes.is_empty() {
            return None;
        }
        let mut parent_dir: Option<PathBuf> = None;
        let mut relative_dir: Option<String> = None;
        let mut total_bytes = 0u64;
        let mut max_file_bytes = 0u64;
        let mut all_existing = true;
        let mut all_new = true;
        for write in writes {
            let candidate = self.canonical_native_write_target(&write.path)?;
            let dir = candidate.parent()?;
            match &parent_dir {
                None => {
                    parent_dir = Some(dir.to_path_buf());
                    relative_dir = self.workspace_relative_segments(dir);
                }
                Some(known) if known != dir => return None,
                _ => {}
            }
            total_bytes = total_bytes.saturating_add(write.content.len() as u64);
            max_file_bytes = max_file_bytes.max(write.content.len() as u64);
            let exists = candidate.is_file();
            all_existing &= exists;
            all_new &= !exists;
        }
        let category = if all_existing {
            TrustCategory::WriteModify
        } else if all_new {
            TrustCategory::WriteCreate
        } else {
            return None;
        };
        Some((
            category,
            OperationIdentity::Write {
                relative_path: relative_dir?,
                file_count: writes.len() as u64,
                total_bytes: Some(total_bytes),
                max_file_bytes: Some(max_file_bytes),
            },
        ))
    }

    /// Always-allow write rule derivable from one native write
    /// request: canonical directory prefix, exact request sizes, and the
    /// create/modify operation kind — all within the application safety
    /// maxima.  Root-level targets (no directory prefix) and over-maximum
    /// requests are ineligible.
    pub(super) fn native_single_write_rule_shape(
        &self,
        path: &Path,
        content: &str,
        expectation: &WriteExpectation,
    ) -> Option<(WriteOperationKind, PathPrefix, u64, u64, u64)> {
        let (category, identity) = self.native_write_operation(path, content, expectation)?;
        self.write_rule_shape_from(category, identity, path)
    }

    pub(crate) fn native_batch_write_rule_shape(
        &self,
        writes: &[PreparedWrite],
    ) -> Option<(WriteOperationKind, PathPrefix, u64, u64, u64)> {
        let (category, identity) = self.native_write_batch_operation(writes)?;
        self.write_rule_shape_from(category, identity, &writes.first()?.path)
    }

    /// Shared shape derivation: directory prefix from the first target and
    /// request bounds checked against the application safety maxima.
    fn write_rule_shape_from(
        &self,
        category: TrustCategory,
        identity: OperationIdentity,
        first_target: &Path,
    ) -> Option<(WriteOperationKind, PathPrefix, u64, u64, u64)> {
        let OperationIdentity::Write { file_count, total_bytes, max_file_bytes, .. } = identity
        else {
            return None;
        };
        let candidate = self.canonical_native_write_target(first_target)?;
        let dir = self.workspace_relative_segments(candidate.parent()?)?;
        let prefix = PathPrefix::parse(&dir).ok()?;
        let operation = match category {
            TrustCategory::WriteCreate => WriteOperationKind::Create,
            TrustCategory::WriteModify => WriteOperationKind::Modify,
            _ => return None,
        };
        if file_count == 0 || file_count > MAX_WRITE_FILES {
            return None;
        }
        let total = total_bytes?;
        let max_file = max_file_bytes?;
        if total == 0 || total > MAX_WRITE_TOTAL_BYTES || max_file > MAX_WRITE_FILE_BYTES {
            return None;
        }
        Some((operation, prefix, file_count, total, max_file))
    }

    /// Whether one native write is eligible for the always-allow option;
    /// `false` keeps the prompt on the four-choice UI (protected, external,
    /// root-level, and over-maximum requests never get a persistent grant).
    pub(super) fn native_write_always_allowed(
        &self,
        path: &Path,
        content: &str,
        expectation: &WriteExpectation,
    ) -> bool {
        self.native_single_write_rule_shape(path, content, expectation).is_some()
    }

    /// Spawns an approved terminal through the existing pipeline and records
    /// the matched persistent rule use only after a successful spawn.
    fn spawn_trusted_terminal(&mut self, dispatch: TrustedTerminalDispatch<'_>) {
        let TrustedTerminalDispatch {
            request,
            session_id,
            evidence_session_id,
            agent_id,
            rule_id,
            reply,
            sandboxed,
            pty,
            proxy_scope,
        } = dispatch;
        // A request without a cwd runs in the active workspace, matching the
        // safeguard inspection above. Inheriting the process-global cwd is not
        // safe: tests and embedded hosts can change or remove it concurrently.
        let mut request = request.clone();
        if request.cwd.is_none() {
            request.cwd = Some(self.current_workspace_root());
        }
        let validation = if pty.is_none() {
            self.validation_run_for_terminal(evidence_session_id, &request)
        } else {
            None
        };
        let terminal_policy = &self.config.agents.sandbox.terminal;
        let sandbox_mode = terminal_policy.mode;
        let mut sandboxed =
            sandboxed || matches!(sandbox_mode, crate::config::TerminalSandboxMode::All);
        if sandbox_mode != crate::config::TerminalSandboxMode::Off
            && !self.terminal_sandbox_ready(&request)
        {
            match terminal_policy.on_unavailable {
                crate::config::SandboxUnavailable::Deny => {
                    let message = format!(
                        "terminal sandbox unavailable: {}",
                        self.terminal_sandbox_deny_reason_for(&request)
                    );
                    self.backend.status_message = Some(message.clone());
                    let _ = reply.send(Err(AgentError::PermissionDenied { reason: message }));
                    return;
                }
                crate::config::SandboxUnavailable::Warn => {
                    sandboxed = false;
                    self.backend.status_message = Some(String::from(
                        "terminal sandbox unavailable; running unsandboxed (agents.sandbox.terminal.on_unavailable = \"warn\")",
                    ));
                }
                crate::config::SandboxUnavailable::Prompt => {
                    // An explicit approval may run in the persistent shell when
                    // the sandbox is unavailable, but a forced `mode = "all"`
                    // can never run uncontained: reject before spawn instead of
                    // failing after the approval round-trip.
                    if sandbox_mode == crate::config::TerminalSandboxMode::All {
                        let message = format!(
                            "terminal sandbox unavailable; agents.sandbox.terminal.mode = \"all\" cannot run unsandboxed: {}",
                            self.terminal_sandbox_deny_reason_for(&request)
                        );
                        self.backend.status_message = Some(message.clone());
                        let _ = reply.send(Err(AgentError::PermissionDenied { reason: message }));
                        return;
                    }
                }
            }
        }
        let sandbox = if sandboxed && sandbox_mode != crate::config::TerminalSandboxMode::Off {
            match self.terminal_sandbox_spec(&request) {
                Ok(spec) => Some(spec),
                Err(error) => {
                    let message = format!("terminal sandbox unavailable: {error}");
                    self.backend.status_message = Some(message.clone());
                    let _ = reply.send(Err(AgentError::Io(message)));
                    return;
                }
            }
        } else {
            None
        };
        let result = if let Some(pty) = pty {
            let open_request = crate::app::agent_bridge::terminal::TerminalOpenRequest {
                session_id: request.session_id.clone(),
                command: Some(request.command.clone()),
                args: request.args.clone(),
                cwd: request.cwd.clone(),
                env: request
                    .env
                    .iter()
                    .map(|variable| (variable.name.clone(), variable.value.clone()))
                    .collect(),
                cols: pty.cols,
                rows: pty.rows,
                name: pty.name.clone(),
                output_byte_limit: None,
            };
            self.agents
                .terminals
                .open_pty(&open_request, agent_id, sandbox.as_ref())
                .map(|id| ClientRequestResponse::ProxyValue(serde_json::Value::String(id)))
        } else {
            self.agents
                .terminals
                .spawn_with_sandbox(&request, agent_id, sandbox.as_ref())
                .map(ClientRequestResponse::CreateTerminal)
        };
        if let Some(validation) = validation {
            match &result {
                Ok(ClientRequestResponse::CreateTerminal(response)) => {
                    if let Err(error) = self.agents.terminals.register_validation_run(
                        &response.terminal_id,
                        &request.session_id,
                        validation,
                    ) {
                        tracing::warn!(
                            session_id,
                            ?error,
                            "cannot record terminal validation lifecycle"
                        );
                    }
                }
                Err(_) => {
                    self.record_unavailable_validation(evidence_session_id, &request, validation);
                }
                _ => {}
            }
        }
        if result.is_ok()
            && let Some(rule_id) = rule_id
        {
            self.agents.usage_ledger.record_use(
                self.primary_workspace_identity(),
                session_id,
                &rule_id,
            );
        }
        if let Ok(response) = &result {
            let terminal_id = match response {
                ClientRequestResponse::CreateTerminal(response) => {
                    Some(response.terminal_id.0.to_string())
                }
                ClientRequestResponse::ProxyValue(serde_json::Value::String(id)) => {
                    Some(id.clone())
                }
                _ => None,
            };
            if let (Some(scope), Some(terminal_id)) = (proxy_scope, terminal_id) {
                self.record_proxy_terminal_created(scope, &terminal_id);
            }
        }
        let _ = reply.send(result);
    }
}
