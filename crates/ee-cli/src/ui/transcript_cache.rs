//! Memoized transcript rendering for the agents pane.
//!
//! The renderer is called on every draw. Re-parsing every assistant message's
//! markdown and wrapping every tool detail on each frame turns long live
//! sessions quadratic; one oversized tool result can block the event loop for
//! minutes. This cache keeps the flattened transcript's backing segments for
//! unchanged content and view state, and reuses per-item lines while a turn is
//! streaming. Transcript mutations carry an incremental revision so unchanged
//! frames never re-hash or re-walk the transcript.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::rc::Rc;
use std::time::{Instant, SystemTime};

use ratatui::text::Line;

use crate::app::{
    AgentThreadUi, App, MessageRenderKind, ResponseGroupId, TranscriptChange, TranscriptItem,
};
use ee_agent_host::events::TurnMetrics;

use super::agents_pane::TranscriptRowInfo;
use super::agents_transcript::{AgentTranscriptRender, render_agent_transcript_uncached};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) struct ItemCacheKey {
    width: usize,
    show_tool_detail: bool,
    content_hash: u64,
}

pub(super) struct RenderedItem {
    pub(super) lines: Vec<Line<'static>>,
    pub(super) info: Vec<TranscriptRowInfo>,
}

#[derive(Default)]
pub(super) struct ItemRenderCache {
    entries: HashMap<ItemCacheKey, Rc<RenderedItem>>,
    #[cfg(test)]
    misses: u64,
}

impl ItemRenderCache {
    /// Bound retained streaming item snapshots when incremental updates skip
    /// the full-transcript prune pass.
    const MAX_INCREMENTAL_ENTRIES: usize = 2048;

    pub(super) fn render_item(
        &mut self,
        width: usize,
        show_tool_detail: bool,
        content_hash: u64,
        used: &mut Vec<ItemCacheKey>,
        render: impl FnOnce() -> RenderedItem,
    ) -> Rc<RenderedItem> {
        let key = ItemCacheKey { width, show_tool_detail, content_hash };
        used.push(key);
        if let Some(hit) = self.entries.get(&key) {
            return Rc::clone(hit);
        }
        if self.entries.len() >= Self::MAX_INCREMENTAL_ENTRIES && !self.entries.contains_key(&key) {
            self.entries.clear();
        }
        let rendered = Rc::new(render());
        self.entries.insert(key, Rc::clone(&rendered));
        #[cfg(test)]
        {
            self.misses += 1;
        }
        rendered
    }

    fn prune(&mut self, used: &[ItemCacheKey]) {
        let used: HashSet<ItemCacheKey> = used.iter().copied().collect();
        self.entries.retain(|key, _| used.contains(key));
    }
}

/// Borrowed per-render inputs shared by full and incremental transcript
/// rendering without a long argument list.
pub(super) struct TranscriptRenderInputs<'a> {
    pub(super) item_hashes: &'a [u64],
    pub(super) group_meta: &'a BTreeMap<ResponseGroupId, ResponseGroupRenderMeta>,
    pub(super) item_cache: &'a mut ItemRenderCache,
    pub(super) used_keys: &'a mut Vec<ItemCacheKey>,
}

/// Derived response-group header metadata (counts and changed paths).
#[derive(Default)]
pub(super) struct ResponseGroupRenderMeta {
    thoughts: usize,
    tools: usize,
    /// `item index -> changed paths`, kept sorted by transcript order.
    path_entries: BTreeMap<usize, Vec<String>>,
    validation_tools: usize,
    summary: RefCell<Option<String>>,
    summary_dirty: Cell<bool>,
}

impl ResponseGroupRenderMeta {
    pub(super) fn counts(&self) -> (usize, usize) {
        (self.thoughts, self.tools)
    }

    pub(super) fn is_post_write_validation(&self) -> bool {
        self.validation_tools > 0
    }

    pub(super) fn change_summary(&self) -> Option<String> {
        if !self.summary_dirty.get() {
            return self.summary.borrow().clone();
        }
        let mut paths: Vec<&str> = Vec::new();
        let mut seen = HashSet::new();
        for path in self.path_entries.values().flatten() {
            if seen.insert(path.as_str()) {
                paths.push(path.as_str());
            }
        }
        let summary = if paths.is_empty() {
            None
        } else {
            let overflow = paths.len().saturating_sub(4);
            let mut summary = format!(
                "changes: {}",
                paths.iter().take(4).copied().collect::<Vec<_>>().join(", ")
            );
            if overflow > 0 {
                summary.push_str(&format!(" +{overflow}"));
            }
            Some(summary)
        };
        *self.summary.borrow_mut() = summary.clone();
        self.summary_dirty.set(false);
        summary
    }
}

#[derive(Default)]
struct ItemMeta {
    group: Option<ResponseGroupId>,
    thought: bool,
    tool: bool,
    post_write_validation: bool,
    paths: Vec<String>,
}

fn detail_change_paths(detail: &str) -> Vec<String> {
    let mut paths = Vec::new();
    let mut seen = HashSet::new();
    for part in detail.split(" · ") {
        let path = part
            .strip_prefix("content: diff: new file ")
            .or_else(|| part.strip_prefix("content: diff: "));
        if let Some(path) = path.filter(|path| !path.is_empty())
            && seen.insert(path)
        {
            paths.push(path.to_string());
        }
    }
    paths
}

fn item_meta(item: &TranscriptItem) -> ItemMeta {
    match item {
        TranscriptItem::Message {
            kind: MessageRenderKind::Thought,
            response_group: Some(group),
            ..
        } => ItemMeta {
            group: Some(*group),
            thought: true,
            tool: false,
            post_write_validation: false,
            paths: Vec::new(),
        },
        TranscriptItem::ToolCall { id, detail, response_group, .. } => ItemMeta {
            group: Some(*response_group),
            thought: false,
            tool: true,
            post_write_validation: id
                .starts_with(ee_agent_orchestrator::VALIDATION_TOOL_CALL_PREFIX),
            paths: detail_change_paths(detail),
        },
        _ => ItemMeta::default(),
    }
}

/// Incremental per-transcript metadata used by both the cache key and renderer.
#[derive(Default)]
struct TranscriptDataCache {
    thread_index: usize,
    session_id: String,
    transcript_pointer: usize,
    revision: u64,
    len: usize,
    item_hashes: Vec<u64>,
    item_metas: Vec<ItemMeta>,
    groups: BTreeMap<ResponseGroupId, ResponseGroupRenderMeta>,
}

/// Change applied to the incremental transcript metadata since the render
/// cache last reconciled.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum TranscriptDelta {
    Unchanged,
    Appended { old_len: usize },
    Item { index: usize, old_group: Option<ResponseGroupId> },
    Rebuilt,
}

impl TranscriptDataCache {
    fn reconcile(&mut self, thread: &AgentThreadUi) -> TranscriptDelta {
        let revision = thread.transcript_revision();
        let len = thread.transcript.len();
        let pointer = thread.transcript.as_ptr() as usize;
        let different_thread =
            self.thread_index != thread.index || self.session_id != thread.session_id;
        let different_buffer =
            self.revision == revision && self.len == len && self.transcript_pointer != pointer;
        if different_thread || different_buffer {
            self.thread_index = thread.index;
            self.session_id = thread.session_id.clone();
            let _ = thread.take_transcript_change();
            self.rebuild(thread);
            self.transcript_pointer = pointer;
            self.revision = revision;
            self.len = len;
            return TranscriptDelta::Rebuilt;
        }
        if self.revision == revision && self.len == len {
            return TranscriptDelta::Unchanged;
        }
        let change = thread.take_transcript_change();
        let old_len = self.len;
        if len > old_len
            && old_len == self.item_hashes.len()
            && matches!(change, TranscriptChange::Clean | TranscriptChange::Append)
        {
            for (index, item) in thread.transcript.iter().enumerate().skip(old_len) {
                let meta = item_meta(item);
                self.item_hashes.push(hash_transcript_item(item));
                self.add_contribution(index, &meta);
                self.item_metas.push(meta);
            }
            self.revision = revision;
            self.len = len;
            self.transcript_pointer = pointer;
            return TranscriptDelta::Appended { old_len };
        }
        if len == old_len
            && let TranscriptChange::Item(index) = change
            && index < len
        {
            let old_meta = std::mem::take(&mut self.item_metas[index]);
            let old_group = old_meta.group;
            self.remove_contribution(index, &old_meta);
            let item = &thread.transcript[index];
            let meta = item_meta(item);
            self.item_hashes[index] = hash_transcript_item(item);
            self.add_contribution(index, &meta);
            self.item_metas[index] = meta;
            self.transcript_pointer = pointer;
            self.revision = revision;
            self.len = len;
            return TranscriptDelta::Item { index, old_group };
        }
        self.thread_index = thread.index;
        self.session_id = thread.session_id.clone();
        self.rebuild(thread);
        self.transcript_pointer = pointer;
        self.revision = revision;
        self.len = len;
        TranscriptDelta::Rebuilt
    }

    fn rebuild(&mut self, thread: &AgentThreadUi) {
        self.item_hashes.clear();
        self.item_metas.clear();
        self.groups.clear();
        for (index, item) in thread.transcript.iter().enumerate() {
            let meta = item_meta(item);
            self.item_hashes.push(hash_transcript_item(item));
            self.add_contribution(index, &meta);
            self.item_metas.push(meta);
        }
    }

    fn add_contribution(&mut self, index: usize, meta: &ItemMeta) {
        let Some(group) = meta.group else {
            return;
        };
        let entry = self.groups.entry(group).or_default();
        if meta.thought {
            entry.thoughts += 1;
        }
        if meta.tool {
            entry.tools += 1;
        }
        if meta.post_write_validation {
            entry.validation_tools += 1;
        }
        if !meta.paths.is_empty() {
            entry.path_entries.insert(index, meta.paths.clone());
            entry.summary_dirty.set(true);
        }
    }

    fn remove_contribution(&mut self, index: usize, meta: &ItemMeta) {
        let Some(group) = meta.group else {
            return;
        };
        let mut empty = false;
        if let Some(entry) = self.groups.get_mut(&group) {
            if meta.thought {
                entry.thoughts = entry.thoughts.saturating_sub(1);
            }
            if meta.tool {
                entry.tools = entry.tools.saturating_sub(1);
            }
            if meta.post_write_validation {
                entry.validation_tools = entry.validation_tools.saturating_sub(1);
            }
            if !meta.paths.is_empty() {
                entry.path_entries.remove(&index);
                entry.summary_dirty.set(true);
            }
            empty = entry.thoughts == 0
                && entry.tools == 0
                && entry.validation_tools == 0
                && entry.path_entries.is_empty();
        }
        if empty {
            self.groups.remove(&group);
        }
    }
}

struct TranscriptRenderKey {
    width: usize,
    thread_index: usize,
    session_id: String,
    show_thoughts: bool,
    transcript_raw: bool,
    transcript_detail: bool,
    selected_response_group: Option<ResponseGroupId>,
    selected_final_response: Option<ResponseGroupId>,
    collapsed_response_groups: BTreeSet<ResponseGroupId>,
    expanded_tool_details: BTreeSet<ResponseGroupId>,
    tool_detail_overrides: BTreeMap<ResponseGroupId, BTreeMap<String, bool>>,
    turn_metrics: BTreeMap<ResponseGroupId, TurnMetrics>,
    active_response_group: Option<ResponseGroupId>,
    turn_started_at: Option<Instant>,
    transcript_revision: u64,
    transcript_len: usize,
}

impl TranscriptRenderKey {
    fn new(app: &App, thread: &AgentThreadUi, width: usize) -> Self {
        Self {
            width,
            thread_index: thread.index,
            session_id: thread.session_id.clone(),
            show_thoughts: app.agents.show_thoughts,
            transcript_raw: thread.transcript_raw,
            transcript_detail: thread.transcript_detail,
            selected_response_group: thread.selected_response_group,
            selected_final_response: thread.selected_final_response(),
            collapsed_response_groups: thread.collapsed_response_groups.clone(),
            expanded_tool_details: thread.expanded_tool_details.clone(),
            tool_detail_overrides: thread.tool_detail_overrides.clone(),
            turn_metrics: thread.turn_metrics.clone(),
            active_response_group: thread.active_response_group,
            turn_started_at: thread.turn_started_at,
            transcript_revision: thread.transcript_revision(),
            transcript_len: thread.transcript.len(),
        }
    }

    /// Compares the current view state without cloning any collections. Only a
    /// real cache miss builds a new owned key snapshot.
    fn matches_view(&self, app: &App, thread: &AgentThreadUi, width: usize) -> bool {
        self.width == width
            && self.thread_index == thread.index
            && self.session_id == thread.session_id
            && self.show_thoughts == app.agents.show_thoughts
            && self.transcript_raw == thread.transcript_raw
            && self.transcript_detail == thread.transcript_detail
            && self.selected_response_group == thread.selected_response_group
            && self.selected_final_response == thread.selected_final_response()
            && self.collapsed_response_groups == thread.collapsed_response_groups
            && self.expanded_tool_details == thread.expanded_tool_details
            && self.tool_detail_overrides == thread.tool_detail_overrides
            && self.turn_metrics == thread.turn_metrics
            && self.active_response_group == thread.active_response_group
            && self.turn_started_at == thread.turn_started_at
    }

    fn matches_transcript(&self, thread: &AgentThreadUi) -> bool {
        self.transcript_revision == thread.transcript_revision()
            && self.transcript_len == thread.transcript.len()
    }

    fn update_transcript(&mut self, thread: &AgentThreadUi) {
        self.transcript_revision = thread.transcript_revision();
        self.transcript_len = thread.transcript.len();
    }
}

struct CachedTranscript {
    key: TranscriptRenderKey,
    render: Rc<AgentTranscriptRender>,
}

#[derive(Default)]
struct TranscriptRenderCacheInner {
    data: TranscriptDataCache,
    last: Option<CachedTranscript>,
    items: ItemRenderCache,
    #[cfg(test)]
    render_misses: u64,
}

/// Per-pane cache for the active agent transcript render.
#[derive(Default)]
pub(crate) struct TranscriptRenderCache {
    inner: RefCell<TranscriptRenderCacheInner>,
}

impl TranscriptRenderCache {
    pub(crate) fn render(
        &self,
        app: &App,
        thread: &AgentThreadUi,
        width: usize,
    ) -> Rc<AgentTranscriptRender> {
        let mut inner = self.inner.borrow_mut();
        let inner = &mut *inner;
        let delta = inner.data.reconcile(thread);
        if let Some(cached) = inner.last.as_ref()
            && cached.key.matches_view(app, thread, width)
        {
            if cached.key.matches_transcript(thread) {
                return Rc::clone(&cached.render);
            }
            let can_apply = match delta {
                TranscriptDelta::Appended { old_len } => old_len == cached.key.transcript_len,
                TranscriptDelta::Item { .. } => true,
                TranscriptDelta::Unchanged | TranscriptDelta::Rebuilt => false,
            };
            if can_apply {
                let mut used_keys = Vec::new();
                let applied = if let Some(render) =
                    inner.last.as_mut().and_then(|cached| Rc::get_mut(&mut cached.render))
                {
                    render.apply_transcript_delta(
                        app,
                        thread,
                        width,
                        delta,
                        TranscriptRenderInputs {
                            item_hashes: &inner.data.item_hashes,
                            group_meta: &inner.data.groups,
                            item_cache: &mut inner.items,
                            used_keys: &mut used_keys,
                        },
                    )
                } else {
                    false
                };
                if applied && let Some(cached) = inner.last.as_mut() {
                    cached.key.update_transcript(thread);
                    return Rc::clone(&cached.render);
                }
            }
        }
        let key = TranscriptRenderKey::new(app, thread, width);
        let data = &inner.data;
        let items = &mut inner.items;
        let mut used_keys = Vec::with_capacity(thread.transcript.len());
        let render = render_agent_transcript_uncached(
            app,
            thread,
            width,
            &data.item_hashes,
            &data.groups,
            items,
            &mut used_keys,
        );
        items.prune(&used_keys);
        let render = Rc::new(render);
        #[cfg(test)]
        {
            inner.render_misses += 1;
        }
        inner.last = Some(CachedTranscript { key, render: Rc::clone(&render) });
        render
    }

    #[cfg(test)]
    pub(crate) fn debug_counts(&self) -> (u64, u64) {
        let inner = self.inner.borrow();
        (inner.render_misses, inner.items.misses)
    }
}

struct FastHasher(u64);

impl FastHasher {
    const OFFSET: u64 = 0xcbf29ce484222325;
    const PRIME: u64 = 0x100000001b3;

    fn new() -> Self {
        Self(Self::OFFSET)
    }

    fn write_u8(&mut self, value: u8) {
        self.0 ^= u64::from(value);
        self.0 = self.0.wrapping_mul(Self::PRIME);
    }

    fn write_u32(&mut self, value: u32) {
        for byte in value.to_le_bytes() {
            self.write_u8(byte);
        }
    }

    fn write_u64(&mut self, value: u64) {
        for byte in value.to_le_bytes() {
            self.write_u8(byte);
        }
    }

    fn write_usize(&mut self, value: usize) {
        self.write_u64(value as u64);
    }

    fn write_str(&mut self, value: &str) {
        self.write_usize(value.len());
        for &byte in value.as_bytes() {
            self.write_u8(byte);
        }
    }

    fn write_opt_str(&mut self, value: Option<&str>) {
        match value {
            Some(value) => {
                self.write_u8(1);
                self.write_str(value);
            }
            None => self.write_u8(0),
        }
    }

    fn write_opt_u64(&mut self, value: Option<u64>) {
        match value {
            Some(value) => {
                self.write_u8(1);
                self.write_u64(value);
            }
            None => self.write_u8(0),
        }
    }

    fn write_time(&mut self, value: SystemTime) {
        match value.duration_since(SystemTime::UNIX_EPOCH) {
            Ok(duration) => {
                self.write_u8(0);
                self.write_u64(duration.as_secs());
                self.write_u32(duration.subsec_nanos());
            }
            Err(_) => self.write_u8(1),
        }
    }
}

fn hash_transcript_item(item: &TranscriptItem) -> u64 {
    let mut hasher = FastHasher::new();
    match item {
        TranscriptItem::Message { nick, text, kind, message_id, response_group, at } => {
            hasher.write_u8(1);
            hasher.write_str(nick);
            hasher.write_str(text);
            hasher.write_u8(match kind {
                MessageRenderKind::User => 1,
                MessageRenderKind::Assistant => 2,
                MessageRenderKind::Thought => 3,
            });
            hasher.write_opt_str(message_id.as_deref());
            hasher.write_opt_u64(*response_group);
            hasher.write_time(*at);
        }
        TranscriptItem::ToolCall { id, title, status, detail, response_group, at } => {
            hasher.write_u8(2);
            hasher.write_str(id);
            hasher.write_str(title);
            hasher.write_str(status);
            hasher.write_str(detail);
            hasher.write_u64(*response_group);
            hasher.write_time(*at);
        }
        TranscriptItem::Permission { title, options, preview, at } => {
            hasher.write_u8(3);
            hasher.write_str(title);
            hasher.write_usize(options.len());
            for option in options {
                hasher.write_str(option);
            }
            hasher.write_str(&preview.transcript_text());
            hasher.write_time(*at);
        }
        TranscriptItem::Elicitation { agent, message, url, url_host, at } => {
            hasher.write_u8(4);
            hasher.write_str(agent);
            hasher.write_str(message);
            hasher.write_opt_str(url.as_deref());
            hasher.write_opt_str(url_host.as_deref());
            hasher.write_time(*at);
        }
        TranscriptItem::System { text, response_group, at } => {
            hasher.write_u8(5);
            hasher.write_str(text);
            hasher.write_opt_u64(*response_group);
            hasher.write_time(*at);
        }
        TranscriptItem::Stderr { text, at } => {
            hasher.write_u8(6);
            hasher.write_str(text);
            hasher.write_time(*at);
        }
    }
    hasher.0
}
