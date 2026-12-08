//! Zero-config agent onboarding for the in-TUI setup picker.
//!
//! A fresh install with no `[agents.servers.<id>]` opens a picker of detected
//! executables plus an ACP registry browser. Selecting a row writes the user
//! config layer under the agent's real id, reloads the live config, offers the
//! workspace trust decision inline, and starts the session. Registry downloads
//! and manifest reads run on a worker thread so the UI never blocks.

use std::sync::mpsc;
use std::thread;

use crossterm::event::{KeyCode, KeyEvent};

use super::super::*;
use super::state::WorkspaceTrustResume;
use crate::agent_discovery::{DiscoveredAgent, DiscoveredKind};
use crate::agent_setup::PreparedTuiAgent;

/// Caps for the two picker pages.
const MAX_SETUP_ROWS: usize = 24;
const MAX_REGISTRY_ROWS: usize = 100;
const MAX_DETAIL_CHARS: usize = 96;

/// Row tags. Local candidates use their plain index, so every tag lives in
/// the high bits and cannot collide with a row index.
pub(super) const AGENT_SETUP_BROWSE_TAG: usize = 1 << (usize::BITS - 1);
pub(super) const AGENT_SETUP_REGISTRY_TAG: usize = 1 << (usize::BITS - 2);
pub(super) const AGENT_SETUP_BACK_TAG: usize = 1 << (usize::BITS - 3);

impl App {
    /// `:agents` / Ctrl-K with no configured servers: offer detected agents and
    /// the registry instead of an error that tells the user to edit a file.
    pub(super) fn open_agent_setup_picker(&mut self) {
        let candidates = self.detected_setup_candidates();
        if candidates.is_empty() {
            let mut message = String::from(
                "no local agent detected; browse the ACP registry or run `ee agent setup`",
            );
            if let Some(hint) = crate::agent_discovery::bare_cli_adapter_hints().first() {
                message.push_str("; ");
                message.push_str(hint);
            }
            self.backend.status_message = Some(message);
        }
        self.agents.setup_candidates = candidates;
        self.show_detected_agent_picker();
    }

    fn detected_setup_candidates(&self) -> Vec<DiscoveredAgent> {
        #[cfg(test)]
        if let Some(candidates) = &self.agents.test_discovered_agents {
            return candidates.iter().take(MAX_SETUP_ROWS).cloned().collect();
        }
        crate::agent_discovery::discover_local_agents().into_iter().take(MAX_SETUP_ROWS).collect()
    }

    fn show_detected_agent_picker(&mut self) {
        let mut items = self
            .agents
            .setup_candidates
            .iter()
            .enumerate()
            .map(|(index, candidate)| crate::picker::PickerItem {
                label: candidate.display_name.clone(),
                detail: Some(format!(
                    "detected {} · {}",
                    match candidate.kind {
                        DiscoveredKind::EeAgent => "provider",
                        DiscoveredKind::KnownAcpCli => "ACP CLI",
                    },
                    candidate.command.display()
                )),
                path: None,
                buf_id: None,
                line: None,
                col: None,
                choice_index: Some(index),
            })
            .collect::<Vec<_>>();
        items.push(crate::picker::PickerItem {
            label: String::from("Browse ACP registry…"),
            detail: Some(String::from("online · install any registered ACP agent")),
            path: None,
            buf_id: None,
            line: None,
            col: None,
            choice_index: Some(AGENT_SETUP_BROWSE_TAG),
        });
        self.open_picker(crate::picker::PickerState::new_agent_setup(items));
        self.backend.status_message =
            Some(String::from("select a detected agent, or browse the ACP registry for more"));
    }

    /// Confirms one row from the detected-agent page.
    pub(crate) fn confirm_agent_setup_row(&mut self, choice: usize) {
        if choice == AGENT_SETUP_BROWSE_TAG {
            self.request_agent_registry();
            return;
        }
        if choice & AGENT_SETUP_REGISTRY_TAG != 0 {
            self.install_registry_agent(choice & !AGENT_SETUP_REGISTRY_TAG);
            return;
        }
        if choice == AGENT_SETUP_BACK_TAG {
            self.show_detected_agent_picker();
            return;
        }
        self.install_detected_agent(choice);
    }

    fn install_detected_agent(&mut self, index: usize) {
        let Some(candidate) = self.agents.setup_candidates.get(index).cloned() else {
            return;
        };
        // Known CLIs need no manifest round trip; provider binaries are queried
        // on a worker thread because the bounded manifest command is process
        // I/O the UI loop must not block on.
        if candidate.kind == DiscoveredKind::KnownAcpCli
            && let Ok(prepared) = crate::agent_setup::prepare_discovered_agent(&candidate)
        {
            self.finish_agent_setup(prepared);
            return;
        }
        let (tx, rx) = mpsc::channel();
        let file_name = candidate.file_name.clone();
        thread::spawn(move || {
            let _ = tx.send(crate::agent_setup::prepare_discovered_agent(&candidate));
        });
        self.agents.setup_install_pending = Some(rx);
        self.backend.status_message = Some(format!("reading setup manifest from {file_name}…"));
    }

    fn request_agent_registry(&mut self) {
        if self.agents.setup_registry_pending.is_some() {
            self.backend.status_message = Some(String::from("ACP registry is already loading"));
            return;
        }
        let (tx, rx) = mpsc::channel();
        thread::spawn(move || {
            let _ = tx.send(crate::agent_registry::fetch_agents());
        });
        self.agents.setup_registry_pending = Some(rx);
        self.backend.status_message = Some(String::from("fetching the ACP registry…"));
    }

    fn show_registry_picker(&mut self) {
        let mut items = vec![crate::picker::PickerItem {
            label: String::from("← Back to detected agents"),
            detail: Some(String::from("local executables")),
            path: None,
            buf_id: None,
            line: None,
            col: None,
            choice_index: Some(AGENT_SETUP_BACK_TAG),
        }];
        items.extend(self.agents.setup_registry_candidates.iter().enumerate().map(
            |(index, agent)| crate::picker::PickerItem {
                label: format!("{} {}", agent.name, agent.version),
                detail: Some(short_detail(&agent.description)),
                path: None,
                buf_id: None,
                line: None,
                col: None,
                choice_index: Some(AGENT_SETUP_REGISTRY_TAG | index),
            },
        ));
        self.open_picker(crate::picker::PickerState::new_agent_setup(items));
        self.backend.status_message = Some(String::from(
            "select an ACP registry agent; first use may download a pinned package",
        ));
    }

    fn install_registry_agent(&mut self, index: usize) {
        let Some(agent) = self.agents.setup_registry_candidates.get(index).cloned() else {
            return;
        };
        if self.agents.setup_install_pending.is_some() {
            self.backend.status_message =
                Some(String::from("another agent is still being prepared"));
            return;
        }
        let display = agent.name.clone();
        let (tx, rx) = mpsc::channel();
        thread::spawn(move || {
            let prepared = agent.prepare().map(|prepared| PreparedTuiAgent {
                id: agent.id.clone(),
                display_name: prepared.display_name,
                command: prepared.command,
                args: prepared.args,
                env: prepared.env,
            });
            let _ = tx.send(prepared);
        });
        self.agents.setup_install_pending = Some(rx);
        self.backend.status_message =
            Some(format!("preparing {display}; first use may download a pinned package…"));
    }

    /// Drains setup worker replies. Called before the host-early-return in
    /// `pump_agents` so onboarding works before any agent host exists.
    pub(super) fn pump_agent_setup(&mut self) {
        let registry = self.agents.setup_registry_pending.as_ref().map(mpsc::Receiver::try_recv);
        match registry {
            None | Some(Err(mpsc::TryRecvError::Empty)) => {}
            Some(Err(mpsc::TryRecvError::Disconnected)) => {
                self.agents.setup_registry_pending = None;
                self.backend.status_message = Some(String::from("ACP registry fetch stopped"));
            }
            Some(Ok(Err(error))) => {
                self.agents.setup_registry_pending = None;
                self.backend.status_message = Some(format!("cannot load ACP registry: {error}"));
            }
            Some(Ok(Ok(mut agents))) => {
                self.agents.setup_registry_pending = None;
                agents.truncate(MAX_REGISTRY_ROWS);
                self.agents.setup_registry_candidates = agents;
                self.show_registry_picker();
            }
        }

        let install = self.agents.setup_install_pending.as_ref().map(mpsc::Receiver::try_recv);
        match install {
            None | Some(Err(mpsc::TryRecvError::Empty)) => {}
            Some(Err(mpsc::TryRecvError::Disconnected)) => {
                self.agents.setup_install_pending = None;
                self.backend.status_message = Some(String::from("agent setup worker stopped"));
            }
            Some(Ok(Err(error))) => {
                self.agents.setup_install_pending = None;
                self.backend.status_message = Some(format!("agent setup failed: {error}"));
            }
            Some(Ok(Ok(prepared))) => {
                self.agents.setup_install_pending = None;
                self.finish_agent_setup(prepared);
            }
        }
    }

    /// Writes the user config entry, reloads the merged config, offers the
    /// workspace decision inline, and starts the session immediately.
    fn finish_agent_setup(&mut self, prepared: PreparedTuiAgent) {
        let id = unique_server_id(&prepared.id, self.config.agents.servers.keys().cloned());
        #[cfg(test)]
        let test_write = self.agents.test_setup_config_write.take();
        #[cfg(not(test))]
        let test_write: Option<Result<std::path::PathBuf, String>> = None;
        let write = match test_write {
            Some(result) => result,
            None => crate::config::configure_global_agent_server(
                &id,
                &prepared.command,
                &prepared.args,
                &prepared.env,
                true,
                None,
            ),
        };
        if let Err(error) = write {
            self.backend.status_message = Some(format!("cannot write agent config: {error}"));
            return;
        }
        #[cfg(test)]
        let injected = self.agents.test_setup_server.take();
        #[cfg(not(test))]
        let injected: Option<crate::config::AgentServerSettings> = None;
        if let Some(server) = injected {
            self.config.agents.servers.insert(id.clone(), server);
            self.config.agents.default_agent = Some(id.clone());
        } else if let Err(error) = self.reload_runtime_config() {
            self.backend.status_message =
                Some(format!("configured `{id}` but reloading config failed: {error}"));
            return;
        }
        let configured = self.config.agents.servers.contains_key(&id);
        self.agents.setup_candidates.clear();
        self.agents.setup_registry_candidates.clear();
        if !configured {
            self.backend.status_message = Some(format!(
                "wrote `{id}` but the merged config did not load it; check the user config file"
            ));
            return;
        }
        // Onboarding normally runs with zero configured servers, so rebuilding
        // the host from the freshly written config is safe and removes the
        // reconfigure/session-request ordering race. If a stale persisted
        // restore or session is present, apply the config through the ordered
        // reconfigure path instead of dropping live handles.
        if self.agents.threads.is_empty()
            && self.agents.pending_sessions.is_empty()
            && self.agents.workspace_restore.is_none()
        {
            self.agents.host = None;
        } else {
            self.reload_agents_host_config();
        }
        let trust_hint = self.offer_setup_workspace_trust(&id);
        self.start_selected_agent_session(id.clone());
        self.backend.status_message = Some(match trust_hint {
            Some(hint) => format!("configured `{id}`; {hint}"),
            None => format!("configured `{id}` and started a session"),
        });
    }

    /// Sets the one-key trust prompt when the workspace has no decision yet.
    fn offer_setup_workspace_trust(&mut self, agent_id: &str) -> Option<String> {
        let decision =
            self.workspace_terminal_trust_store().and_then(|store| store.decision().ok()).flatten();
        if decision.is_some() {
            self.agents.setup_trust_pending = None;
            return None;
        }
        self.agents.setup_trust_pending = Some(agent_id.to_owned());
        self.agents.startup_trust_notice = Some(String::from(
            "Workspace trust is undecided. Press `y` to trust this workspace now, `n` to keep it untrusted, or `s` to trust only this session. Trusting carries safe-read profiles and the built-in ee MCP manifest; terminal commands stay explicit.",
        ));
        Some(String::from(
            "press y to trust this workspace, n to keep it untrusted, or s for this session only",
        ))
    }

    /// Consumes the inline trust answer before the composer sees the key.
    ///
    /// A non-empty draft always wins over the y/n/s shortcut, modified keys
    /// (Ctrl/Alt/Super) never answer trust, and an overlay or a hidden banner
    /// keeps the key for its real owner. The active thread prompt is rendered by
    /// the pane, so an input key can never be swallowed by a hidden banner.
    pub(crate) fn handle_agent_trust_key(&mut self, key: KeyEvent) -> bool {
        if key.modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SUPER)
        {
            return false;
        }
        let trust_pending = self.agents.setup_trust_pending.is_some()
            || self.agents.pending_workspace_trust.is_some();
        if !trust_pending
            || self.agents.layout == super::state::AgentPaneLayout::Closed
            || !self.agents.trust_banner_visible.get()
            || self.agent_trust_overlay_active()
        {
            return false;
        }
        let draft_empty = match self.agents.active_thread_index() {
            Some(index) => self.agents.threads[index].draft.trim().is_empty(),
            None => self.agents.pending_draft.trim().is_empty(),
        };
        if self.agents.setup_trust_pending.is_some() {
            if !draft_empty {
                return false;
            }
            match key.code {
                KeyCode::Char('y' | 'Y') => {
                    self.record_setup_workspace_trust(true);
                    return true;
                }
                KeyCode::Char('n' | 'N') => {
                    self.record_setup_workspace_trust(false);
                    return true;
                }
                KeyCode::Char('s' | 'S') => {
                    self.record_session_workspace_trust();
                    return true;
                }
                KeyCode::Esc => {
                    self.agents.setup_trust_pending = None;
                    self.backend.status_message =
                        Some(String::from("workspace trust left undecided"));
                    return true;
                }
                _ => return false,
            }
        }
        if self.agents.pending_workspace_trust.is_none() {
            return false;
        }
        if !draft_empty {
            return false;
        }
        match key.code {
            KeyCode::Char('y' | 'Y') => {
                self.answer_workspace_trust(Some(true));
                true
            }
            KeyCode::Char('n' | 'N') => {
                self.answer_workspace_trust(Some(false));
                true
            }
            KeyCode::Char('s' | 'S') => {
                self.answer_workspace_trust(None);
                true
            }
            KeyCode::Esc => {
                self.agents.pending_workspace_trust = None;
                self.agents.workspace_trust_undecided = false;
                self.backend.status_message = Some(String::from(
                    "workspace trust left undecided; agent workspace features stay fail-closed",
                ));
                true
            }
            _ => false,
        }
    }

    /// Whether a modal/overlay currently owns the keyboard.
    fn agent_trust_overlay_active(&self) -> bool {
        let thread_overlay = self
            .agents
            .active_thread_index()
            .and_then(|index| self.agents.threads.get(index))
            .is_some_and(|thread| {
                thread.prompt_editor_snapshot.is_some()
                    || (thread.plan_modal_open && !thread.current_plan.is_empty())
            });
        thread_overlay
            || !self.agents.approvals.is_empty()
            || self.agents.permission().is_some()
            || self.agents.elicitation().is_some()
            || self.agents.mode_selection.is_some()
            || self.agents.approval_mode_confirmation.is_some()
            || self.agents.session_deletion_confirmation.is_some()
            || self.agents.additional_directory_confirmation.is_some()
            || self.agents.terminal_stop_confirmation.is_some()
    }

    /// Asks inline before an agent action that needs workspace trust.
    pub(super) fn request_workspace_trust(&mut self, resume: WorkspaceTrustResume) {
        self.agents.pending_workspace_trust = Some(resume);
        self.agents.startup_trust_notice = Some(String::from(
            "Workspace trust is undecided. Press y to trust this workspace, n to keep it untrusted, or s to trust only this session. Trusting carries workspace servers, secret references, plugins, grammar overrides, safe reads, and the built-in ee MCP manifest; terminal commands stay explicit.",
        ));
        self.backend.status_message =
            Some(String::from("workspace trust needed: [y]es / [n]o / [s]ession only"));
    }

    fn answer_workspace_trust(&mut self, persistent: Option<bool>) {
        let resume = self.agents.pending_workspace_trust.take();
        self.agents.workspace_trust_undecided = false;
        match persistent {
            Some(trusted) => {
                let Some(store) = self.workspace_terminal_trust_store() else {
                    self.backend.status_message =
                        Some(String::from("cannot resolve the host-local workspace trust store"));
                    return;
                };
                let decision = if trusted {
                    crate::workspace_trust::WorkspaceTrustDecision::Trusted
                } else {
                    crate::workspace_trust::WorkspaceTrustDecision::Untrusted
                };
                if let Err(error) = store.set_decision(decision) {
                    self.backend.status_message =
                        Some(format!("cannot record workspace trust: {error}"));
                    return;
                }
                self.agents.session_workspace_trust = None;
                self.apply_workspace_trust_live(trusted);
                self.backend.status_message = Some(if trusted {
                    String::from("workspace trusted")
                } else {
                    String::from("workspace marked untrusted")
                });
            }
            None => {
                self.agents.session_workspace_trust = Some(self.primary_workspace_identity());
                self.apply_workspace_trust_live(true);
                self.backend.status_message =
                    Some(String::from("workspace trusted for this session only"));
            }
        }
        if let Some(resume) = resume {
            self.resume_after_workspace_trust(resume);
        }
    }

    fn resume_after_workspace_trust(&mut self, resume: WorkspaceTrustResume) {
        match resume {
            WorkspaceTrustResume::OpenPicker => {
                if self.config.agents.servers.is_empty() {
                    self.open_agent_setup_picker();
                } else {
                    self.open_agent_server_picker();
                }
            }
            WorkspaceTrustResume::StartSession(agent_id) => {
                self.start_selected_agent_session(agent_id);
            }
            WorkspaceTrustResume::Idle => {}
        }
    }

    fn record_session_workspace_trust(&mut self) {
        self.agents.setup_trust_pending = None;
        self.agents.session_workspace_trust = Some(self.primary_workspace_identity());
        self.apply_workspace_trust_live(true);
        self.backend.status_message = Some(String::from("workspace trusted for this session only"));
    }

    fn record_setup_workspace_trust(&mut self, trusted: bool) {
        let Some(store) = self.workspace_terminal_trust_store() else {
            self.agents.setup_trust_pending = None;
            self.backend.status_message =
                Some(String::from("cannot resolve the host-local workspace trust store"));
            return;
        };
        let decision = if trusted {
            crate::workspace_trust::WorkspaceTrustDecision::Trusted
        } else {
            crate::workspace_trust::WorkspaceTrustDecision::Untrusted
        };
        if let Err(error) = store.set_decision(decision) {
            self.agents.setup_trust_pending = None;
            self.backend.status_message = Some(format!("cannot record workspace trust: {error}"));
            return;
        }
        // Apply live: plugins, grammar overrides, repo MCP servers, and the
        // permission decider must see the new decision without a restart.
        self.agents.session_workspace_trust = None;
        self.agents.workspace_trust_undecided = false;
        self.apply_workspace_trust_live(trusted);
        self.agents.setup_trust_pending = None;
        let text = if trusted {
            String::from(
                "workspace trusted; safe reads and the built-in ee MCP manifest now follow it",
            )
        } else {
            String::from("workspace marked untrusted; change later with `ee trust workspace grant`")
        };
        if let Some(index) = self.agents.active_thread_index()
            && let Some(thread) = self.agents.threads.get_mut(index)
        {
            thread.push_system(text.clone());
        }
        self.backend.status_message = Some(text);
    }

    /// Routes `/new` through setup when no server exists.
    pub(super) fn agents_new_session_or_setup(&mut self, requested: &str) {
        if self.agents.pending_workspace_trust.is_some() {
            self.backend.status_message =
                Some(String::from("answer workspace trust first: [y]es / [n]o / [s]ession only"));
            return;
        }
        if requested.trim().is_empty()
            && self.config.agents.enabled
            && self.config.agents.servers.is_empty()
        {
            self.open_agents_pane();
            return;
        }
        self.agents_new_session(requested);
    }
}

/// Keeps generated server ids stable when a detected binary and an already
/// configured server share the same provider id.
fn unique_server_id(base: &str, existing: impl Iterator<Item = String>) -> String {
    let base = if base.trim().is_empty() { "agent" } else { base.trim() };
    let existing = existing.collect::<std::collections::BTreeSet<_>>();
    if !existing.contains(base) {
        return base.to_owned();
    }
    for suffix in 2..=u16::MAX {
        let candidate = format!("{base}-{suffix}");
        if !existing.contains(&candidate) {
            return candidate;
        }
    }
    format!("{base}-copy")
}

fn short_detail(text: &str) -> String {
    let text = text.trim();
    if text.chars().count() <= MAX_DETAIL_CHARS {
        return text.to_owned();
    }
    let mut short = text.chars().take(MAX_DETAIL_CHARS).collect::<String>();
    short.push('…');
    short
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn setup_ids_stay_stable_until_a_name_collides() {
        assert_eq!(unique_server_id("opencode", std::iter::empty()), "opencode");
        assert_eq!(
            unique_server_id("opencode", [String::from("opencode")].into_iter()),
            "opencode-2"
        );
        assert_eq!(
            unique_server_id(
                "opencode",
                [String::from("opencode"), String::from("opencode-2")].into_iter()
            ),
            "opencode-3"
        );
        assert_eq!(unique_server_id("  ", std::iter::empty()), "agent");
    }

    #[test]
    fn registry_detail_is_bounded() {
        assert_eq!(short_detail("short"), "short");
        let long = "x".repeat(MAX_DETAIL_CHARS + 10);
        let detail = short_detail(&long);
        assert_eq!(detail.chars().count(), MAX_DETAIL_CHARS + 1);
        assert!(detail.ends_with('…'));
    }
}
