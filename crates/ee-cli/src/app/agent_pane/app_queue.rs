//! `impl App`: prompt queue picker/modal and `/queue` management commands.

use super::super::*;
use super::thread_ui::ThreadUiState;

use crate::picker::{PickerItem, PickerKind, PickerState};

/// Choice-index tag marking a `pending_steers` row in the queue picker.
/// Follow-up queue indices stay below this bit.
const STEER_CHOICE_TAG: usize = 1 << (usize::BITS - 3);
/// Maximum characters of a queued prompt shown in one picker row.
const QUEUE_PREVIEW_CHARS: usize = 96;

impl App {
    /// `/queue` and `/queue list` open the prompt-queue modal; the other
    /// management subcommands edit the active thread's queued follow-ups.
    pub(super) fn agents_queue_command(&mut self, args: &str) {
        let Some(active) = self.agents.active_thread_index() else {
            self.backend.status_message = Some(String::from("no active agent session"));
            return;
        };
        let mut parts = args.splitn(3, char::is_whitespace);
        let head = parts.next().unwrap_or_default();
        let second = parts.next();
        let third = parts.next();
        if matches!(head, "" | "list") && second.is_none() && third.is_none() {
            self.agents_open_queue_picker();
            return;
        }
        match (head, second, third) {
            ("remove", Some(raw_index), None) => match raw_index.parse::<usize>() {
                Ok(index)
                    if index > 0 && index <= self.agents.threads[active].queued_prompts.len() =>
                {
                    self.agents.threads[active].queued_prompts.remove(index - 1);
                    self.backend.status_message = Some(format!("queued follow-up {index} removed"));
                }
                _ => self.backend.status_message = Some(String::from("usage: /queue remove <N>")),
            },
            ("edit", Some(raw_index), Some(text)) if !text.trim().is_empty() => {
                match raw_index.parse::<usize>() {
                    Ok(index)
                        if index > 0
                            && index <= self.agents.threads[active].queued_prompts.len() =>
                    {
                        self.agents.threads[active].queued_prompts[index - 1].text =
                            text.trim_end().to_string();
                        self.backend.status_message =
                            Some(format!("queued follow-up {index} updated"));
                    }
                    _ => {
                        self.backend.status_message =
                            Some(String::from("usage: /queue edit <N> <prompt>"))
                    }
                }
            }
            ("move", Some(raw_index), Some(raw_target)) => {
                let parsed = raw_index.parse::<usize>().ok();
                let target = raw_target.trim().parse::<usize>().ok();
                let len = self.agents.threads[active].queued_prompts.len();
                match (parsed, target) {
                    (Some(index), Some(target))
                        if index > 0 && index <= len && target > 0 && target <= len =>
                    {
                        let prompt = self.agents.threads[active]
                            .queued_prompts
                            .remove(index - 1)
                            .expect("validated queue index");
                        self.agents.threads[active].queued_prompts.insert(target - 1, prompt);
                        self.backend.status_message =
                            Some(format!("queued follow-up {index} moved to {target}"));
                    }
                    _ => {
                        self.backend.status_message =
                            Some(String::from("usage: /queue move <N> <position>"))
                    }
                }
            }
            ("clear", None, None) => {
                let count = self.agents.threads[active].queued_prompts.len();
                self.agents.threads[active].queued_prompts.clear();
                self.backend.status_message = Some(format!("cleared {count} queued follow-ups"));
            }
            _ => {
                self.backend.status_message = Some(String::from(
                    "usage: /queue <message> | /queue [list|edit <N> <prompt>|move <N> <position>|remove <N>|clear]",
                ));
            }
        }
    }

    /// Opens the prompt-queue modal for the active thread, listing pending
    /// steer deliveries first and queued follow-ups after them.
    pub(super) fn agents_open_queue_picker(&mut self) {
        let items = self.agents_queue_picker_items();
        if items.is_empty() {
            self.backend.status_message =
                Some(String::from("prompt queue: empty (no queued follow-ups or pending steers)"));
            return;
        }
        self.open_picker(PickerState::new_agent_queue(items));
        self.backend.status_message = Some(String::from(
            "prompt queue: Enter/Delete cancels selected queued follow-up · Esc closes",
        ));
    }

    /// Builds the queue picker rows from the active thread's pending steers
    /// and queued follow-ups. Every row is marked with its queue kind and
    /// whether it is still waiting for the agent.
    fn agents_queue_picker_items(&self) -> Vec<PickerItem> {
        let Some(active) = self.agents.active_thread_index() else {
            return Vec::new();
        };
        let Some(thread) = self.agents.threads.get(active) else {
            return Vec::new();
        };
        let secrets = self.agents_secret_values();
        let mut items = Vec::new();
        let steer_total = thread.pending_steers.len();
        for (index, steer) in thread.pending_steers.iter().enumerate() {
            let preview = queue_prompt_preview(&steer.text, &secrets);
            let mut detail = format!(
                "steer {}/{} · queued for running turn · not yet delivered to agent",
                index + 1,
                steer_total
            );
            if steer.context_snapshots > 0 {
                detail.push_str(&format!(" · {} context snapshot(s)", steer.context_snapshots));
            }
            items.push(PickerItem {
                label: format!("steer · {preview}"),
                detail: Some(detail),
                path: None,
                buf_id: None,
                line: None,
                col: None,
                choice_index: Some(STEER_CHOICE_TAG | index),
            });
        }
        let follow_total = thread.queued_prompts.len();
        for (index, prompt) in thread.queued_prompts.iter().enumerate() {
            let preview = queue_prompt_preview(&prompt.text, &secrets);
            let mut detail = format!(
                "follow-up {}/{} · queued after current turn · not yet sent to agent",
                index + 1,
                follow_total
            );
            let snapshots = prompt.next_prompt_context_files.len();
            if snapshots > 0 {
                detail.push_str(&format!(" · {snapshots} context snapshot(s)"));
            }
            items.push(PickerItem {
                label: format!("queued · {preview}"),
                detail: Some(detail),
                path: None,
                buf_id: None,
                line: None,
                col: None,
                choice_index: Some(index),
            });
        }
        items
    }

    /// Confirms the selected prompt-queue row: cancels that queued follow-up
    /// while leaving every other queued message untouched. Steer rows already
    /// attached to the running turn are marked non-cancellable individually.
    pub(crate) fn agents_queue_picker_confirm_selected(&mut self) {
        let Some(picker) = self.picker.as_ref() else {
            return;
        };
        if picker.kind != PickerKind::AgentQueue {
            return;
        }
        let choice = picker.selected_item().and_then(|item| item.choice_index);
        let query = picker.query.clone();
        let selected = picker.selected;
        self.agents_queue_picker_cancel_choice(choice, &query, selected);
    }

    fn agents_queue_picker_cancel_choice(
        &mut self,
        choice: Option<usize>,
        query: &str,
        selected: usize,
    ) {
        let Some(choice) = choice else {
            return;
        };
        if choice & STEER_CHOICE_TAG != 0 {
            self.backend.status_message = Some(String::from(
                "steer message is already queued in the running turn; use /stop to cancel the turn",
            ));
            return;
        }
        let Some(active) = self.agents.active_thread_index() else {
            self.picker = None;
            return;
        };
        let Some(thread) = self.agents.threads.get_mut(active) else {
            self.picker = None;
            return;
        };
        if choice >= thread.queued_prompts.len() {
            self.picker = None;
            return;
        }
        let _removed = thread.queued_prompts.remove(choice);
        let remaining = thread.queued_prompts.len();
        let steers = thread.pending_steers.len();
        self.agents_refresh_queue_picker(query, selected);
        self.backend.status_message = Some(if self.picker.is_some() {
            format!("queued follow-up cancelled ({remaining} queued, {steers} steer pending)")
        } else {
            String::from("queued follow-up cancelled; prompt queue is empty")
        });
    }

    fn agents_refresh_queue_picker(&mut self, query: &str, selected: usize) {
        let items = self.agents_queue_picker_items();
        if items.is_empty() {
            self.picker = None;
            return;
        }
        let mut picker = PickerState::new_agent_queue(items);
        for ch in query.chars() {
            picker.push_char(ch);
        }
        if !picker.filtered.is_empty() {
            picker.selected = selected.min(picker.filtered.len() - 1);
        }
        self.open_picker(picker);
    }

    /// Drops pending-steer rows once their turn settles without starting a
    /// new turn. Called from the main pump after host events are applied.
    pub(super) fn agents_prune_settled_pending_steers(&mut self) {
        for thread in &mut self.agents.threads {
            if thread.pending_steers.is_empty() {
                continue;
            }
            if matches!(
                thread.state,
                ThreadUiState::Ready
                    | ThreadUiState::PausedRecoverable
                    | ThreadUiState::Failed
                    | ThreadUiState::Closed
            ) {
                thread.pending_steers.clear();
            }
        }
    }
}

fn queue_prompt_preview(text: &str, secrets: &[String]) -> String {
    let redacted = ee_agent_host::redact::redact_secret_values(text, secrets);
    let collapsed = redacted.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut chars = collapsed.chars();
    let preview: String = chars.by_ref().take(QUEUE_PREVIEW_CHARS).collect();
    if preview.is_empty() {
        String::from("(empty prompt)")
    } else if chars.next().is_some() {
        format!("{preview}…")
    } else {
        preview
    }
}
