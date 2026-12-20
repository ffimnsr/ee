//! Incremental indexes over an agent thread's transcript.
//!
//! Streaming events arrive one chunk at a time. Re-scanning the full transcript
//! for every message/tool lookup made long turns quadratic, so hot mutations
//! update this index alongside the transcript and lookups stay O(1). Direct
//! transcript mutations (rare: restored journals, tests) invalidate the index
//! by length/revision mismatch and rebuild once on the next access.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashMap};

use super::thread_ui::{AgentThreadUi, MessageRenderKind, ResponseGroupId, TranscriptItem};

const RUBBER_DUCK_NOTICE_PREFIX: &str = "rubber-duck [";

#[derive(Clone)]
pub(crate) enum ItemKey {
    Message {
        kind: MessageRenderKind,
        message_id: Option<String>,
        response_group: Option<ResponseGroupId>,
        rubber_duck: bool,
    },
    ToolCall {
        id: String,
        response_group: ResponseGroupId,
    },
    Notice {
        response_group: Option<ResponseGroupId>,
    },
    System {
        response_group: Option<ResponseGroupId>,
    },
    Other,
}

pub(crate) fn item_key(item: &TranscriptItem) -> ItemKey {
    match item {
        TranscriptItem::Message { nick, kind, message_id, response_group, .. } => {
            ItemKey::Message {
                kind: *kind,
                message_id: message_id.clone(),
                response_group: *response_group,
                rubber_duck: nick == "rubber-duck",
            }
        }
        TranscriptItem::ToolCall { id, response_group, .. } => {
            ItemKey::ToolCall { id: id.clone(), response_group: *response_group }
        }
        TranscriptItem::System { text, response_group, .. }
            if text.starts_with(RUBBER_DUCK_NOTICE_PREFIX) =>
        {
            ItemKey::Notice { response_group: *response_group }
        }
        TranscriptItem::System { response_group, .. } => {
            ItemKey::System { response_group: *response_group }
        }
        _ => ItemKey::Other,
    }
}

#[derive(Default)]
struct GroupIndex {
    /// Every transcript item carrying this group (including assistant/user
    /// messages) for `has_response_group`.
    total: usize,
    /// Items counted by `response_group_ids`: thought messages, tool calls,
    /// and grouped system notices.
    selectable: usize,
    /// Thought messages for `response_group_counts`.
    #[cfg(test)]
    thoughts: usize,
    /// Tool calls for `response_group_counts`.
    #[cfg(test)]
    tools: usize,
    /// Assistant message positions for `assistant_response_text` and
    /// `completed_assistant_response_groups`.
    assistant_positions: BTreeSet<usize>,
}

#[derive(Default)]
struct TranscriptIndexInner {
    valid: bool,
    revision: u64,
    len: usize,
    message_by_group: HashMap<(MessageRenderKind, String, Option<ResponseGroupId>), usize>,
    message_by_id: HashMap<(MessageRenderKind, String), usize>,
    /// All positions for provider-scoped ids so duplicate ids across turns can
    /// be resolved without scanning the transcript.
    message_positions: HashMap<(MessageRenderKind, String), BTreeSet<usize>>,
    last_user_without_id: Option<usize>,
    tool_positions: HashMap<String, usize>,
    groups: BTreeMap<ResponseGroupId, GroupIndex>,
    rubber_duck_group_counts: BTreeMap<ResponseGroupId, usize>,
    rubber_duck_notice: Option<usize>,
}

impl TranscriptIndexInner {
    fn rebuild(&mut self, thread: &AgentThreadUi) {
        self.message_by_group.clear();
        self.message_by_id.clear();
        self.message_positions.clear();
        self.last_user_without_id = None;
        self.tool_positions.clear();
        self.groups.clear();
        self.rubber_duck_group_counts.clear();
        self.rubber_duck_notice = None;
        self.revision = thread.transcript_revision();
        self.len = thread.transcript.len();
        self.valid = true;
        for (index, item) in thread.transcript.iter().enumerate() {
            self.record(index, item);
        }
    }

    fn record(&mut self, index: usize, item: &TranscriptItem) {
        match item_key(item) {
            ItemKey::Message { kind, message_id, response_group, rubber_duck } => {
                if let Some(id) = message_id {
                    self.message_by_id.insert((kind, id.clone()), index);
                    self.message_by_group.insert((kind, id.clone(), response_group), index);
                    self.message_positions.entry((kind, id)).or_default().insert(index);
                } else if kind == MessageRenderKind::User && response_group.is_none() {
                    self.last_user_without_id = Some(index);
                }
                if let Some(group) = response_group {
                    let entry = self.groups.entry(group).or_default();
                    entry.total += 1;
                    match kind {
                        MessageRenderKind::Thought => {
                            entry.selectable += 1;
                            #[cfg(test)]
                            {
                                entry.thoughts += 1;
                            }
                        }
                        MessageRenderKind::Assistant => {
                            entry.assistant_positions.insert(index);
                        }
                        MessageRenderKind::User => {}
                    }
                }
                if rubber_duck && let Some(group) = response_group {
                    *self.rubber_duck_group_counts.entry(group).or_default() += 1;
                }
            }
            ItemKey::ToolCall { id, response_group } => {
                self.tool_positions.insert(id, index);
                let entry = self.groups.entry(response_group).or_default();
                entry.total += 1;
                entry.selectable += 1;
                #[cfg(test)]
                {
                    entry.tools += 1;
                }
            }
            ItemKey::Notice { response_group } => {
                self.rubber_duck_notice = Some(index);
                if let Some(group) = response_group {
                    let entry = self.groups.entry(group).or_default();
                    entry.total += 1;
                    entry.selectable += 1;
                }
            }
            ItemKey::System { response_group } => {
                if let Some(group) = response_group {
                    let entry = self.groups.entry(group).or_default();
                    entry.total += 1;
                    entry.selectable += 1;
                }
            }
            ItemKey::Other => {}
        }
    }

    fn unrecord(&mut self, index: usize, key: ItemKey) {
        match key {
            ItemKey::Message { kind, message_id, response_group, rubber_duck } => {
                if let Some(id) = message_id {
                    let id_key = (kind, id.clone());
                    if self.message_by_id.get(&id_key) == Some(&index) {
                        self.message_by_id.remove(&id_key);
                    }
                    let group_key = (kind, id.clone(), response_group);
                    if self.message_by_group.get(&group_key) == Some(&index) {
                        self.message_by_group.remove(&group_key);
                    }
                    let positions_key = (kind, id);
                    let empty =
                        self.message_positions.get_mut(&positions_key).is_some_and(|positions| {
                            positions.remove(&index);
                            positions.is_empty()
                        });
                    if empty {
                        self.message_positions.remove(&positions_key);
                    }
                } else if kind == MessageRenderKind::User
                    && response_group.is_none()
                    && self.last_user_without_id == Some(index)
                {
                    self.last_user_without_id = None;
                }
                if let Some(group) = response_group {
                    self.remove_group_item(group, |entry| {
                        entry.total = entry.total.saturating_sub(1);
                        match kind {
                            MessageRenderKind::Thought => {
                                entry.selectable = entry.selectable.saturating_sub(1);
                                #[cfg(test)]
                                {
                                    entry.thoughts = entry.thoughts.saturating_sub(1);
                                }
                            }
                            MessageRenderKind::Assistant => {
                                entry.assistant_positions.remove(&index);
                            }
                            MessageRenderKind::User => {}
                        }
                    });
                }
                if rubber_duck
                    && let Some(group) = response_group
                    && let Some(count) = self.rubber_duck_group_counts.get_mut(&group)
                {
                    *count = count.saturating_sub(1);
                    if *count == 0 {
                        self.rubber_duck_group_counts.remove(&group);
                    }
                }
            }
            ItemKey::ToolCall { id, response_group } => {
                if self.tool_positions.get(&id) == Some(&index) {
                    self.tool_positions.remove(&id);
                }
                self.remove_group_item(response_group, |entry| {
                    entry.total = entry.total.saturating_sub(1);
                    entry.selectable = entry.selectable.saturating_sub(1);
                    #[cfg(test)]
                    {
                        entry.tools = entry.tools.saturating_sub(1);
                    }
                });
            }
            ItemKey::Notice { response_group } => {
                if self.rubber_duck_notice == Some(index) {
                    self.rubber_duck_notice = None;
                }
                if let Some(group) = response_group {
                    self.remove_group_item(group, |entry| {
                        entry.total = entry.total.saturating_sub(1);
                        entry.selectable = entry.selectable.saturating_sub(1);
                    });
                }
            }
            ItemKey::System { response_group } => {
                if let Some(group) = response_group {
                    self.remove_group_item(group, |entry| {
                        entry.total = entry.total.saturating_sub(1);
                        entry.selectable = entry.selectable.saturating_sub(1);
                    });
                }
            }
            ItemKey::Other => {}
        }
    }

    fn remove_group_item(&mut self, group: ResponseGroupId, update: impl FnOnce(&mut GroupIndex)) {
        let mut empty = false;
        if let Some(entry) = self.groups.get_mut(&group) {
            update(entry);
            empty = entry.total == 0;
        }
        if empty {
            self.groups.remove(&group);
        }
    }
}

/// Per-thread transcript lookup index. Lazily rebuilt on direct mutations.
#[derive(Default)]
pub(crate) struct TranscriptIndex {
    inner: RefCell<TranscriptIndexInner>,
}

impl std::fmt::Debug for TranscriptIndex {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TranscriptIndex").finish_non_exhaustive()
    }
}

impl TranscriptIndex {
    pub(crate) fn ensure(&self, thread: &AgentThreadUi) {
        let mut inner = self.inner.borrow_mut();
        if !inner.valid
            || inner.revision != thread.transcript_revision()
            || inner.len != thread.transcript.len()
        {
            inner.rebuild(thread);
        }
    }

    pub(crate) fn invalidate(&self) {
        self.inner.borrow_mut().valid = false;
    }

    /// The index owner just mutated an existing item in place without changing
    /// its indexed keys (streaming delta/value update).
    pub(crate) fn note_unchanged(&self, thread: &AgentThreadUi) {
        let mut inner = self.inner.borrow_mut();
        if inner.valid && inner.len == thread.transcript.len() {
            inner.revision = thread.transcript_revision();
        } else {
            inner.valid = false;
        }
    }

    pub(crate) fn note_appended(&self, thread: &AgentThreadUi) {
        let mut inner = self.inner.borrow_mut();
        let len = thread.transcript.len();
        if !inner.valid || inner.len + 1 != len {
            inner.valid = false;
            return;
        }
        if let Some(item) = thread.transcript.get(len - 1) {
            inner.record(len - 1, item);
        }
        inner.len = len;
        inner.revision = thread.transcript_revision();
    }

    /// Update mappings after one existing item's text/id/group changed.
    pub(crate) fn note_item_replaced(
        &self,
        thread: &AgentThreadUi,
        index: usize,
        old_key: ItemKey,
    ) {
        let mut inner = self.inner.borrow_mut();
        if !inner.valid || inner.len != thread.transcript.len() || index >= inner.len {
            inner.valid = false;
            return;
        }
        inner.unrecord(index, old_key);
        if let Some(item) = thread.transcript.get(index) {
            inner.record(index, item);
        }
        inner.revision = thread.transcript_revision();
    }

    pub(crate) fn message_position(
        &self,
        kind: MessageRenderKind,
        message_id: &str,
        response_group: Option<ResponseGroupId>,
    ) -> Option<usize> {
        self.inner
            .borrow()
            .message_by_group
            .get(&(kind, message_id.to_string(), response_group))
            .copied()
    }

    pub(crate) fn message_id_position(
        &self,
        kind: MessageRenderKind,
        message_id: &str,
    ) -> Option<usize> {
        self.inner.borrow().message_by_id.get(&(kind, message_id.to_string())).copied()
    }

    /// First message with duplicate id that belongs to one of the current
    /// turn's response groups, in transcript order.
    pub(crate) fn message_group_in_turn(
        &self,
        transcript: &[TranscriptItem],
        kind: MessageRenderKind,
        message_id: &str,
        turn_groups: &[ResponseGroupId],
    ) -> Option<ResponseGroupId> {
        if turn_groups.is_empty() {
            return None;
        }
        let inner = self.inner.borrow();
        let positions = inner.message_positions.get(&(kind, message_id.to_string()))?;
        for &position in positions {
            if let Some(TranscriptItem::Message {
                kind: existing_kind,
                message_id: Some(existing_id),
                response_group: Some(group),
                ..
            }) = transcript.get(position)
                && *existing_kind == kind
                && existing_id == message_id
                && turn_groups.contains(group)
            {
                return Some(*group);
            }
        }
        None
    }

    pub(crate) fn last_user_without_id(&self) -> Option<usize> {
        self.inner.borrow().last_user_without_id
    }

    pub(crate) fn tool_position(&self, tool_call_id: &str) -> Option<usize> {
        self.inner.borrow().tool_positions.get(tool_call_id).copied()
    }

    /// Group of the indexed tool call at its current transcript position.
    pub(crate) fn tool_group(
        &self,
        transcript: &[TranscriptItem],
        tool_call_id: &str,
    ) -> Option<ResponseGroupId> {
        let inner = self.inner.borrow();
        let &position = inner.tool_positions.get(tool_call_id)?;
        match transcript.get(position) {
            Some(TranscriptItem::ToolCall { id, response_group, .. }) if id == tool_call_id => {
                Some(*response_group)
            }
            _ => None,
        }
    }

    /// Groups contributing to `response_group_ids`, sorted ascending.
    pub(crate) fn response_groups(&self) -> Vec<ResponseGroupId> {
        self.inner
            .borrow()
            .groups
            .iter()
            .filter(|(_, entry)| entry.selectable > 0)
            .map(|(group, _)| *group)
            .collect()
    }

    pub(crate) fn has_response_group(&self, group: ResponseGroupId) -> bool {
        self.inner.borrow().groups.get(&group).is_some_and(|entry| entry.total > 0)
    }

    /// Groups with at least one assistant message, excluding the still-active
    /// (streaming) response group.
    pub(crate) fn completed_assistant_response_groups(
        &self,
        active: Option<ResponseGroupId>,
    ) -> Vec<ResponseGroupId> {
        self.inner
            .borrow()
            .groups
            .iter()
            .filter(|(group, entry)| {
                Some(**group) != active && !entry.assistant_positions.is_empty()
            })
            .map(|(group, _)| *group)
            .collect()
    }

    pub(crate) fn assistant_response_text(
        &self,
        transcript: &[TranscriptItem],
        group: ResponseGroupId,
    ) -> String {
        let inner = self.inner.borrow();
        let Some(entry) = inner.groups.get(&group) else {
            return String::new();
        };
        let mut text = String::new();
        for &position in &entry.assistant_positions {
            if let Some(TranscriptItem::Message {
                text: item_text,
                kind: MessageRenderKind::Assistant,
                response_group: Some(item_group),
                ..
            }) = transcript.get(position)
                && *item_group == group
            {
                text.push_str(item_text);
            }
        }
        text
    }

    #[cfg(test)]
    pub(crate) fn response_group_counts(&self, group: ResponseGroupId) -> (usize, usize) {
        self.inner.borrow().groups.get(&group).map_or((0, 0), |entry| (entry.thoughts, entry.tools))
    }

    pub(crate) fn rubber_duck_groups(&self) -> Vec<ResponseGroupId> {
        self.inner
            .borrow()
            .rubber_duck_group_counts
            .iter()
            .filter(|(_, count)| **count > 0)
            .map(|(group, _)| *group)
            .collect()
    }

    pub(crate) fn rubber_duck_notice(&self) -> Option<usize> {
        self.inner.borrow().rubber_duck_notice
    }
}
