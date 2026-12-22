//! `impl App`: session lifecycle commands (new/fork/archive/restore/export).

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::io;
use std::path::PathBuf;
use std::time::SystemTime;

use ee_agent_host::AgentThread;

use super::super::*;
use crate::app::agent_export::{
    format_agent_transcript_markdown, format_archived_transcript_markdown,
    write_agent_transcript_export,
};

use super::constants::{AGENT_DISPLAY_NAME, AGENT_PROMPT_HISTORY_MAX};
use super::format::{
    agent_connection_state_label, fork_seed, format_usage_info, parse_fork_args,
    thread_display_name,
};
use super::state::{
    AgentPaneLayout, PendingFork, PersistedAgentSession, SessionDeletionConfirmation,
};
use super::thread_ui::{MessageRenderKind, ThreadUiState, TranscriptItem};
use crate::agent_session_store::SessionArchiveRecord;

mod archive;
impl App {
    /// `/new [agent-id]` — start a fresh session and switch to it.
    pub(super) fn agents_new_session(&mut self, requested_agent_id: &str) {
        if !self.config.agents.enabled {
            self.backend.status_message = Some(self.agents_status_message());
            return;
        }
        let requested_agent_id = requested_agent_id.trim();
        if requested_agent_id.contains(char::is_whitespace) {
            self.backend.status_message = Some(String::from("usage: /new [agent_id]"));
            return;
        }
        let selected = if requested_agent_id.is_empty() {
            self.config
                .agents
                .default_agent
                .as_deref()
                .filter(|id| self.config.agents.servers.contains_key(*id))
                .map(str::to_owned)
                .or_else(|| {
                    (self.config.agents.servers.len() == 1)
                        .then(|| self.config.agents.servers.keys().next().cloned())
                        .flatten()
                })
        } else if self.config.agents.servers.contains_key(requested_agent_id) {
            Some(requested_agent_id.to_owned())
        } else {
            self.backend.status_message = Some(self.unknown_agent_message(requested_agent_id));
            return;
        };

        if let Some(agent_id) = selected {
            self.start_selected_agent_session(agent_id);
        } else if self.config.agents.servers.is_empty() {
            self.backend.status_message =
                Some(String::from("no agent configured (add `[agents.servers.<id>]`)"));
        } else {
            if self.agents.layout == AgentPaneLayout::Closed {
                self.agents.layout = AgentPaneLayout::Full;
            }
            self.enter_agent_focus();
            self.open_agent_server_picker();
        }
    }

    pub(crate) fn start_selected_agent_session(&mut self, agent_id: String) {
        if self.agents.layout == AgentPaneLayout::Closed {
            self.agents.layout = AgentPaneLayout::Full;
        }
        self.enter_agent_focus();
        self.ensure_agents_host();
        self.start_mcp_servers();
        let Some(host) = self.agents.host.as_ref() else {
            return;
        };
        if !host.manager.has_agent(&agent_id) {
            let reason = self
                .agents
                .launch_failures
                .get(&agent_id)
                .map(|message| format!(": {message}"))
                .unwrap_or_default();
            self.backend.status_message = Some(format!(
                "agent `{agent_id}` unavailable after secure launch configuration resolution{reason}"
            ));
            return;
        }
        self.start_session(agent_id);
        self.backend.status_message = Some(String::from("starting new agent session…"));
    }

    fn unknown_agent_message(&self, requested: &str) -> String {
        const MAX_LISTED: usize = 8;
        let ids = self.config.agents.servers.keys().take(MAX_LISTED).cloned().collect::<Vec<_>>();
        let suffix = if self.config.agents.servers.len() > MAX_LISTED { ", …" } else { "" };
        format!("unknown agent `{requested}`; configured: {}{suffix}", ids.join(", "))
    }

    pub(super) fn open_agent_server_picker(&mut self) {
        let default = self.config.agents.default_agent.as_deref();
        let items = self
            .config
            .agents
            .servers
            .iter()
            .enumerate()
            .map(|(index, (id, server))| {
                let label = server.label.as_deref().unwrap_or(id);
                let default_marker = if default == Some(id.as_str()) { " · default" } else { "" };
                let state = self
                    .agents
                    .host
                    .as_ref()
                    .and_then(|host| host.manager.connection_state(id))
                    .map_or("not started", agent_connection_state_label);
                crate::picker::PickerItem {
                    label: if label == id { id.clone() } else { format!("{label} ({id})") },
                    detail: Some(format!(
                        "{} · {state}{default_marker}",
                        self.agent_protocol_detail(id)
                    )),
                    path: None,
                    buf_id: None,
                    line: None,
                    col: None,
                    choice_index: Some(index),
                }
            })
            .collect();
        self.open_picker(crate::picker::PickerState::new_agent_servers(items));
        self.backend.status_message = Some(String::from("select agent for new session"));
    }

    /// `/next` / `/prev` — switch threads.
    pub(crate) fn agents_switch_thread(&mut self, delta: isize) {
        let count = self.agents.threads.len();
        if count == 0 {
            self.backend.status_message = Some(String::from("no active agent session"));
            return;
        }
        let current = self.agents.active_thread.unwrap_or(0) as isize;
        let next = (current + delta).rem_euclid(count as isize) as usize;
        for thread in &mut self.agents.threads {
            thread.clear_range_selection();
        }
        self.focus_thread(next);
    }

    pub(super) fn request_delete_current_session(&mut self) {
        let Some(active) = self.agents.active_thread_index() else {
            self.backend.status_message = Some(String::from("no active agent session"));
            return;
        };
        if !self.agents_thread_is_idle(active) {
            self.backend.status_message = Some(String::from(
                "session must be idle before delete; stop and resolve pending work first",
            ));
            return;
        }
        let thread = &self.agents.threads[active];
        let session_name = thread
            .session_name
            .as_deref()
            .or(thread.session_title.as_deref())
            .unwrap_or("unnamed")
            .to_string();
        self.agents.session_deletion_confirmation = Some(SessionDeletionConfirmation {
            thread_index: active,
            agent_id: thread.agent_id.clone(),
            session_id: thread.session_id.clone(),
            session_name,
        });
        self.backend.status_message = Some(String::from("confirm local session deletion"));
    }

    pub(super) fn confirm_delete_current_session(&mut self) {
        let Some(confirmation) = self.agents.session_deletion_confirmation.take() else {
            return;
        };
        let Some(thread) = self.agents.threads.get(confirmation.thread_index) else {
            self.backend.status_message =
                Some(String::from("session changed before delete confirmation"));
            return;
        };
        if thread.session_id != confirmation.session_id {
            self.backend.status_message =
                Some(String::from("session changed before delete confirmation"));
            return;
        }
        self.agents.clear_session_interactions(&confirmation.session_id);
        self.cleanup_session_terminals(&confirmation.session_id);
        let provider_delete =
            self.request_provider_session_delete(&confirmation.agent_id, &confirmation.session_id);
        let removed = self.agents.threads.remove(confirmation.thread_index);
        // Service cache is pane-owned today; clear all entries when any session
        // closes rather than retain cross-session external content.
        if let Some(service) = &self.agents.web_context_service {
            service.clear_cache();
        }
        // Proxy connections currently share pane ownership. Clear both route
        // scopes when any owning agent session closes; never retain host grants.
        for route in [
            crate::app::agents_mcp::ProxyRoute::Stdio,
            crate::app::agents_mcp::ProxyRoute::AcpNative,
        ] {
            self.agents
                .approval_policy
                .invalidate_session(&format!("proxy-network:{}", route.transport_identity()));
        }
        self.agents.approval_modes.remove(&removed.session_id);
        self.agents.agent_permissions.invalidate_session(&removed.session_id);
        self.agents.archived_persisted.retain(|record| record.session_id != removed.session_id);
        if let Some(archive) = self.workspace_session_archive()
            && let Err(error) = archive.delete_session(&removed.session_id)
        {
            eprintln!(
                "warning: could not delete the agent transcript journal for {} ({error})",
                removed.session_id
            );
        }
        self.agents.active_thread = if self.agents.threads.is_empty() {
            None
        } else {
            Some(confirmation.thread_index.min(self.agents.threads.len() - 1))
        };
        self.persist_agent_workspace();
        self.backend.status_message = Some(if provider_delete {
            format!(
                "deleted {} ({}) locally and requested provider deletion",
                confirmation.session_name, confirmation.session_id
            )
        } else {
            format!(
                "local transcript deleted for {} ({}); provider session unchanged",
                confirmation.session_name, confirmation.session_id
            )
        });
    }
    /// Registers a fresh session thread from a new-session reply.
    pub(super) fn register_session_thread(&mut self, agent_id: &str, thread: AgentThread) {
        self.agents.workspace_persisted_loaded = true;
        let session_id = thread.session_id().0.to_string();
        let snapshot = thread.snapshot();
        // Phase 6b user-visible diagnostics: how the ee proxy was exposed.
        self.agents.mcp.proxy_mode = Some(thread.proxy_mode().to_string());
        let index = self.agents.next_thread_index;
        self.agents.next_thread_index += 1;
        let nick = AGENT_DISPLAY_NAME.to_owned();
        let ready = self.agents.created_sessions.contains(&session_id);
        let session_title =
            snapshot.session_info.as_ref().and_then(|info| info.title.value().cloned());
        let session_updated_at =
            snapshot.session_info.as_ref().and_then(|info| info.updated_at.value().cloned());
        let usage = snapshot
            .usage
            .as_ref()
            .map(|usage| format_usage_info(usage.used, usage.size, usage.cost.as_ref()));
        let persisted = self.load_persisted_agent_workspace().and_then(|workspace| {
            workspace.sessions.into_iter().find(|record| record.session_id == session_id)
        });
        let archived_record = self
            .agents
            .archived_persisted
            .iter()
            .find(|record| record.session_id == session_id)
            .cloned();
        let archive_transcript = self
            .workspace_session_archive()
            .and_then(|archive| archive.load_transcript(&session_id).ok().flatten());
        let fallback = persisted.as_ref().or(archived_record.as_ref());
        let session_name = fallback.and_then(|record| record.session_name.clone());
        let transcript = match archive_transcript {
            Some(transcript) => transcript,
            None => {
                let legacy = fallback.map(|record| record.transcript.clone()).unwrap_or_default();
                if !legacy.is_empty()
                    && let Some(archive) = self.workspace_session_archive()
                {
                    let archive_record = SessionArchiveRecord {
                        agent_id: agent_id.to_string(),
                        session_id: session_id.clone(),
                        session_name: session_name.clone(),
                        archived: archived_record.is_some(),
                    };
                    if let Err(error) = archive.save(&archive_record, &legacy) {
                        eprintln!(
                            "warning: agent transcript migration failed for {session_id} ({error})"
                        );
                    }
                }
                legacy
            }
        };
        if let Some(position) =
            self.agents.archived_persisted.iter().position(|record| record.session_id == session_id)
        {
            self.agents.archived_persisted.remove(position);
        }
        let transcript_archive_loaded = !transcript.is_empty();
        let prompt_history = transcript
            .iter()
            .filter_map(|item| match item {
                TranscriptItem::Message { text, kind: MessageRenderKind::User, .. } => {
                    Some(text.clone())
                }
                _ => None,
            })
            .rev()
            .take(AGENT_PROMPT_HISTORY_MAX)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect();
        let next_response_group = transcript
            .iter()
            .filter_map(|item| match item {
                TranscriptItem::Message { response_group, .. } => *response_group,
                TranscriptItem::ToolCall { response_group, .. } => Some(*response_group),
                _ => None,
            })
            .max()
            .unwrap_or(0)
            .saturating_add(1);
        let restored = persisted.is_some() || archived_record.is_some();
        self.agents.threads.push(AgentThreadUi {
            index,
            agent_id: agent_id.to_string(),
            session_id: session_id.clone(),
            fork_parent_session_id: None,
            nick,
            display_name: thread_display_name(
                index,
                session_name.as_deref(),
                session_title.as_deref(),
            ),
            state: if ready { ThreadUiState::Ready } else { ThreadUiState::Starting },
            unread: 0,
            activity: false,
            host: thread,
            transcript,
            transcript_revision: std::cell::Cell::new(0),
            transcript_change: std::cell::Cell::new(TranscriptChange::Clean),
            transcript_index: super::transcript_index::TranscriptIndex::default(),
            transcript_archive_loaded,
            optimistic_message: None,
            draft: std::mem::take(&mut self.agents.pending_draft),
            draft_cursor: 0,
            prompt_history,
            prompt_history_cursor: None,
            prompt_history_restore_draft: None,
            queued_prompts: VecDeque::new(),
            pending_steers: Vec::new(),
            stashed_draft: None,
            transcript_raw: false,
            transcript_detail: false,
            scroll: 0,
            stick_to_bottom: true,
            last_scroll_max: std::cell::Cell::new(None),
            usage,
            current_model: None,
            stop_reason: None,
            turn_started_at: None,
            turn_metrics: BTreeMap::new(),
            last_turn_metrics: None,
            terminal_evidence: None,
            verification_paths: Vec::new(),
            verification_revision: None,
            active_response_group: None,
            active_response_group_answered: false,
            active_response_message_id: None,
            turn_response_groups: Vec::new(),
            next_response_group,
            selected_response_group: None,
            selection: None,
            selection_width: 0,
            collapsed_response_groups: BTreeSet::new(),
            collapse_incoming_response_groups: restored,
            expanded_tool_details: BTreeSet::new(),
            tool_detail_overrides: BTreeMap::new(),
            current_plan: Vec::new(),
            plan_modal_open: false,
            prompt_editor_snapshot: None,
            last_error: None,
            pending_recovery: None,
            last_prompt: None,
            context_files: Vec::new(),
            sent_context_files: BTreeMap::new(),
            sent_reference_block: None,
            next_prompt_context_files: Vec::new(),
            available_commands: snapshot.available_commands,
            session_name: session_name.clone(),
            session_title,
            session_updated_at,
        });
        if self.agents.workspace_restore.is_none() {
            self.agents.active_thread = Some(self.agents.threads.len() - 1);
        }
        self.agents.error = None;
        let restored_thread = self.agents.threads.last_mut().expect("thread pushed");
        if restored {
            restored_thread.collapse_restored_response_groups();
        }
        restored_thread.push_system(format!(
            "session {} ({session_id})",
            if restored { "restored" } else { "started" }
        ));
        let index = self.agents.threads.len() - 1;
        self.push_startup_trust_notice(index);
        self.persist_agent_workspace();
    }

    pub(super) fn push_startup_trust_notice(&mut self, index: usize) {
        if let Some(notice) = self.agents.startup_trust_notice.take()
            && let Some(thread) = self.agents.threads.get_mut(index)
        {
            thread.push_system(notice);
        }
    }
}
