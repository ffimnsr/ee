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
        self.transcript.iter().any(|item| {
            matches!(
                item,
                TranscriptItem::Message {
                    nick,
                    response_group: Some(item_group),
                    ..
                } if *item_group == group && nick == "rubber-duck"
            )
        })
    }

    /// Response groups reachable by keyboard collapse navigation. Rubber-duck
    /// findings carry no reasoning/tool rows, so `response_group_ids` omits
    /// them; without this they would be clickable but not selectable.
    pub(crate) fn selectable_response_group_ids(&self) -> Vec<ResponseGroupId> {
        let mut groups = self.response_group_ids();
        for item in &self.transcript {
            if let TranscriptItem::Message { nick, response_group: Some(group), .. } = item
                && nick == "rubber-duck"
                && !groups.contains(group)
            {
                groups.push(*group);
            }
        }
        groups.sort_unstable();
        groups
    }

    /// Replaces the latest rubber-duck notice, or appends one when no notice
    /// exists (for example a critic restored from persisted pending state).
    pub(crate) fn set_rubber_duck_notice(&mut self, text: impl Into<String>) {
        let text = text.into();
        self.last_scroll_max.set(None);
        let existing_index = self.transcript.iter().rposition(|item| {
            matches!(
                item,
                TranscriptItem::System { text, .. }
                    if text.starts_with(RUBBER_DUCK_NOTICE_PREFIX)
            )
        });
        if let Some(index) = existing_index
            && let Some(TranscriptItem::System { text: existing, .. }) =
                self.transcript.get_mut(index)
        {
            *existing = text;
            self.mark_transcript_item_changed(index);
            return;
        }
        self.push_system(text);
    }
}
