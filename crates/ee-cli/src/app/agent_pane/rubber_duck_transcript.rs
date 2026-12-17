//! Transcript presentation for external rubber-duck critique.
//!
//! Findings get their own collapsible response group, and live critic progress
//! updates the running notice in place instead of appending one row per event.

use super::super::*;

/// Prefix shared by the running, progress, and completion notice.
const RUBBER_DUCK_NOTICE_PREFIX: &str = "rubber-duck [";

impl AgentThreadUi {
    /// Appends verified findings as an assistant message inside a dedicated
    /// response group. The group is independent of the current turn, so turn
    /// completion never collapses it behind the user's back.
    pub(crate) fn push_rubber_duck_findings(&mut self, text: &str) -> ResponseGroupId {
        let group = self.next_response_group;
        self.next_response_group += 1;
        self.push_message(
            "rubber-duck",
            text,
            MessageRenderKind::Assistant,
            Some(String::from("rubber-duck-findings")),
            Some(group),
        );
        self.selected_response_group = Some(group);
        self.clear_block_selection();
        group
    }

    /// Whether any message in the group is a rubber-duck findings block.
    pub(crate) fn is_rubber_duck_group(&self, group: ResponseGroupId) -> bool {
        self.transcript_index.ensure(self);
        self.transcript_index.is_rubber_duck_group(group)
    }

    /// Response groups reachable by keyboard collapse navigation. Rubber-duck
    /// findings carry no reasoning/tool rows, so `response_group_ids` omits
    /// them; without this they would be clickable but not selectable.
    pub(crate) fn selectable_response_group_ids(&self) -> Vec<ResponseGroupId> {
        let response_groups = self.response_group_ids();
        self.transcript_index.ensure(self);
        let rubber_duck = self.transcript_index.rubber_duck_groups();
        // Both lists are sorted; merge-deduplicate in O(groups) instead of
        // sorting the union on every keyboard selection.
        let mut groups = Vec::with_capacity(response_groups.len() + rubber_duck.len());
        let (mut left, mut right) = (0usize, 0usize);
        while left < response_groups.len() || right < rubber_duck.len() {
            let next = match (response_groups.get(left), rubber_duck.get(right)) {
                (Some(a), Some(b)) => {
                    if a <= b {
                        left += 1;
                        *a
                    } else {
                        right += 1;
                        *b
                    }
                }
                (Some(a), None) => {
                    left += 1;
                    *a
                }
                (None, Some(b)) => {
                    right += 1;
                    *b
                }
                (None, None) => break,
            };
            if groups.last() != Some(&next) {
                groups.push(next);
            }
        }
        groups
    }

    /// Replaces the latest rubber-duck notice, or appends one when no notice
    /// exists (for example a critic restored from persisted pending state).
    pub(crate) fn set_rubber_duck_notice(&mut self, text: impl Into<String>) {
        let text = text.into();
        self.last_scroll_max.set(None);
        self.transcript_index.ensure(self);
        let existing_index = self.transcript_index.rubber_duck_notice().filter(|index| {
            matches!(
                self.transcript.get(*index),
                Some(TranscriptItem::System { text, .. })
                    if text.starts_with(RUBBER_DUCK_NOTICE_PREFIX)
            )
        });
        if let Some(index) = existing_index
            && let Some(TranscriptItem::System { text: existing, .. }) =
                self.transcript.get_mut(index)
        {
            *existing = text;
            let keeps_notice = existing.starts_with(RUBBER_DUCK_NOTICE_PREFIX);
            self.mark_transcript_item_changed(index);
            if keeps_notice {
                self.transcript_index.note_unchanged(self);
            } else {
                self.transcript_index.invalidate();
            }
            return;
        }
        self.push_system(text);
    }
}
