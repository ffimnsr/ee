//! Transcript export, fork, and archive commands.

use super::*;

impl App {
    fn agent_export_dir(&self) -> io::Result<PathBuf> {
        #[cfg(test)]
        {
            // Tests without an explicit export base must fail closed instead of
            // writing exports into the developer's real state directory.
            let Some(base) = &self.agents.test_export_base else {
                return Err(io::Error::new(
                    io::ErrorKind::NotFound,
                    "test transcript exports require test_export_base",
                ));
            };
            Ok(base.join("agent-exports"))
        }
        #[cfg(not(test))]
        {
            crate::logs::state_dir().map(|state_dir| state_dir.join("agent-exports")).ok_or_else(
                || {
                    io::Error::new(
                        io::ErrorKind::NotFound,
                        "platform state directory is unavailable",
                    )
                },
            )
        }
    }

    /// Private per-session evidence audit log directory. Kept separate from
    /// transcript exports so append-only logs never collide with create-new
    /// exports.
    pub(in crate::app::agent_pane) fn agent_evidence_dir(&self) -> io::Result<PathBuf> {
        #[cfg(test)]
        let resolved: io::Result<PathBuf> = {
            // Tests without an explicit export base must fail closed instead
            // of writing evidence logs into the real user state directory.
            let Some(base) = &self.agents.test_export_base else {
                return Err(io::Error::new(
                    io::ErrorKind::NotFound,
                    "test evidence logs require test_export_base",
                ));
            };
            Ok(base.join("agent-evidence"))
        };
        #[cfg(not(test))]
        let resolved: io::Result<PathBuf> = {
            crate::logs::state_dir().map(|dir| dir.join("agent-evidence")).ok_or_else(|| {
                io::Error::new(io::ErrorKind::NotFound, "platform state directory is unavailable")
            })
        };
        resolved
    }

    /// Exports current local transcript, including redacted tool payloads, to private Markdown.
    pub(in crate::app::agent_pane) fn agents_export_transcript(&mut self) {
        let Some(active) = self.agents.active_thread_index() else {
            self.backend.status_message = Some(String::from("no active agent session to export"));
            return;
        };
        let secrets = self.agents_secret_values();
        let (session_id, markdown) = {
            let thread = &self.agents.threads[active];
            (
                thread.session_id.clone(),
                format_agent_transcript_markdown(thread, SystemTime::now(), &secrets),
            )
        };
        let result = self.agent_export_dir().and_then(|directory| {
            write_agent_transcript_export(&directory, &session_id, &markdown)
        });
        match result {
            Ok(path) => {
                self.agents.threads[active]
                    .push_system(format!("transcript exported: {}", path.display()));
                self.backend.status_message =
                    Some(format!("agent transcript exported: {}", path.display()));
            }
            Err(error) => {
                self.backend.status_message =
                    Some(format!("agent transcript export failed: {error}"));
            }
        }
    }

    pub(in crate::app::agent_pane) fn agents_open_exported_transcript(&mut self) {
        let Some(active) = self.agents.active_thread_index() else {
            self.backend.status_message = Some(String::from("no active agent session to export"));
            return;
        };
        let secrets = self.agents_secret_values();
        let (session_id, markdown) = {
            let thread = &self.agents.threads[active];
            (
                thread.session_id.clone(),
                format_agent_transcript_markdown(thread, SystemTime::now(), &secrets),
            )
        };
        let result = self.agent_export_dir().and_then(|directory| {
            write_agent_transcript_export(&directory, &session_id, &markdown)
        });
        match result {
            Ok(path) => match self.backend.open_buffer(Some(path.clone())) {
                Ok(buffer_id) => {
                    if let Err(error) = self.backend.switch_to_id(buffer_id) {
                        self.backend.status_message = Some(format!(
                            "transcript exported but could not select buffer: {error}"
                        ));
                    } else {
                        self.agents.threads[active]
                            .push_system(format!("transcript opened: {}", path.display()));
                        self.backend.status_message = Some(format!(
                            "transcript opened in editor: {}; close Agents pane to review",
                            path.display()
                        ));
                    }
                }
                Err(error) => {
                    self.backend.status_message = Some(format!(
                        "transcript exported but could not open in editor: {} ({error})",
                        path.display()
                    ));
                }
            },
            Err(error) => {
                self.backend.status_message =
                    Some(format!("agent transcript export failed: {error}"));
            }
        }
    }

    /// `:agents_clear` — clear the active thread's local scrollback.
    pub(in crate::app::agent_pane) fn agents_clear_scrollback(&mut self) {
        let Some(active) = self.agents.active_thread_index() else {
            self.backend.status_message = Some(String::from("no active agent session"));
            return;
        };
        let thread = &mut self.agents.threads[active];
        if thread.state == ThreadUiState::Running {
            self.backend.status_message =
                Some(String::from("cannot clear scrollback while a turn is running"));
            return;
        }
        thread.clear_transcript_state();
        self.persist_agent_workspace();
        self.backend.status_message =
            Some(String::from("visible scrollback cleared; provider conversation remains intact"));
    }

    pub(in crate::app::agent_pane) fn agents_thread_is_idle(&self, index: usize) -> bool {
        let Some(thread) = self.agents.threads.get(index) else {
            return false;
        };
        thread.state == ThreadUiState::Ready
            && !thread.host.is_turn_running()
            && thread.pending_recovery.is_none()
            && !self.agents.permissions.contains_key(&thread.session_id)
            && !self.agents.elicitations.contains_key(&thread.session_id)
            && !self.agents.pending_cancels.contains_key(&thread.session_id)
            && self.agents.mode_selection.as_ref().is_none_or(|prompt| prompt.thread_index != index)
            && self
                .agents
                .approval_mode_confirmation
                .as_ref()
                .is_none_or(|confirmation| confirmation.session_id != thread.session_id)
            && self
                .agents
                .session_deletion_confirmation
                .as_ref()
                .is_none_or(|confirmation| confirmation.session_id != thread.session_id)
            && self.agents.approvals.is_empty()
    }

    /// Starts a fresh provider session seeded with redacted visible parent messages.
    /// This is deliberately not presented as an ACP/provider-side clone.
    /// An explicit `requested_agent_id` forks under a different configured
    /// agent; empty keeps the parent's agent (previous behavior). An optional
    /// 1-based response position (most-recent-first, `/copy` numbering) bounds
    /// the seed at that assistant response.
    pub(in crate::app::agent_pane) fn agents_fork_session(
        &mut self,
        activate_child: bool,
        args: &str,
    ) {
        let (requested_agent_id, position) = match parse_fork_args(args) {
            Ok(parsed) => parsed,
            Err(()) => {
                self.backend.status_message =
                    Some(String::from("usage: /fork [agent_id] [response number]"));
                return;
            }
        };
        let cutoff_group = match position {
            None => None,
            Some(position) => {
                let Some(active) = self.agents.active_thread_index() else {
                    self.backend.status_message =
                        Some(String::from("no active agent session to fork"));
                    return;
                };
                match self.agents.threads[active]
                    .completed_assistant_response_groups()
                    .into_iter()
                    .rev()
                    .nth(position - 1)
                {
                    Some(group) => Some(group),
                    None => {
                        self.backend.status_message =
                            Some(String::from("no completed assistant response to fork from"));
                        return;
                    }
                }
            }
        };
        self.agents_fork_session_with_cutoff(activate_child, &requested_agent_id, cutoff_group);
    }

    /// Keymap action `agent_fork_selected_response`: fork from the selected
    /// final agent response, or from the response group selected with
    /// Ctrl+Left/Ctrl+Right when no final response is selected.
    pub(in crate::app::agent_pane) fn agents_fork_selected_response(&mut self) {
        let Some(active) = self.agents.active_thread_index() else {
            self.backend.status_message = Some(String::from("no active agent session to fork"));
            return;
        };
        let thread = &self.agents.threads[active];
        let Some(group) = thread.selected_final_response().or(thread.selected_response_group)
        else {
            self.backend.status_message = Some(String::from(
                "no response selected; Ctrl+Up/Ctrl+Down selects a final response, Ctrl+Left/Ctrl+Right selects a group",
            ));
            return;
        };
        if !thread.has_response_group(group) {
            self.backend.status_message = Some(String::from("selected response no longer exists"));
            return;
        }
        self.agents_fork_session_with_cutoff(false, "", Some(group));
    }

    fn agents_fork_session_with_cutoff(
        &mut self,
        activate_child: bool,
        requested_agent_id: &str,
        cutoff_group: Option<ResponseGroupId>,
    ) {
        let Some(active) = self.agents.active_thread_index() else {
            self.backend.status_message = Some(String::from("no active agent session to fork"));
            return;
        };
        if !self.agents_thread_is_idle(active)
            || self.agents.pending_sessions.values().any(|pending| pending.fork.is_some())
        {
            self.backend.status_message = Some(String::from(
                "session must be idle before fork; stop and resolve pending work first",
            ));
            return;
        }
        let requested_agent_id = requested_agent_id.trim();
        if requested_agent_id.contains(char::is_whitespace) {
            self.backend.status_message =
                Some(String::from("usage: /fork [agent_id] [response number]"));
            return;
        }
        let parent = &self.agents.threads[active];
        let parent_session_id = parent.session_id.clone();
        let parent_agent_id = parent.agent_id.clone();
        let seed = fork_seed(parent, &self.agents_secret_values(), cutoff_group);
        let agent_id = if requested_agent_id.is_empty() {
            parent.agent_id.clone()
        } else if self.config.agents.servers.contains_key(requested_agent_id) {
            requested_agent_id.to_owned()
        } else {
            self.backend.status_message = Some(self.unknown_agent_message(requested_agent_id));
            return;
        };
        self.ensure_agents_host();
        self.start_mcp_servers();
        if !requested_agent_id.is_empty()
            && let Some(host) = self.agents.host.as_ref()
            && !host.manager.has_agent(&agent_id)
        {
            self.backend.status_message = Some(format!(
                "agent `{agent_id}` unavailable after secure launch configuration resolution"
            ));
            return;
        }
        // A provider-side fork copies the whole parent context, so it is only
        // used when no local response cutoff or cross-agent switch was asked
        // for and the parent's agent advertises `session/fork`.
        if requested_agent_id.is_empty()
            && cutoff_group.is_none()
            && self.agent_supports_fork(&parent_agent_id)
        {
            self.start_session_acp_fork(agent_id, parent_session_id, activate_child);
            self.backend.status_message = Some(String::from(if activate_child {
                "starting provider forked session…"
            } else {
                "starting provider forked session in background…"
            }));
            return;
        }
        self.start_session_with_fork(
            agent_id.clone(),
            Some(PendingFork { parent_session_id, seed, activate_child, provider_side: false }),
        );
        self.backend.status_message = Some(if requested_agent_id.is_empty() {
            String::from(if activate_child {
                "starting seeded branch session…"
            } else {
                "starting seeded fork session…"
            })
        } else {
            format!(
                "starting seeded {} with {agent_id}…",
                if activate_child { "branch" } else { "fork" }
            )
        });
    }

    fn agents_archive_current_session(&mut self) {
        let Some(active) = self.agents.active_thread_index() else {
            self.backend.status_message = Some(String::from("no active agent session"));
            return;
        };
        if !self.agents_thread_is_idle(active) {
            self.backend.status_message = Some(String::from(
                "session must be idle before archive; stop and resolve pending work first",
            ));
            return;
        }
        let thread = self.agents.threads.remove(active);
        let session_id = thread.session_id.clone();
        let label = thread
            .session_name
            .as_deref()
            .or(thread.session_title.as_deref())
            .unwrap_or(&session_id)
            .to_string();
        let archive_fallback = match self.workspace_session_archive() {
            Some(archive) => {
                let record = SessionArchiveRecord {
                    agent_id: thread.agent_id.clone(),
                    session_id: thread.session_id.clone(),
                    session_name: thread.session_name.clone(),
                    archived: true,
                };
                match archive.save(&record, &thread.transcript) {
                    Ok(()) => Vec::new(),
                    Err(error) => {
                        eprintln!(
                            "warning: agent transcript archive failed for {} ({error})",
                            thread.session_id
                        );
                        thread.transcript.clone()
                    }
                }
            }
            None => thread.transcript.clone(),
        };
        self.agents.archived_persisted.retain(|record| record.session_id != session_id);
        self.agents.archived_persisted.push(PersistedAgentSession {
            agent_id: thread.agent_id.clone(),
            session_id: session_id.clone(),
            last_prompt: None,
            session_name: thread.session_name.clone(),
            transcript: archive_fallback,
        });
        self.agents.archived_threads.push(thread);
        self.agents.active_thread = if self.agents.threads.is_empty() {
            None
        } else {
            Some(active.min(self.agents.threads.len() - 1))
        };
        self.persist_agent_workspace();
        self.backend.status_message = Some(format!(
            "session archived locally: {label}; restore with /archive restore {}",
            self.agents.archived_threads.len()
        ));
    }

    fn agents_list_archived_sessions(&mut self) {
        let mut labels = self
            .agents
            .archived_threads
            .iter()
            .map(|thread| {
                let label = thread
                    .session_name
                    .as_deref()
                    .or(thread.session_title.as_deref())
                    .unwrap_or(&thread.session_id);
                format!("{label} ({})", thread.session_id)
            })
            .collect::<Vec<_>>();
        labels.extend(
            self.agents
                .archived_persisted
                .iter()
                .filter(|record| {
                    !self
                        .agents
                        .archived_threads
                        .iter()
                        .any(|thread| thread.session_id == record.session_id)
                })
                .map(|record| {
                    let label = record.session_name.as_deref().unwrap_or(&record.session_id);
                    format!("{label} ({})", record.session_id)
                }),
        );
        let entries = labels
            .into_iter()
            .enumerate()
            .map(|(index, label)| format!("{}: {label}", index + 1))
            .collect::<Vec<_>>();
        let listing = if entries.is_empty() {
            String::from("archived sessions: none")
        } else {
            format!(
                "archived sessions: {}; /archive restore <N> restores locally",
                entries.join(" · ")
            )
        };
        self.backend.status_message = Some(listing);
    }

    fn agents_restore_archived_session(&mut self, raw_index: &str) {
        let Ok(index) = raw_index.parse::<usize>() else {
            self.backend.status_message =
                Some(String::from("usage: /archive restore <positive number>"));
            return;
        };
        let Some(index) = index.checked_sub(1) else {
            self.backend.status_message = Some(String::from("archived session not found"));
            return;
        };
        self.restore_archived_at(index);
    }

    /// Restores one archived session by zero-based position across the
    /// in-memory archived threads, then the persisted/recovered records.
    pub(crate) fn restore_archived_at(&mut self, index: usize) {
        if index < self.agents.archived_threads.len() {
            let thread = self.agents.archived_threads.remove(index);
            let label = thread.display_name.clone();
            let session_id = thread.session_id.clone();
            self.agents.archived_persisted.retain(|record| record.session_id != session_id);
            self.agents.threads.push(thread);
            self.agents.active_thread = Some(self.agents.threads.len() - 1);
            self.persist_agent_workspace();
            self.backend.status_message = Some(format!("session restored locally: {label}"));
            return;
        }

        let persisted_index = index - self.agents.archived_threads.len();
        let visible = self
            .agents
            .archived_persisted
            .iter()
            .enumerate()
            .filter(|(_, record)| {
                !self
                    .agents
                    .archived_threads
                    .iter()
                    .any(|thread| thread.session_id == record.session_id)
            })
            .map(|(position, _)| position)
            .collect::<Vec<_>>();
        let Some(position) = visible.get(persisted_index).copied() else {
            self.backend.status_message = Some(String::from("archived session not found"));
            return;
        };
        let record = self.agents.archived_persisted[position].clone();
        let label = record.session_name.clone().unwrap_or_else(|| record.session_id.clone());
        self.request_persisted_agent_reconnect(record);
        self.backend.status_message =
            Some(format!("reconnecting archived session: {label}; transcript restores on load"));
    }

    /// Exports an archived session straight from the durable journal. Works
    /// without a provider reconnect, so a session whose provider history is
    /// gone is still readable.
    fn agents_export_archived_session(&mut self, raw_index: &str) {
        let Ok(index) = raw_index.parse::<usize>() else {
            self.backend.status_message =
                Some(String::from("usage: /archive export <positive number>"));
            return;
        };
        let Some(index) = index.checked_sub(1) else {
            self.backend.status_message = Some(String::from("archived session not found"));
            return;
        };
        let secrets = self.agents_secret_values();
        let exported_at = SystemTime::now();
        let export = if index < self.agents.archived_threads.len() {
            let thread = &self.agents.archived_threads[index];
            Some((
                thread.session_id.clone(),
                format_agent_transcript_markdown(thread, exported_at, &secrets),
            ))
        } else {
            let persisted_index = index - self.agents.archived_threads.len();
            let visible = self
                .agents
                .archived_persisted
                .iter()
                .enumerate()
                .filter(|(_, record)| {
                    !self
                        .agents
                        .archived_threads
                        .iter()
                        .any(|thread| thread.session_id == record.session_id)
                })
                .map(|(position, _)| position)
                .collect::<Vec<_>>();
            visible.get(persisted_index).copied().and_then(|position| {
                let record = &self.agents.archived_persisted[position];
                let transcript = self
                    .workspace_session_archive()
                    .and_then(|archive| archive.load_transcript(&record.session_id).ok().flatten())
                    .unwrap_or_else(|| record.transcript.clone());
                if transcript.is_empty() {
                    return None;
                }
                Some((
                    record.session_id.clone(),
                    format_archived_transcript_markdown(
                        &record.session_id,
                        &record.agent_id,
                        record.session_name.as_deref(),
                        &transcript,
                        exported_at,
                        &secrets,
                    ),
                ))
            })
        };
        let Some((session_id, markdown)) = export else {
            self.backend.status_message =
                Some(String::from("archived session transcript not found"));
            return;
        };
        let result = self.agent_export_dir().and_then(|directory| {
            write_agent_transcript_export(&directory, &session_id, &markdown)
        });
        match result {
            Ok(path) => {
                self.backend.status_message =
                    Some(format!("archived transcript exported: {}", path.display()));
            }
            Err(error) => {
                self.backend.status_message =
                    Some(format!("archived transcript export failed: {error}"));
            }
        }
    }

    /// Deletes one archived session and its durable transcript by position.
    fn agents_delete_archived_session(&mut self, raw_index: &str) {
        let Ok(index) = raw_index.parse::<usize>() else {
            self.backend.status_message =
                Some(String::from("usage: /archive delete <positive number>"));
            return;
        };
        let Some(index) = index.checked_sub(1) else {
            self.backend.status_message = Some(String::from("archived session not found"));
            return;
        };
        let session_id = if index < self.agents.archived_threads.len() {
            let thread = self.agents.archived_threads.remove(index);
            self.agents.archived_persisted.retain(|record| record.session_id != thread.session_id);
            thread.session_id
        } else {
            let persisted_index = index - self.agents.archived_threads.len();
            let visible = self
                .agents
                .archived_persisted
                .iter()
                .enumerate()
                .filter(|(_, record)| {
                    !self
                        .agents
                        .archived_threads
                        .iter()
                        .any(|thread| thread.session_id == record.session_id)
                })
                .map(|(position, _)| position)
                .collect::<Vec<_>>();
            let Some(position) = visible.get(persisted_index).copied() else {
                self.backend.status_message = Some(String::from("archived session not found"));
                return;
            };
            self.agents.archived_persisted.remove(position).session_id
        };
        let removed = self
            .workspace_session_archive()
            .and_then(|archive| archive.delete_session(&session_id).ok())
            .unwrap_or(false);
        self.persist_agent_workspace();
        self.backend.status_message = Some(if removed {
            format!("archived session deleted: {session_id}")
        } else {
            format!("archived session removed locally: {session_id}")
        });
    }

    pub(in crate::app::agent_pane) fn agents_archive_command(&mut self, args: &str) {
        let mut parts = args.split_whitespace();
        match (parts.next(), parts.next(), parts.next()) {
            (None, _, _) => self.open_agent_archive_picker(),
            (Some("save"), None, _) => self.agents_archive_current_session(),
            (Some("list"), None, _) => self.agents_list_archived_sessions(),
            (Some("restore"), Some(index), None) => self.agents_restore_archived_session(index),
            (Some("export"), Some(index), None) => self.agents_export_archived_session(index),
            (Some("delete"), Some(index), None) => self.agents_delete_archived_session(index),
            _ => {
                self.backend.status_message = Some(String::from(
                    "usage: /archive [save|list|restore <N>|export <N>|delete <N>]",
                ))
            }
        }
    }
}
