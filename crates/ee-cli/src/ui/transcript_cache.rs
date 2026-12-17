//! Memoized transcript rendering for the agents pane.
//!
//! The renderer is called on every draw. Re-parsing every assistant message's
//! markdown and wrapping every tool detail on each frame turns long live
//! sessions quadratic; one oversized tool result can block the event loop for
//! minutes. This cache keeps the flattened transcript's backing segments for
//! unchanged content and view state, and reuses per-item lines while a turn is
//! streaming. Transcript mutations carry an incremental revision so unchanged
//! frames never re-hash or re-walk the transcript.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::rc::Rc;
use std::time::SystemTime;

use ratatui::text::Line;

use crate::app::{
    AgentThreadUi, App, MessageRenderKind, ResponseGroupId, TranscriptChange, TranscriptItem,
};
use ee_agent_host::events::TurnMetrics;

use super::agents_pane::{
    AgentTranscriptRender, TranscriptRowInfo, render_agent_transcript_uncached,
};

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

/// Derived response-group header metadata (counts and changed paths).
#[derive(Default)]
pub(super) struct ResponseGroupRenderMeta {
    thoughts: usize,
    tools: usize,
    /// `(transcript item index, changed path)` in transcript order.
    path_entries: Vec<(usize, String)>,
}

impl ResponseGroupRenderMeta {
    pub(super) fn counts(&self) -> (usize, usize) {
        (self.thoughts, self.tools)
    }

    pub(super) fn change_summary(&self) -> Option<String> {
        let mut paths: Vec<&str> = Vec::new();
        for (_, path) in &self.path_entries {
            if !paths.contains(&path.as_str()) {
                paths.push(path.as_str());
            }
        }
        if paths.is_empty() {
            return None;
        }
        let overflow = paths.len().saturating_sub(4);
        let mut summary =
            format!("changes: {}", paths.iter().take(4).copied().collect::<Vec<_>>().join(", "));
        if overflow > 0 {
            summary.push_str(&format!(" +{overflow}"));
        }
        Some(summary)
    }
}

#[derive(Default)]
struct ItemMeta {
    group: Option<ResponseGroupId>,
    thought: bool,
    tool: bool,
    paths: Vec<String>,
}

fn detail_change_paths(detail: &str) -> Vec<String> {
    let mut paths = Vec::new();
    for part in detail.split(" · ") {
        let path = part
            .strip_prefix("content: diff: new file ")
            .or_else(|| part.strip_prefix("content: diff: "));
        if let Some(path) = path.filter(|path| !path.is_empty())
            && !paths.iter().any(|existing| existing == path)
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
        } => ItemMeta { group: Some(*group), thought: true, tool: false, paths: Vec::new() },
        TranscriptItem::ToolCall { detail, response_group, .. } => ItemMeta {
            group: Some(*response_group),
            thought: false,
            tool: true,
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

impl TranscriptDataCache {
    fn reconcile(&mut self, thread: &AgentThreadUi) {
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
            return;
        }
        if self.revision == revision && self.len == len {
            return;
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
            return;
        }
        if len == old_len
            && let TranscriptChange::Item(index) = change
            && index < len
        {
            let old_meta = std::mem::take(&mut self.item_metas[index]);
            self.remove_contribution(index, &old_meta);
            let item = &thread.transcript[index];
            let meta = item_meta(item);
            self.item_hashes[index] = hash_transcript_item(item);
            self.add_contribution(index, &meta);
            self.item_metas[index] = meta;
            self.transcript_pointer = pointer;
            self.revision = revision;
            self.len = len;
            return;
        }
        self.thread_index = thread.index;
        self.session_id = thread.session_id.clone();
        self.rebuild(thread);
        self.transcript_pointer = pointer;
        self.revision = revision;
        self.len = len;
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
        if !meta.paths.is_empty() {
            for path in &meta.paths {
                entry.path_entries.push((index, path.clone()));
            }
            entry.path_entries.sort_by_key(|(item_index, _)| *item_index);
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
            entry.path_entries.retain(|(item_index, _)| *item_index != index);
            empty = entry.thoughts == 0 && entry.tools == 0 && entry.path_entries.is_empty();
        }
        if empty {
            self.groups.remove(&group);
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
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
    active_elapsed_tenths: Option<u128>,
    transcript_revision: u64,
    transcript_len: usize,
}

impl TranscriptRenderKey {
    fn new(app: &App, thread: &AgentThreadUi, width: usize) -> Self {
        let active_elapsed_tenths = thread.active_response_group.and_then(|group| {
            if thread.turn_metrics.contains_key(&group) {
                return None;
            }
            thread.turn_started_at.map(|started| started.elapsed().as_millis() / 100)
        });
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
            active_elapsed_tenths,
            transcript_revision: thread.transcript_revision(),
            transcript_len: thread.transcript.len(),
        }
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
        inner.data.reconcile(thread);
        let key = TranscriptRenderKey::new(app, thread, width);
        if let Some(cached) = inner.last.as_ref()
            && cached.key == key
        {
            return Rc::clone(&cached.render);
        }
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
