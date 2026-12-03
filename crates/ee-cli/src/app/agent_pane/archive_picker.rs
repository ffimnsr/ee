//! `/archive` session picker: open and archived sessions in one modal.

use super::super::*;
use super::format::thread_state_label;

impl App {
    /// `/archive` — modal list of every open and archived session. Choosing an
    /// open session focuses it; choosing an archived one restores it.
    pub(super) fn open_agent_archive_picker(&mut self) {
        let mut items = Vec::new();
        for (index, thread) in self.agents.threads.iter().enumerate() {
            items.push(crate::picker::PickerItem {
                label: thread.display_name.clone(),
                detail: Some(format!(
                    "open · agent:{} · {} · session:{}",
                    thread.agent_id,
                    thread_state_label(thread.state),
                    thread.session_id
                )),
                path: None,
                buf_id: None,
                line: None,
                col: None,
                choice_index: Some(index),
            });
        }
        for (offset, thread) in self.agents.archived_threads.iter().enumerate() {
            items.push(crate::picker::PickerItem {
                label: thread.display_name.clone(),
                detail: Some(format!("archived · session:{}", thread.session_id)),
                path: None,
                buf_id: None,
                line: None,
                col: None,
                choice_index: Some(crate::picker::AGENT_ARCHIVE_CHOICE_TAG | offset),
            });
        }
        let archived_in_memory = self.agents.archived_threads.len();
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
        for (offset, position) in visible.iter().copied().enumerate() {
            let record = &self.agents.archived_persisted[position];
            items.push(crate::picker::PickerItem {
                label: record.session_name.clone().unwrap_or_else(|| record.session_id.clone()),
                detail: Some(format!("archived · session:{}", record.session_id)),
                path: None,
                buf_id: None,
                line: None,
                col: None,
                choice_index: Some(
                    crate::picker::AGENT_ARCHIVE_CHOICE_TAG | (archived_in_memory + offset),
                ),
            });
        }
        if items.is_empty() {
            self.backend.status_message = Some(String::from("no sessions"));
            return;
        }
        self.open_picker(crate::picker::PickerState::new_agent_archive(items));
    }
}
