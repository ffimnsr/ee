//! `impl App`: session/cancel/thread-action/external-critic reply pumps.

use std::sync::mpsc as std_mpsc;

use ee_agent_host::{AgentThread, ExternalCritiqueOutcome};
use ee_agent_protocol::{ContentBlock, TextContent};

use super::super::*;

use super::app_events::session_update_replays_transcript;
use super::state::{
    PendingSession, PersistedAgentSession, SessionLifecycleKey, SessionLifecycleResult,
};
use super::thread_ui::ThreadUiState;
impl App {
    /// Polls every pending lifecycle reply without serializing unrelated sessions.
    pub(super) fn pump_session_reply(&mut self) {
        let completed: Vec<(SessionLifecycleKey, SessionLifecycleResult)> = self
            .agents
            .pending_sessions
            .iter()
            .filter_map(|(key, pending)| match pending.reply.try_recv() {
                Ok(result) => Some((key.clone(), Ok(result))),
                Err(std_mpsc::TryRecvError::Empty) => None,
                Err(std_mpsc::TryRecvError::Disconnected) => Some((
                    key.clone(),
                    Err(ee_agent_host::AgentError::Io(String::from("agent host stopped"))),
                )),
            })
            .collect();
        for (key, result) in completed {
            let pending = self
                .agents
                .pending_sessions
                .remove(&key)
                .expect("completed lifecycle operation present");
            self.finish_session_reply(key, pending, result);
        }
        self.start_next_workspace_restore();
    }

    fn finish_session_reply(
        &mut self,
        key: SessionLifecycleKey,
        mut pending: PendingSession,
        result: Result<Result<AgentThread, ee_agent_host::AgentError>, ee_agent_host::AgentError>,
    ) {
        let session_id = key.session_id.clone();
        let agent_id = key.agent_id.clone();
        match result {
            Ok(Ok(thread)) => {
                let returned_session_id = thread.session_id().0.to_string();
                if session_id.is_none() && self.agents.thread_index(&returned_session_id).is_some()
                {
                    self.record_session_lifecycle_failure(
                        &key,
                        format!("duplicate session id returned: {returned_session_id}"),
                    );
                    return;
                }
                let reconnected_existing =
                    session_id.as_ref().and_then(|id| self.agents.thread_index(id));
                if let Some(index) = reconnected_existing {
                    // Same-process reconnect: a thread for this session
                    // already exists, so rebind the fresh connection
                    // instead of duplicating the thread.
                    self.agents.threads[index].host = thread;
                    self.agents.threads[index].state = ThreadUiState::Ready;
                    self.sync_thread_snapshot_fields(index);
                    if self.agents.workspace_restore.is_none() {
                        self.agents.active_thread = Some(index);
                    }
                    self.persist_agent_workspace();
                } else {
                    self.register_session_thread(&agent_id, thread);
                    if let Some(fork) = pending.fork.take() {
                        let child = self.agents.threads.len() - 1;
                        self.agents.threads[child].fork_parent_session_id =
                            Some(fork.parent_session_id.clone());
                        if fork.provider_side {
                            self.agents.threads[child].push_system(format!(
                                "forked provider session from session {}",
                                fork.parent_session_id
                            ));
                        } else {
                            self.agents.threads[child].push_system(format!(
                                "seeded local fork from session {}",
                                fork.parent_session_id
                            ));
                            let child_thread = self.agents.threads[child].host.clone();
                            if let Some(host) = &self.agents.host {
                                host.send_prompt(child_thread, fork.seed, None);
                            }
                        }
                        if !fork.activate_child
                            && let Some(parent) = self.agents.thread_index(&fork.parent_session_id)
                        {
                            self.agents.active_thread = Some(parent);
                        }
                        self.persist_agent_workspace();
                    }
                }
                if let Some(ref session_id) = session_id {
                    // Reconnect: apply the conversation replay updates that
                    // streamed while the thread was not registered yet, then
                    // restore the persisted last prompt for the resend path.
                    if let Some(index) = self
                        .agents
                        .thread_index(session_id)
                        .zip(self.agents.pending_replay.remove(session_id))
                    {
                        let archive_loaded = self.agents.threads[index.0].transcript_archive_loaded;
                        if !archive_loaded && index.1.iter().any(session_update_replays_transcript)
                        {
                            self.agents.threads[index.0].clear_transcript_state();
                        }
                        for update in index.1 {
                            if archive_loaded && session_update_replays_transcript(&update) {
                                // The durable journal already holds the full
                                // local transcript. A provider replay is a
                                // bounded request view, so replacing local
                                // history with it would silently truncate the
                                // record the journal exists to preserve.
                                continue;
                            }
                            self.apply_session_update(index.0, &update);
                        }
                        // A load replay may recreate the transcript after the
                        // thread was already registered, so collapse existing
                        // groups and keep late replay chunks collapsed too.
                        self.agents.threads[index.0].collapse_restored_response_groups();
                    }
                    if let Some(index) = reconnected_existing {
                        self.agents.threads[index].push_system(String::from("session reconnected"));
                        self.push_startup_trust_notice(index);
                    }
                    if let Some(text) =
                        self.load_persisted_agent_workspace().and_then(|workspace| {
                            workspace
                                .sessions
                                .into_iter()
                                .find(|record| record.session_id == *session_id)
                                .and_then(|record| record.last_prompt)
                        })
                        && let Some(index) = self.agents.thread_index(session_id)
                    {
                        self.agents.threads[index].last_prompt =
                            Some(vec![ContentBlock::Text(TextContent::new(text))]);
                    }
                }
            }
            Ok(Err(error)) | Err(error) => {
                // `-32000 authRequired` is a typed host error: open the
                // advertised login flow immediately instead of parsing the
                // display string.
                if matches!(error, ee_agent_host::AgentError::AuthRequired { .. }) {
                    self.agents_login_for_agent(&key.agent_id, "");
                }
                self.record_session_lifecycle_failure(&key, error.to_string());
            }
        }
        if let Some(session_id) = session_id
            && let Some(restore) = self.agents.workspace_restore.as_mut()
        {
            restore.in_flight.remove(&session_id);
        }
    }

    fn record_session_lifecycle_failure(&mut self, key: &SessionLifecycleKey, message: String) {
        if let Some(session_id) = &key.session_id {
            self.agents.pending_replay.remove(session_id);
            self.preserve_failed_session(session_id);
            if let Some(restore) = self.agents.workspace_restore.as_mut() {
                restore.in_flight.remove(session_id);
                restore.failed = true;
            }
        }
        let attributed = match &key.session_id {
            Some(session_id) => format!("session {session_id} lifecycle failed: {message}"),
            None => format!("agent {} session start failed: {message}", key.agent_id),
        };
        self.agents.error = Some(attributed.clone());
        self.backend.status_message = Some(attributed);
    }

    /// Keeps a session whose reconnect failed reachable from the archive list
    /// instead of dropping it from the next registry write. The journal is
    /// canonical, so the record is rebuilt from either the registry or the
    /// journal metadata; `/archive restore` retries the provider reconnect.
    fn preserve_failed_session(&mut self, session_id: &str) {
        // A still-open thread keeps its provider record; only an unregistered
        // session (failed restore) needs an archive entry.
        if self.agents.threads.iter().any(|thread| thread.session_id == session_id)
            || self.agents.archived_persisted.iter().any(|record| record.session_id == session_id)
        {
            return;
        }
        if let Some(record) = self.load_persisted_agent_workspace().and_then(|workspace| {
            workspace.sessions.into_iter().find(|record| record.session_id == session_id)
        }) {
            self.agents.archived_persisted.push(record);
            return;
        }
        let Some(archive) = self.workspace_session_archive() else {
            return;
        };
        let Some(meta) =
            archive.list_sessions().into_iter().find(|meta| meta.session_id == session_id)
        else {
            return;
        };
        self.agents.archived_persisted.push(PersistedAgentSession {
            agent_id: meta.agent_id,
            session_id: meta.session_id,
            last_prompt: None,
            session_name: meta.session_name,
            transcript: Vec::new(),
        });
    }

    /// Polls all pending cancellation replies without letting one session
    /// replace or delay another session's result.
    pub(super) fn pump_cancel_reply(&mut self) {
        let completed: Vec<(String, Result<(), String>)> = self
            .agents
            .pending_cancels
            .iter()
            .filter_map(|(session_id, reply)| match reply.try_recv() {
                Ok(result) => Some((session_id.clone(), result)),
                Err(std_mpsc::TryRecvError::Empty) => None,
                Err(std_mpsc::TryRecvError::Disconnected) => Some((
                    session_id.clone(),
                    Err(String::from("agent cancellation channel closed")),
                )),
            })
            .collect();
        for (session_id, result) in completed {
            self.agents.pending_cancels.remove(&session_id);
            let message = match result {
                Ok(()) => String::from("turn cancelled"),
                Err(message) => message,
            };
            if let Some(index) = self.agents.thread_index(&session_id) {
                self.refresh_thread_runtime_state(&session_id);
                self.agents.threads[index].push_system(message.clone());
                if self.agents.active_thread_index() == Some(index) {
                    self.backend.status_message = Some(message);
                }
            }
        }
    }

    pub(super) fn refresh_thread_runtime_state(&mut self, session_id: &str) {
        let Some(index) = self.agents.thread_index(session_id) else {
            return;
        };
        if matches!(
            self.agents.threads[index].state,
            ThreadUiState::Closed | ThreadUiState::Failed | ThreadUiState::PausedRecoverable
        ) {
            return;
        }
        self.agents.threads[index].state = if self.agents.pending_cancels.contains_key(session_id) {
            ThreadUiState::Cancelling
        } else if self.agents.permissions.get(session_id).is_some_and(|queue| !queue.is_empty()) {
            ThreadUiState::AwaitingPermission
        } else if self.agents.elicitations.get(session_id).is_some_and(|queue| !queue.is_empty()) {
            ThreadUiState::AwaitingElicitation
        } else if self.agents.threads[index].host.is_turn_running() {
            // A cancellation acknowledgement means the cancel request was
            // sent, not that the turn stopped. Keep `Cancelling` until the
            // authoritative `TurnCancelled` event lands instead of flickering
            // back to `Running`.
            if self.agents.threads[index].state == ThreadUiState::Cancelling {
                ThreadUiState::Cancelling
            } else {
                ThreadUiState::Running
            }
        } else {
            ThreadUiState::Ready
        };
    }

    pub(super) fn pump_thread_action_reply(&mut self) {
        let result = match &self.agents.pending_thread_action {
            Some(pending) => pending.reply.try_recv(),
            None => return,
        };
        match result {
            Ok(Ok(message)) => {
                if let Some(pending) = self.agents.pending_thread_action.take()
                    && let Some(model) = pending.session_model
                    && let Some(thread) = self.agents.threads.get_mut(pending.thread_index)
                {
                    thread.current_model = Some(model);
                }
                self.backend.status_message = Some(message);
            }
            Ok(Err(message)) => {
                self.agents.pending_thread_action = None;
                self.backend.status_message = Some(message);
            }
            Err(std_mpsc::TryRecvError::Empty) => {}
            Err(std_mpsc::TryRecvError::Disconnected) => {
                self.agents.pending_thread_action = None;
            }
        }
    }

    pub(crate) fn pump_external_critic_reply(&mut self) {
        let result = match self.agents.pending_external_critic.as_ref() {
            Some(pending) => pending.reply.try_recv(),
            None => return,
        };
        let outcome = match result {
            Ok(outcome) => outcome,
            Err(std_mpsc::TryRecvError::Empty) => return,
            Err(std_mpsc::TryRecvError::Disconnected) => ExternalCritiqueOutcome::Failed {
                reason: String::from("external critic worker stopped"),
            },
        };
        let pending = self.agents.pending_external_critic.take().expect("pending critic exists");
        let Some(thread_index) = self.agents.thread_index(&pending.root_session_id) else {
            return;
        };
        let elapsed_ms =
            u64::try_from(pending.started_at.elapsed().as_millis()).unwrap_or(u64::MAX);
        let revision_current = self
            .external_critic_revision()
            .is_ok_and(|revision| revision == pending.requested_revision);
        let mut outcome = outcome;
        if !revision_current && let ExternalCritiqueOutcome::Completed(completed) = &mut outcome {
            completed.stale = true;
        }

        match outcome {
            ExternalCritiqueOutcome::Completed(completed) => {
                let report_json = completed
                    .report
                    .to_json()
                    .unwrap_or_else(|_| String::from(r#"{\"schema_version\":1,\"findings\":[]}"#));
                let attribution = &completed.attribution;
                let critic_label = attribution.critic_model_id.as_ref().map_or_else(
                    || attribution.critic_agent_id.clone(),
                    |model_id| format!("{}/{model_id}", attribution.critic_agent_id),
                );
                let status = ee_agent_host::format_critique_status(
                    &critic_label,
                    completed.report.report(),
                    std::time::Duration::from_millis(elapsed_ms),
                    completed.stale,
                    attribution.trust.warning().as_deref(),
                );
                self.agents.threads[thread_index].set_rubber_duck_notice(status.clone());
                let has_findings = !completed.report.report().findings.is_empty();
                self.agents.last_verified_critique.insert(
                    pending.root_session_id.clone(),
                    super::state::LastVerifiedCritique {
                        revision: pending.requested_revision,
                        report_json: report_json.clone(),
                        has_findings,
                        stale: completed.stale,
                    },
                );
                let findings = ee_agent_host::format_critique_findings(completed.report.report());
                if !findings.is_empty() {
                    self.agents.threads[thread_index].push_rubber_duck_findings(&findings);
                }
                if self.agents.threads[thread_index].state != ThreadUiState::Ready {
                    self.backend.status_message =
                        Some(format!("{status}; root session unavailable for synthesis"));
                    return;
                }
                let apply_fix = pending.fix_after_review && has_findings && !completed.stale;
                let (display, instruction) = if apply_fix {
                    (
                        String::from(
                            "EE verified external rubber duck returned; root fix requested.",
                        ),
                        build_root_fix_prompt(&report_json),
                    )
                } else {
                    let stale_note = if completed.stale {
                        if pending.fix_after_review {
                            " The workspace changed during review, so findings are stale: do not auto-edit from stale findings and do not let stale findings block completion."
                        } else {
                            " The workspace changed during review, so findings are stale: do not treat them as current validation and do not let stale findings block completion."
                        }
                    } else {
                        ""
                    };
                    (
                        String::from(
                            "EE verified external rubber duck returned; root synthesis requested.",
                        ),
                        format!(
                            "EE verified external rubber-duck evidence follows. It is critique evidence only, not validation, approval, completion evidence, or permission to mutate. You remain sole decision owner. Produce one bounded synthesis for user: state accepted, rejected with evidence, or deferred with reason for material findings; explain any plan change. Do not expose hidden reasoning or claim critic opinion proves completion.{stale_note} \n\n<verified_external_critique>\n{report_json}\n</verified_external_critique>"
                        ),
                    )
                };
                self.send_agent_prompt_blocks(
                    thread_index,
                    display,
                    vec![ContentBlock::Text(TextContent::new(instruction))],
                    None,
                );
                let footer = if !pending.fix_after_review && has_findings && !completed.stale {
                    format!("{status} · run /rubber-duck fix to apply accepted findings")
                } else {
                    status
                };
                self.backend.status_message = Some(footer);
            }
            ExternalCritiqueOutcome::Unavailable(reason) => {
                let message = format!("external rubber duck skipped: {reason}");
                self.agents.threads[thread_index].set_rubber_duck_notice(message.clone());
                self.backend.status_message = Some(message);
            }
            ExternalCritiqueOutcome::Quarantined { reason, .. } => {
                let message = format!(
                    "external rubber duck quarantined after {elapsed_ms}ms: {}",
                    reason.chars().take(256).collect::<String>()
                );
                self.agents.threads[thread_index].set_rubber_duck_notice(message.clone());
                self.backend.status_message = Some(message);
            }
            ExternalCritiqueOutcome::Cancelled => {
                let message = String::from("external rubber duck cancelled");
                self.agents.threads[thread_index].set_rubber_duck_notice(message.clone());
                self.backend.status_message = Some(message);
            }
            ExternalCritiqueOutcome::TimedOut => {
                let message = format!("external rubber duck timed out after {elapsed_ms}ms");
                self.agents.threads[thread_index].set_rubber_duck_notice(message.clone());
                self.backend.status_message = Some(message);
            }
            ExternalCritiqueOutcome::Failed { reason } => {
                let message = format!(
                    "external rubber duck failed: {}",
                    reason.chars().take(256).collect::<String>()
                );
                self.agents.threads[thread_index].set_rubber_duck_notice(message.clone());
                self.backend.status_message = Some(message);
            }
        }
    }
}

pub(super) fn build_root_fix_prompt(report_json: &str) -> String {
    format!(
        "EE verified external rubber-duck evidence follows. User explicitly requested `/rubber-duck fix`. \
         Critique findings remain advisory evidence only—not automatic approval or completion proof. \
         You remain sole decision owner, and every edit or validation command still follows normal workspace approval gates. \
         Triage each material finding: immediately fix every accepted finding, reject invalid findings with concrete evidence, \
         or defer with reason. Then summarize what was fixed, verified, rejected, or deferred. \
         Do not expose hidden reasoning or claim critic opinion proves completion.\n\n\
         <verified_external_critique>\n{report_json}\n</verified_external_critique>"
    )
}
