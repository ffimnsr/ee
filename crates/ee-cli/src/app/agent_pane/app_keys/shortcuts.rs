//! `impl App`: agent-pane Ctrl shortcuts and explicit `mode = "agent"`
//! keymap dispatch.

use super::*;

impl App {
    /// Dispatches explicit `mode = "agent"` keymap actions before built-in
    /// composer keys. Other editor actions never leak into Agents TUI.
    pub(crate) fn handle_agent_keybinding_action(&mut self, action: crate::keymap::Action) -> bool {
        match action {
            crate::keymap::Action::AgentHistoryPrevious => self.agents_navigate_prompt_history(-1),
            crate::keymap::Action::AgentHistoryNext => self.agents_navigate_prompt_history(1),
            crate::keymap::Action::AgentHistorySearchReverse => {
                self.agents_reverse_prompt_history_search()
            }
            crate::keymap::Action::AgentDraftStash => self.agents_stash_draft(),
            crate::keymap::Action::AgentDraftRestore => self.agents_restore_draft(),
            crate::keymap::Action::AgentDraftExternalEdit => self.request_agent_external_editor(),
            crate::keymap::Action::AgentToggleTranscriptDetails => {
                self.agents_set_transcript_detail("toggle")
            }
            crate::keymap::Action::AgentToggleTranscriptRaw => {
                self.agents_transcript_command("toggle")
            }
            crate::keymap::Action::AgentForkSelectedResponse => {
                self.agents_fork_selected_response()
            }
            crate::keymap::Action::AgentQueuePicker => {
                if self.agents_picker_shortcut_blocked() {
                    return false;
                }
                self.agents_open_queue_picker();
            }
            crate::keymap::Action::FilePickerInCurrentDirectory => {
                if self.agents_picker_shortcut_blocked() {
                    return false;
                }
                self.open_file_picker_in_current_directory();
            }
            crate::keymap::Action::ToggleAgentsPane => {
                if self.agents_modal_blocked() {
                    return false;
                }
                self.agents_toggle_focus();
            }
            _ => return false,
        }
        true
    }

    /// Whether a picker shortcut must yield to an active agents modal or MCP
    /// browse picker.
    fn agents_picker_shortcut_blocked(&self) -> bool {
        self.agents_modal_blocked() || self.agents_browse_picker_active()
    }

    /// Whether an MCP browse picker currently owns agent-pane keys.
    pub(super) fn agents_browse_picker_active(&self) -> bool {
        self.agents.mcp.browse.as_ref().is_some_and(|browse| {
            browse.loading || !browse.items.is_empty() || browse.error.is_some()
        })
    }

    /// Handles built-in Ctrl-character shortcuts in the agents composer.
    pub(super) fn agents_handle_control_char_shortcut(&mut self, key: KeyEvent, c: char) {
        match c {
            '>' => self.agents_switch_thread(1),
            '<' => self.agents_switch_thread(-1),
            '.' if key.modifiers.contains(KeyModifiers::SHIFT) => {
                self.agents_switch_thread(1);
            }
            ',' if key.modifiers.contains(KeyModifiers::SHIFT) => {
                self.agents_switch_thread(-1);
            }
            't' => self.open_agents_thread_picker(),
            'g' => self.agents_toggle_plan(),
            // Terminals that send Ctrl+Backspace as Ctrl+H.
            'h' => self.agents_draft_delete_word(),
            // Readline-style word delete; same action as insert-mode Ctrl-W.
            'w' => self.agents_draft_delete_word(),
            'r' | 'R'
                if c == 'R'
                    || key.modifiers.contains(KeyModifiers::SHIFT)
                    || self
                        .agents
                        .active_thread_index()
                        .and_then(|index| self.agents.threads.get(index))
                        .is_some_and(|thread| thread.selected_response_group.is_some()) =>
            {
                self.agents_toggle_selected_response_group()
            }
            'r' => self.agents_reverse_prompt_history_search(),
            'e' | 'E' if c == 'E' || key.modifiers.contains(KeyModifiers::SHIFT) => {
                self.request_agent_external_editor()
            }
            'e' => self.agents_toggle_selected_tool_details(),
            's' => self.agents_stash_draft(),
            'o' => self.agents_restore_draft(),
            'u' => self.agents_clear_draft(),
            'y' => self.agents_copy_selection(),
            _ => {}
        }
    }

    /// Toggles the active thread's plan modal (Ctrl-G).
    fn agents_toggle_plan(&mut self) {
        if let Some(active) = self.agents.active_thread_index() {
            let thread = &mut self.agents.threads[active];
            if !thread.current_plan.is_empty() {
                thread.plan_modal_open = !thread.plan_modal_open;
            }
        }
    }

    /// Leaves agents focus for the editor, closing a full-screen pane and
    /// keeping split layouts visible.
    pub(crate) fn agents_switch_to_editor(&mut self) {
        if self.agents_focused() {
            self.agents_toggle_focus();
        }
    }

    fn agents_reverse_prompt_history_search(&mut self) {
        let Some(active) = self.agents.active_thread_index() else {
            return;
        };
        let thread = &mut self.agents.threads[active];
        let query = thread.draft.clone();
        let upper_bound = thread.prompt_history_cursor.unwrap_or(thread.prompt_history.len());
        let found = thread.prompt_history[..upper_bound]
            .iter()
            .rposition(|entry| query.is_empty() || entry.contains(&query));
        match found {
            Some(index) => {
                if thread.prompt_history_cursor.is_none() {
                    thread.prompt_history_restore_draft = Some(query);
                }
                thread.prompt_history_cursor = Some(index);
                thread.draft = thread.prompt_history[index].clone();
                thread.draft_cursor_to_end();
                self.backend.status_message =
                    Some(format!("history search: {}/{}", index + 1, thread.prompt_history.len()));
            }
            None => {
                self.backend.status_message = Some(String::from("no earlier prompt-history match"))
            }
        }
    }
}
