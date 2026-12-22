//! `impl App`: prompt submission, queue, follow-ups, paused-turn resume.

use std::time::Instant;

use ee_agent_protocol::{ContentBlock, TextContent};

use super::super::*;

use super::constants::AGENT_PROMPT_QUEUE_MAX;
use super::format::{
    PROVIDER_CONFIG_ALIASES, PROVIDER_OWNED_SLASH_COMMANDS, prompt_blocks_with_context,
    queue_command_is_management, split_slash_command,
};
use super::state::AgentPaneLayout;
use super::thread_ui::{AgentContextFile, MessageRenderKind, QueuedPrompt, ThreadUiState};
impl App {
    /// Applies pane-local slash commands before forwarding prompt text to the agent.
    fn submit_agents_local_slash_command(&mut self, draft: &str) -> bool {
        let (Some(command), raw_args) = split_slash_command(draft) else {
            return false;
        };
        let args = raw_args.trim();
        let handled = match command.as_str() {
            "help" if args.is_empty() => {
                self.agents_show_help();
                true
            }
            "status" if args.is_empty() => {
                self.agents_show_status();
                true
            }
            "doctor" if args.is_empty() => {
                self.agents_doctor();
                true
            }
            "reload" if args.is_empty() => {
                self.backend.status_message = Some(match self.reload_runtime_config() {
                    Ok(message) => message,
                    Err(message) => message,
                });
                true
            }
            "memory" => {
                self.agents_memory_command(args);
                true
            }
            "init" if args.is_empty() => {
                self.agents_submit_init_workflow();
                true
            }
            "review" => {
                self.agents_submit_review_workflow(args, false);
                true
            }
            "security-review" => {
                self.agents_submit_review_workflow(args, true);
                true
            }
            "rubber-duck" => self.agents_submit_rubber_duck(raw_args.trim_end()),
            "diff" if args.is_empty() => {
                self.open_workspace_git_diff();
                true
            }
            "changes" if args.is_empty() => {
                self.agents_open_turn_changes();
                true
            }
            "changes" => {
                self.backend.status_message = Some(String::from("usage: /changes"));
                true
            }
            "copy" => {
                self.agents_copy_assistant_response(args);
                true
            }
            "rename" if !args.is_empty() => {
                self.agents_rename_session(args);
                true
            }
            "rename" => {
                self.backend.status_message = Some(String::from("usage: /rename <name>"));
                true
            }
            "sessions" if args.is_empty() => {
                self.open_agents_thread_picker();
                true
            }
            "export" if args.is_empty() => {
                self.agents_export_transcript();
                true
            }
            "new" | "new_thread" => {
                self.agents_new_session_or_setup(args);
                true
            }
            "archive" => {
                self.agents_archive_command(args);
                true
            }
            "fork" => {
                self.agents_fork_session(false, args);
                true
            }
            "branch" => {
                // Provider-owned checkpoint branching. The local seeded fork is
                // `/fork`.
                self.agents_require_advertised_provider_command("branch")
            }
            "delete" if args.is_empty() => {
                self.request_delete_current_session();
                true
            }
            "delete" => {
                self.backend.status_message = Some(String::from("usage: /delete"));
                true
            }

            "resume" if args.is_empty() => {
                self.resume_paused_turn();
                true
            }
            "discard" if args.is_empty() => {
                self.discard_paused_turn();
                true
            }
            "reconnect" if args.is_empty() => {
                self.agents_reconnect();
                true
            }
            "login" => {
                self.agents_login_command(args);
                true
            }
            "logout" if args.is_empty() => {
                self.agents_logout_command();
                true
            }
            "logout" => {
                self.backend.status_message = Some(String::from("usage: /logout"));
                true
            }
            "next" if args.is_empty() => {
                self.agents_switch_thread(1);
                true
            }
            "prev" if args.is_empty() => {
                self.agents_switch_thread(-1);
                true
            }
            "clear" if args.is_empty() => {
                self.agents_clear_scrollback();
                true
            }
            "layout" => {
                if AgentPaneLayout::parse(args).is_some() {
                    self.agents_set_layout(args);
                } else {
                    self.backend.status_message =
                        Some(String::from("usage: /layout right|bottom|full"));
                }
                true
            }
            "thoughts" => {
                if matches!(args, "" | "toggle" | "on" | "off") {
                    self.agents_set_thought_visibility(args);
                } else {
                    self.backend.status_message =
                        Some(String::from("usage: /thoughts on|off|toggle"));
                }
                true
            }
            "config" => {
                let mut parts = args.splitn(2, char::is_whitespace);
                match (parts.next().unwrap_or_default(), parts.next().unwrap_or_default().trim()) {
                    ("", _) => self.agents_list_config_options(),
                    ("set", value)
                        if value
                            .split_once(char::is_whitespace)
                            .is_some_and(|(_, value)| !value.trim().is_empty()) =>
                    {
                        self.agents_set_config_option_command(value)
                    }
                    ("toggle", value)
                        if !value.is_empty() && !value.contains(char::is_whitespace) =>
                    {
                        self.agents_toggle_config_option_command(value)
                    }
                    _ => {
                        self.backend.status_message = Some(String::from(
                            "usage: /config [set <config_id> <value>|toggle <config_id>]",
                        ));
                    }
                }
                true
            }
            "mcp" => {
                let command = args.split_whitespace().next().unwrap_or_default();
                if matches!(
                    command,
                    "" | "tools"
                        | "prompts"
                        | "resources"
                        | "close"
                        | "trust"
                        | "inspect"
                        | "diff"
                        | "reload"
                        | "prompt"
                ) {
                    self.agents_mcp_command(args);
                } else {
                    self.backend.status_message = Some(String::from(
                        "usage: /mcp [tools|prompts|resources|close|reload|inspect <server>|trust <server>|diff <server>|prompt <server>/<name> [key=value ...]]",
                    ));
                }
                true
            }
            "context" => {
                self.agents_context_command(args);
                true
            }
            "mention" if !args.is_empty() => {
                self.agents_mention_context_file(args);
                true
            }
            "mention" => {
                self.backend.status_message =
                    Some(String::from("usage: /mention <workspace-relative-path>"));
                true
            }
            "add-dir" if !args.is_empty() => {
                self.request_additional_workspace_directory(args);
                true
            }
            "add-dir" => {
                self.backend.status_message = Some(String::from("usage: /add-dir <path>"));
                true
            }
            "terminal" => {
                self.agents_terminal_command(args);
                true
            }
            "tasks" if args.is_empty() => {
                self.agents_list_owned_terminals();
                true
            }
            "ps" | "terminals" if args.is_empty() => {
                self.agents_list_owned_terminals();
                true
            }
            "stop" => {
                self.agents_stop_command(args);
                true
            }
            "steer" if !args.is_empty() => {
                self.agents_steer_command(args);
                true
            }
            "steer" => {
                self.backend.status_message = Some(String::from("usage: /steer <message>"));
                true
            }
            "model" if !args.is_empty() => {
                self.agents_model_command(args);
                true
            }
            "model" => {
                self.open_agent_model_picker();
                true
            }
            "agent" if !args.is_empty() => {
                let agent_id = args.trim();
                if agent_id.contains(char::is_whitespace) {
                    self.backend.status_message = Some(String::from("usage: /agent [agent-id]"));
                } else if self.config.agents.servers.contains_key(agent_id) {
                    self.start_selected_agent_session(agent_id.to_string());
                } else {
                    self.backend.status_message = Some(format!(
                        "unknown agent `{agent_id}`; use /agent to pick a configured server"
                    ));
                }
                true
            }
            "agent" => {
                self.open_agent_server_picker();
                true
            }
            "queue" if queue_command_is_management(args) => {
                self.agents_queue_command(args);
                true
            }
            "queue" if !args.is_empty() => {
                self.agents_queue_prompt_command(args);
                true
            }
            "queue" => {
                self.agents_queue_command(args);
                true
            }
            "transcript" => {
                self.agents_transcript_command(args);
                true
            }
            "details" => {
                // Compatibility alias: canonical subcommand is `/transcript details`.
                self.agents_set_transcript_detail(args);
                true
            }
            "draft" => {
                self.agents_draft_command(args);
                true
            }
            "keys" if args.is_empty() => {
                self.agents_show_key_help();
                true
            }
            "keys" => {
                self.backend.status_message = Some(String::from("usage: /keys"));
                true
            }
            command if PROVIDER_CONFIG_ALIASES.contains(&command) => {
                self.agents_set_provider_config_alias(command, args);
                true
            }
            command if PROVIDER_OWNED_SLASH_COMMANDS.contains(&command) => {
                self.agents_require_advertised_provider_command(command)
            }
            "permissions" => {
                // Compatibility alias: canonical form is `/trust rules ...`.
                self.agents_permissions_command(args);
                true
            }
            "trust" => {
                self.agents_trust_command(args);
                true
            }
            "approval" => {
                // Compatibility alias: canonical form is `/trust approval ...`.
                self.agents_tool_approval_command(args);
                true
            }
            _ => false,
        };
        if handled {
            self.agents_clear_draft();
        }
        handled
    }

    /// Submits the active thread's draft as a prompt turn.
    pub(super) fn submit_prompt(&mut self) {
        let active = self.agents.active_thread_index();
        let active_has_modal = active.is_some_and(|index| {
            self.agents.permission().is_some()
                || self.agents.terminal_attach.is_open()
                || self.agents.elicitation().is_some()
                || self
                    .agents
                    .mode_selection
                    .as_ref()
                    .is_some_and(|prompt| prompt.thread_index == index)
                || self.agents.approval_mode_confirmation.as_ref().is_some_and(|confirmation| {
                    self.agents.threads[index].session_id == confirmation.session_id
                })
                || self
                    .agents
                    .session_deletion_confirmation
                    .as_ref()
                    .is_some_and(|confirmation| confirmation.thread_index == index)
        });
        if active_has_modal || !self.agents.approvals.is_empty() {
            return;
        }
        let draft = active
            .map(|index| self.agents.threads[index].draft.clone())
            .unwrap_or_else(|| self.agents.pending_draft.clone());
        if draft.trim().is_empty() {
            return;
        }
        if self.submit_agents_exit_command(&draft) {
            return;
        }
        if self.submit_agents_local_slash_command(&draft) {
            return;
        }
        let Some(active) = active else {
            self.submit_without_session();
            return;
        };
        if self.agents.pending_external_critic.as_ref().is_some_and(|pending| {
            pending.root_session_id == self.agents.threads[active].session_id
        }) {
            self.backend.status_message = Some(String::from(
                "external rubber duck is running; use /stop to cancel before another root turn",
            ));
            return;
        }
        let (command, args) = split_slash_command(&draft);
        if let Some("mode") = command.as_deref() {
            self.agents.threads[active].draft.clear();
            self.agents.threads[active].draft_cursor = 0;
            self.agents_set_mode(active, &args);
            return;
        }
        let prompt_text = draft.trim_end().to_string();
        if self.agents.threads[active].state == ThreadUiState::Running {
            self.enqueue_agent_follow_up(active, prompt_text);
            return;
        }
        if !matches!(self.agents.threads[active].state, ThreadUiState::Ready) {
            self.agents.error = Some(match self.agents.threads[active].state {
                ThreadUiState::PausedRecoverable => {
                    String::from("a turn is paused and recoverable; use /resume or /discard")
                }
                _ => String::from("agent session is not ready; cannot send prompt"),
            });
            return;
        }
        self.send_ready_agent_prompt(active, prompt_text);
    }

    pub(super) fn send_ready_agent_prompt(&mut self, active: usize, prompt_text: String) {
        let next_context = {
            let thread = &mut self.agents.threads[active];
            thread.draft.clear();
            thread.draft_cursor = 0;
            thread.record_prompt_history(&prompt_text);
            std::mem::take(&mut thread.next_prompt_context_files)
        };
        self.send_agent_prompt(active, prompt_text, next_context);
    }

    pub(super) fn enqueue_agent_follow_up(&mut self, active: usize, prompt_text: String) {
        let Some(queued_count) = self.queue_agent_prompt(active, prompt_text, false) else {
            return;
        };
        self.backend.status_message = Some(format!(
            "follow-up queued ({queued_count}/{AGENT_PROMPT_QUEUE_MAX}); /queue or F8 manages pending prompts, /stop cancels turn and queue, /stop all stops every thread"
        ));
        if let Some(thread) = self.agents.threads.get_mut(active) {
            thread.push_system(format!(
                "queued follow-up {queued_count}/{AGENT_PROMPT_QUEUE_MAX}; runs after the current turn"
            ));
        }
    }

    pub(super) fn queue_agent_prompt(
        &mut self,
        active: usize,
        prompt_text: String,
        priority: bool,
    ) -> Option<usize> {
        let thread = &mut self.agents.threads[active];
        if thread.queued_prompts.len() >= AGENT_PROMPT_QUEUE_MAX {
            self.backend.status_message = Some(format!(
                "queued follow-up limit reached ({AGENT_PROMPT_QUEUE_MAX}); edit or remove entries with /queue"
            ));
            return None;
        }
        let next_prompt_context_files = std::mem::take(&mut thread.next_prompt_context_files);
        thread.draft.clear();
        thread.draft_cursor = 0;
        thread.record_prompt_history(&prompt_text);
        let prompt = QueuedPrompt { text: prompt_text, next_prompt_context_files };
        if priority {
            thread.queued_prompts.push_front(prompt);
        } else {
            thread.queued_prompts.push_back(prompt);
        }
        Some(thread.queued_prompts.len())
    }

    pub(super) fn dispatch_next_queued_prompt(&mut self, active: usize) {
        let Some(queued) = self
            .agents
            .threads
            .get_mut(active)
            .and_then(|thread| thread.queued_prompts.pop_front())
        else {
            return;
        };
        let remaining = self.agents.threads[active].queued_prompts.len();
        self.send_agent_prompt(active, queued.text, queued.next_prompt_context_files);
        self.backend.status_message =
            Some(format!("dispatching queued follow-up ({remaining} remaining)"));
    }

    fn send_agent_prompt(
        &mut self,
        active: usize,
        prompt_text: String,
        next_prompt_context_files: Vec<AgentContextFile>,
    ) {
        let blocks = {
            let thread = &mut self.agents.threads[active];
            let unsent_context = thread.unsent_context_files();
            let blocks = prompt_blocks_with_context(
                &prompt_text,
                &unsent_context,
                &next_prompt_context_files,
            );
            thread.mark_context_files_sent(&unsent_context);
            blocks
        };
        self.send_agent_prompt_blocks(active, prompt_text.clone(), blocks, Some(&prompt_text));
    }

    /// Sends a local workflow prompt without persisting its bounded evidence or rendering it verbatim.
    pub(super) fn send_agent_prompt_blocks(
        &mut self,
        active: usize,
        display_text: String,
        mut blocks: Vec<ContentBlock>,
        persisted_prompt: Option<&str>,
    ) {
        // A new turn settles any steer rows tracked for the previous turn.
        if let Some(thread) = self.agents.threads.get_mut(active) {
            thread.pending_steers.clear();
        }
        // I25: send read-only reference sources once per thread (or when the
        // configured reference set changes) instead of repeating on every turn.
        if let Some(block) = self.reference_prompt_block() {
            let block_text = match &block {
                ContentBlock::Text(text) => Some(text.text.clone()),
                _ => None,
            };
            let should_send = match (
                self.agents.threads.get(active).and_then(|t| t.sent_reference_block.as_ref()),
                block_text.as_ref(),
            ) {
                (Some(sent), Some(current)) => sent != current,
                _ => true,
            };
            if should_send {
                if let (Some(thread), Some(text)) =
                    (self.agents.threads.get_mut(active), block_text)
                {
                    thread.sent_reference_block = Some(text);
                }
                blocks.push(block);
            }
        }
        let persisted_session_id = persisted_prompt
            .and_then(|_| self.agents.threads.get(active))
            .map(|thread| thread.session_id.clone());
        let thread_handle = {
            let thread = &mut self.agents.threads[active];
            thread.state = ThreadUiState::Running;
            thread.turn_started_at = Some(Instant::now());
            thread.active_response_group = None;
            thread.active_response_group_answered = false;
            thread.active_response_message_id = None;
            thread.turn_response_groups.clear();
            thread.clear_block_selection();
            // A user turn ends the load-replay window: streamed chunks for
            // this new turn are live transcript, not a bounded provider
            // replay, and must reach the journal.
            thread.transcript_archive_loaded = false;
            thread.push_message("you", &display_text, MessageRenderKind::User, None, None);
            thread.optimistic_message = Some(thread.transcript.len().saturating_sub(1));
            thread.last_prompt = Some(blocks.clone());
            thread.host.clone()
        };
        match (persisted_session_id.as_deref(), persisted_prompt) {
            (Some(session_id), Some(prompt)) => {
                self.persist_agent_workspace_with_prompt(Some((session_id, Some(prompt))));
            }
            _ => self.persist_agent_workspace(),
        }
        let baseline = self.workspace_baseline_revision();
        let host = self.agents.host.as_ref().expect("host present");
        host.send_prompt(thread_handle, blocks, baseline);
    }

    /// Resumes the paused turn: re-sends the exact prompt blocks that started
    /// it, so the agent continues from its checkpoint.
    pub(super) fn resume_paused_turn(&mut self) {
        let Some(active) = self.agents.active_thread_index() else {
            return;
        };
        let Some(blocks) =
            self.agents.threads[active].pending_recovery.clone().map(|pending| pending.prompt)
        else {
            self.agents.error = Some(String::from("no paused turn to resume"));
            return;
        };
        let baseline = self.workspace_baseline_revision();
        let thread = &mut self.agents.threads[active];
        thread.state = ThreadUiState::Running;
        thread.turn_started_at = Some(Instant::now());
        thread.transcript_archive_loaded = false;
        thread.push_system(String::from("resuming paused turn"));
        let host = self.agents.host.as_ref().expect("host present");
        host.resume_prompt(thread.host.clone(), blocks, baseline);
    }

    /// Discards the paused turn: tells the agent to drop its checkpoint and
    /// returns the thread to ready.
    pub(super) fn discard_paused_turn(&mut self) {
        let Some(active) = self.agents.active_thread_index() else {
            return;
        };
        let Some(session_id) =
            self.agents.threads.get(active).map(|thread| thread.session_id.clone())
        else {
            return;
        };
        let has_pending = self.agents.threads[active].pending_recovery.is_some();
        if !has_pending {
            self.agents.error = Some(String::from("no paused turn to discard"));
            return;
        }
        self.cleanup_session_terminals(&session_id);
        let thread = &mut self.agents.threads[active];
        thread.state = ThreadUiState::Running;
        thread.transcript_archive_loaded = false;
        thread.push_system(String::from("discarding paused turn"));
        let host = self.agents.host.as_ref().expect("host present");
        let blocks = vec![ContentBlock::Text(TextContent::new(String::from("/discard")))];
        host.send_prompt(thread.host.clone(), blocks, None);
    }

    fn submit_without_session(&mut self) {
        if self.agents.pending_workspace_trust.is_some() {
            self.backend.status_message =
                Some(String::from("answer workspace trust first: [y]es / [n]o / [s]ession only"));
            return;
        }
        self.ensure_agents_host();
        let Some(agent_id) = self.default_agent_id() else {
            if self.config.agents.servers.is_empty() {
                self.open_agent_setup_picker();
            } else {
                self.open_agent_server_picker();
            }
            self.backend.status_message = Some(String::from(
                "no agent session yet; pick a detected agent or an ACP registry agent",
            ));
            return;
        };
        if !self
            .agents
            .pending_sessions
            .keys()
            .any(|key| key.agent_id == agent_id && key.session_id.is_none())
        {
            self.start_session(agent_id);
            self.backend.status_message = Some(String::from(
                "starting agent session; prompt will send after session is ready",
            ));
        }
    }
}
