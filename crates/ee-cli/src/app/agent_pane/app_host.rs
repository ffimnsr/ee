//! `impl App`: host worker ensure/start, reconnect, focus management.

use std::path::Path;
use std::sync::Arc;
use std::time::SystemTime;

use ee_agent_host::{AgentManager, AgentManagerConfig, SavedPermissionStore};
use tokio::sync::mpsc as tokio_mpsc;

use super::super::*;

use super::host::AgentHostBridge;
use super::state::{PendingFork, PendingSession};
use super::thread_ui::ThreadUiState;
use crate::acp_permissions::{WorkspaceAcpPermissionStore, import_legacy_agent_permissions};

/// Builds the host permission rules from the merged `[agents.permissions]`
/// layer. A malformed ruleset fails closed to deny-all so it can never
/// silently allow external agent permission requests. Saved `AllowAlways`
/// permits come from the injected workspace-scoped store.
pub(crate) fn host_permission_rules(
    raw: Option<&serde_json::Value>,
    saved: Option<Arc<dyn SavedPermissionStore>>,
) -> Arc<ee_agent_host::PermissionRules> {
    let configured = match raw {
        Some(value) => match ee_agent_host::PermissionRuleset::from_value(value) {
            Ok(rules) => rules,
            Err(error) => {
                eprintln!(
                    "ee: warning: invalid agents.permissions: {error}; denying external agent permission requests until fixed"
                );
                ee_agent_host::PermissionRuleset::deny_all()
            }
        },
        None => ee_agent_host::PermissionRuleset::default(),
    };
    let rules = ee_agent_host::PermissionRules::new(configured);
    let rules = match saved {
        Some(store) => rules.with_store(store),
        None => rules,
    };
    Arc::new(rules)
}

/// Builds the workspace-scoped saved-permit store. Tests inject the
/// host-local state base so they never touch the developer's real permits.
pub(crate) fn acp_permission_store(
    workspace_root: &Path,
    test_state_base: Option<&Path>,
) -> Option<Arc<WorkspaceAcpPermissionStore>> {
    let store = match test_state_base {
        Some(base) => WorkspaceAcpPermissionStore::at(base, workspace_root),
        None => WorkspaceAcpPermissionStore::default_for(workspace_root),
    };
    match store {
        Ok(store) => Some(Arc::new(store)),
        Err(error) => {
            eprintln!("ee: warning: saved ACP permissions unavailable: {error}");
            None
        }
    }
}

/// Imports the legacy global saved-permission file once, as disabled rows.
pub(crate) fn import_legacy_acp_permissions(
    store: &WorkspaceAcpPermissionStore,
    config_dir: Option<&Path>,
) {
    match import_legacy_agent_permissions(store.trust_store(), config_dir, SystemTime::now()) {
        Ok(outcome) => {
            if let Some(notice) = outcome.notice {
                eprintln!("ee: warning: {notice}");
            }
        }
        Err(error) => eprintln!("ee: warning: legacy saved ACP permissions not imported: {error}"),
    }
}
impl App {
    fn acp_permission_store_for_host(&self) -> Option<Arc<WorkspaceAcpPermissionStore>> {
        let workspace_root = self.current_workspace_root();
        #[cfg(test)]
        {
            acp_permission_store(&workspace_root, self.agents.test_trust_store_base.as_deref())
        }
        #[cfg(not(test))]
        {
            acp_permission_store(&workspace_root, None)
        }
    }

    fn build_host_permission_rules(&self) -> Arc<ee_agent_host::PermissionRules> {
        let saved_store = self.acp_permission_store_for_host();
        if let Some(store) = saved_store.as_deref() {
            let config_dir =
                self.agents.test_config_home.clone().or_else(crate::config::xi_core_config_dir);
            import_legacy_acp_permissions(store, config_dir.as_deref());
        }
        host_permission_rules(
            self.config.agents.permissions.as_ref(),
            saved_store.map(|store| store as Arc<dyn SavedPermissionStore>),
        )
    }

    /// Rebuilds the host permission rules after workspace trust, saved ACP
    /// permits, or `[agents.permissions]` change, so revocation takes effect
    /// on live connections without restarting the host.
    pub(crate) fn reload_host_permission_rules(&self) {
        if let Some(host) = &self.agents.host {
            host.manager.set_permission_rules(self.build_host_permission_rules());
            host.manager.set_acp_permission_decider(self.build_acp_permission_decider());
        }
    }

    /// Snapshot of the unified ACP permission policy. The host broker consults
    /// it before any ACP prompt so the preflight and bridge paths share one
    /// evaluator, safeguard order, precedence, and scope.
    fn build_acp_permission_decider(&self) -> Option<Arc<dyn ee_agent_host::AcpPermissionDecider>> {
        let workspace = self.primary_workspace_identity();
        let document = self
            .rules_trust_store()
            .map(|store| store.effective_at(self.trust_clock.now()))
            .unwrap_or_else(|| crate::policy::TrustStoreDocument {
                workspace,
                workspace_enabled: false,
                rules: Vec::new(),
                tool_defaults: Vec::new(),
                category_defaults: Vec::new(),
                global_default: crate::policy::FallbackEffect::Confirm,
            });
        let primary_root = self.current_workspace_root();
        let primary_root = std::fs::canonicalize(&primary_root).unwrap_or(primary_root);
        let workspace_trusted = self.workspace_trusted();
        let inputs = crate::app::agent_bridge::acp_policy::AcpPolicyInputs {
            workspace,
            primary_root,
            workspace_roots: self.canonical_workspace_roots(),
            protected_paths: self.protected_state_paths(),
            home: dirs::home_dir(),
            trusted: workspace_trusted,
            document,
            configured: self.config.agents.permissions.clone().unwrap_or(serde_json::Value::Null),
            session: self.agents.approval_policy.clone(),
            safe_read_enabled: workspace_trusted,
            trusted_write_enabled: workspace_trusted,
            workspace_execute_enabled: self.workspace_terminal_execution_granted(),
            workspace_execute_unrestricted: self.workspace_terminal_unrestricted_granted(),
            mcp_server_trust: self.effective_mcp_server_trust(),
            approval_modes: self.agents.approval_modes.clone(),
        };
        Some(Arc::new(inputs.build()))
    }
    /// Phase 7 shutdown orchestration, called before the app exits:
    /// cancels running turns, resolves pending approvals/elicitations as
    /// cancelled, kills agent-owned terminals, and stops MCP servers and
    /// agent subprocesses.  Every step is internally bounded (host request
    /// timeouts), so a hung agent or MCP server cannot delay exit.
    pub(crate) fn shutdown_agents(&mut self) {
        // Persist local transcript before host teardown clears in-memory threads.
        self.persist_agent_workspace();
        // 1. Cancel running turns (also resolves their pending permissions).
        if let Some(host) = &self.agents.host {
            for thread in &self.agents.threads {
                if thread.host.is_turn_running() {
                    let _ = host.cancel(thread.host.clone());
                }
            }
        }
        // 2. Resolve pending approvals and elicitations as cancelled:
        //    dropping the reply senders makes the host resolve them.
        self.agents.approvals.clear();
        self.agents.write_leases.clear();
        self.agents.mode_selection = None;
        self.agents.approval_mode_confirmation = None;
        self.agents.elicitations.clear();
        self.agents.permissions.clear();
        self.agents.pending_cancels.clear();
        if let Some(pending) = self.agents.pending_external_critic.take() {
            let _ = pending.cancel.send(true);
        }
        // 3. Kill agent-owned terminals.
        self.agents.terminals.kill_all();
        // 4. Stop MCP servers and the proxy listener.
        self.shutdown_mcp();
        // 5. Stop ACP agent subprocesses (worker → manager shutdown).
        if let Some(host) = self.agents.host.take() {
            drop(host);
        }
        self.agents.threads.clear();
        self.agents.archived_threads.clear();
        self.agents.web_context_service = None;
        self.agents.web_context_config_fingerprint = None;
        self.agents.pending_sessions.clear();
        self.agents.workspace_restore = None;
        self.agents.approval_policy = crate::app::agent_bridge::ApprovalPolicy::default();
        self.agents.approval_modes.clear();
        self.agents.agent_permissions.clear();
        self.agents.alignment_stats = crate::app::agent_bridge::AgentAlignmentStats::default();
        self.agents.usage_ledger = crate::policy::UsageLedger::default();
        self.agents.mcp_server_trust.replace(None);
    }

    /// `:agents_threads` — open modal thread picker.
    pub(super) fn open_agents_thread_picker(&mut self) {
        if self.agents.threads.is_empty() {
            self.backend.status_message = Some(String::from("no active agent session"));
            return;
        }
        let items = self
            .agents
            .threads
            .iter()
            .enumerate()
            .map(|(index, thread)| {
                let state = match thread.state {
                    ThreadUiState::Starting => "starting",
                    ThreadUiState::Ready => "ready",
                    ThreadUiState::Queued => "queued",
                    ThreadUiState::Running => "running",
                    ThreadUiState::AwaitingPermission => "awaiting permission",
                    ThreadUiState::AwaitingElicitation => "awaiting elicitation",
                    ThreadUiState::Cancelling => "cancelling",
                    ThreadUiState::PausedRecoverable => "paused (recoverable)",
                    ThreadUiState::Closed => "closed",
                    ThreadUiState::Failed => "failed",
                };
                let unread = if thread.unread > 0 {
                    format!(" · unread:{}", thread.unread)
                } else {
                    String::new()
                };
                crate::picker::PickerItem {
                    label: thread.display_name.clone(),
                    detail: Some(format!(
                        "agent:{} · {state}{unread} · session:{}",
                        thread.agent_id, thread.session_id
                    )),
                    path: None,
                    buf_id: None,
                    line: None,
                    col: None,
                    choice_index: Some(index),
                }
            })
            .collect();
        self.open_picker(crate::picker::PickerState::new_agent_threads(items));
        if let Some(picker) = self.picker.as_mut()
            && let Some(active) = self.agents.active_thread
            && let Some(selected) = picker.filtered.iter().position(|index| *index == active)
        {
            picker.selected = selected;
        }
        self.request_session_list_for_active();
    }

    /// Focuses thread `index`, resetting its unread state.
    pub(crate) fn focus_thread(&mut self, index: usize) {
        self.agents.active_thread = Some(index);
        if let Some(thread) = self.agents.threads.get_mut(index) {
            thread.unread = 0;
            thread.activity = false;
        }
        self.persist_agent_workspace();
        self.enter_agent_focus();
    }

    /// Enters agents focus, remembering the editor mode to return to.
    ///
    /// The mode seen here is usually `CommandLine` (commands run from `:`);
    /// the mode to restore on close is the one held before the pane opened,
    /// captured on first focus and never overwritten.
    pub(crate) fn enter_agent_focus(&mut self) {
        if self.agents_focused() {
            return;
        }
        if self.agents.previous_editor_mode.is_none() {
            let previous = match self.mode {
                Mode::CommandLine => self.command_mode_origin.unwrap_or(Mode::Normal),
                mode => mode,
            };
            if previous != Mode::Agent {
                self.agents.previous_editor_mode = Some(previous);
            }
        }
        self.mode = Mode::Agent;
    }

    pub(super) fn external_rubber_duck_available(&self) -> bool {
        let settings = &self.config.agents.rubber_duck;
        if settings.mode == crate::config::RubberDuckModeSetting::Off {
            return false;
        }
        let Some(agent_id) = settings.external_agent_id.as_deref() else {
            return false;
        };
        self.agents.host.as_ref().is_some_and(|host| host.manager.has_agent(agent_id))
    }

    /// The agent id used for `:agents` / `:agents_new`.
    pub(super) fn default_agent_id(&self) -> Option<String> {
        let host = self.agents.host.as_ref()?;
        host.manager.resolve_default_agent(self.config.agents.default_agent.as_deref())
    }

    /// Trusted canonical roots for the workspace-memory host. Falls back to
    /// the process workdir so a single-workspace editor still has one root.
    pub(crate) fn workspace_memory_trusted_roots(&self) -> Vec<std::path::PathBuf> {
        let mut roots = self.canonical_workspace_roots();
        if roots.is_empty() {
            roots.push(self.current_workspace_root());
        }
        roots
    }

    /// Applies the resolved workspace-memory settings to the live host without
    /// restarting the editor or closing sessions.
    pub(crate) fn apply_workspace_memory_config(&mut self) -> Result<(), String> {
        let Some(host) = self.agents.host.as_ref() else {
            return Ok(());
        };
        let config = self
            .config
            .agents
            .workspace_memory
            .to_host_config(self.workspace_memory_trusted_roots());
        host.manager
            .set_workspace_memory_config(&config)
            .map_err(|error| format!("cannot apply workspace memory configuration: {error}"))
    }

    /// Creates the host bridge on first use (lazy).
    ///
    /// Secret references in agent env values are resolved here, immediately
    /// before `AgentProcessConfig` creation; a server whose references fail
    /// to resolve is skipped and never spawned.
    pub(crate) fn ensure_agents_host(&mut self) {
        if self.agents.host.is_some() {
            return;
        }
        let config = self.resolved_agent_manager_config();
        let (events_tx, events_rx) = tokio_mpsc::unbounded_channel();
        let handler: Arc<dyn ee_agent_host::ClientRequestHandler> =
            Arc::new(crate::app::agent_bridge::BridgeUiHandler::new(
                self.agents.bridge_tx.clone(),
                self.agents.terminals.clone(),
            ));
        let options = ee_agent_host::AgentConnectionOptions {
            max_concurrent_prompts: self.config.agents.max_concurrent_prompts,
            mcp_sandbox: self
                .resolved_agent_process_sandbox()
                .mcp_process_sandbox()
                .map(std::sync::Arc::new),
            ..ee_agent_host::AgentConnectionOptions::default()
        };
        let manager = AgentManager::with_options(config, handler, events_tx, options);
        self.agents.host = Some(AgentHostBridge::new(manager, events_rx));
    }

    /// Resolved agent-process containment for the primary workspace.
    pub(crate) fn resolved_agent_process_sandbox(
        &self,
    ) -> crate::agent_launch::AgentSandboxResolution {
        let primary_root = self.primary_workspace_root();
        crate::agent_launch::AgentSandboxResolution::from_settings(
            primary_root.as_deref(),
            &self.config.agents.sandbox.agent_process,
        )
    }

    /// Applies config edits to the live agent host. Launch/protocol changes
    /// close only the affected connections; unchanged sessions stay live.
    /// Enqueued on the host worker without blocking the UI thread; host commands
    /// are ordered, so the swap completes before any later host request runs.
    pub(crate) fn reload_agents_host_config(&mut self) {
        let config = self.resolved_agent_manager_config();
        let Some(host) = self.agents.host.as_ref() else {
            return;
        };
        let _ = host.request_reconfigure(config);
        if let Err(error) = self.apply_workspace_memory_config() {
            eprintln!("ee: warning: {error}");
        }
    }

    /// Resolves launches, protocols, rules, and memory into the live manager
    /// config. Also refreshes launch failures and redaction seeds.
    fn resolved_agent_manager_config(&mut self) -> AgentManagerConfig {
        let servers = self.config.agents.servers.clone();
        let mut config = AgentManagerConfig {
            permission_rules: self.build_host_permission_rules(),
            acp_permission_decider: self.build_acp_permission_decider(),
            read_only_modes: self.config.agents.read_only_modes.clone(),
            mcp_pool: self.agents.mcp.shared_manager.clone(),
            ..AgentManagerConfig::default()
        };
        // Host-local workspace trust: workspace-layer `secret://` references
        // resolve only for an explicitly trusted workspace (fail closed for
        // undecided, unreadable, or revoked decisions).
        let workspace_ref_policy = self.workspace_secret_ref_policy();
        let workspace_trusted = self.workspace_trusted();
        let agent_sandbox = self.resolved_agent_process_sandbox();
        let launches = {
            let store = self.agents.secret_store();
            let mut launches = crate::agent_launch::resolve_agent_launches(
                &servers,
                &self.config.agents.workspace_servers,
                workspace_trusted,
                store,
                workspace_ref_policy,
                &agent_sandbox,
            );
            crate::agent_launch::apply_approval_classifier_settings(
                &mut launches,
                &servers,
                &self.config.agents.approval,
            );
            crate::agent_launch::apply_provider_runtime_settings(
                &mut launches,
                &servers,
                self.config.agents.worktree_isolation,
                self.config.agents.keep_worktrees,
            );
            crate::agent_launch::apply_rubber_duck_settings(
                &mut launches,
                &servers,
                &self.config.agents.rubber_duck,
            );
            launches
        };
        self.agents.launch_failures.clear();
        for (id, message) in launches.failures {
            eprintln!("ee: warning: agent `{id}` launch aborted: {message}");
            self.agents.launch_failures.insert(id, message);
        }
        self.agents.resolved_secret_values.extend(launches.secret_values);
        config.agents = launches.agents;
        config.protocols =
            servers.iter().map(|(id, server)| (id.clone(), server.protocol.preference())).collect();
        // Always host policy-governed editor MCP for ACP-native agents. The
        // host default is already enabled; keep it explicit for editor
        // sessions. Explicit `[mcp.proxy]` configuration is still required
        // only for the stdio fallback entry.
        config.ee_proxy_enabled = true;
        // Heal known first-run config requirements at launch so upgrades and
        // manually configured installs never hit a missing-config launcher
        // error (setup already bootstraps new installs).
        if let Some(home) = dirs::home_dir() {
            for id in config.agents.keys() {
                if let Ok(crate::agent_bootstrap::FirstRunBootstrap::Created(path)) =
                    crate::agent_bootstrap::bootstrap_first_run_config_for_id(id, &home)
                {
                    let _ = crate::logs::append_editor_log_line(&format!(
                        "bootstrapped first-run config for `{id}`: {}",
                        path.display()
                    ));
                }
            }
        }
        let memory = &self.config.agents.workspace_memory;
        config.workspace_memory = memory.to_host_config(self.workspace_memory_trusted_roots());
        #[cfg(test)]
        for (id, factory) in &self.agents.test_fake_transports {
            config.fake_transports.insert(id.clone(), factory.clone());
        }
        config
    }

    /// Shuts the agents host down and clears cached secret material.
    /// Requests a new session for `agent_id` (async; reply pumped later).
    pub(super) fn start_session(&mut self, agent_id: String) {
        self.start_session_with_fork(agent_id, None);
    }

    pub(super) fn start_session_with_fork(&mut self, agent_id: String, fork: Option<PendingFork>) {
        if self.agents.host.is_none() {
            return;
        }
        let roots = self.agents_workspace_roots();
        // Resolve MCP entries (and redaction values) before borrowing the host.
        let mcp_servers = self.mcp_forward_entries(&agent_id);
        let Some(host) = &self.agents.host else {
            return;
        };
        let ee_proxy_stdio_fallback =
            self.agents.mcp.proxy.as_ref().map(crate::app::agents_mcp::proxy_stdio_fallback_entry);
        let reply =
            host.request_new_session(agent_id.clone(), roots, mcp_servers, ee_proxy_stdio_fallback);
        let key = self.agents.next_lifecycle_key(agent_id, None);
        self.agents.pending_sessions.insert(key, PendingSession { reply, fork });
    }

    /// Reconnects selected session from this workspace's persisted thread list.
    pub(super) fn agents_reconnect(&mut self) {
        let Some(workspace) = self.load_persisted_agent_workspace() else {
            self.agents.error =
                Some(String::from("no persisted agent session for this workspace to reconnect"));
            return;
        };
        let selected_id = self
            .agents
            .active_thread_index()
            .and_then(|index| self.agents.threads.get(index))
            .map(|thread| thread.session_id.as_str())
            .or(workspace.active_session_id.as_deref());
        let Some(record) = selected_id
            .and_then(|session_id| {
                workspace.sessions.iter().find(|record| record.session_id == session_id)
            })
            .or_else(|| workspace.sessions.first())
            .cloned()
        else {
            self.agents.error =
                Some(String::from("no persisted agent session for this workspace to reconnect"));
            return;
        };
        self.request_persisted_agent_reconnect(record);
    }
}
