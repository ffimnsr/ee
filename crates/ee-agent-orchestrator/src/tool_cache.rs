//! Turn-scoped cache of read-only tool results.
//!
//! [`ToolResultCache`] stores successful results of allowlisted pure read
//! tools keyed by tool name, normalized arguments, session id, and canonical
//! path scope.  Write/edit tools invalidate entries whose path scope overlaps
//! the written path, and execute tools clear the whole cache, so a later read
//! never serves stale content.  The cache is turn-scoped by construction:
//! callers create one cache per turn (or leave the executor cache-less) and
//! bound it by both maximum entry count and total byte budget, evicting the
//! oldest entries first.

use std::collections::{HashMap, VecDeque};
use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::tools::{ToolDefinition, ToolResult};

/// Default maximum cached entries before oldest entries are evicted.
pub const DEFAULT_CACHE_MAX_ENTRIES: usize = 256;

/// Default maximum total cached result bytes before oldest entries are evicted.
pub const DEFAULT_CACHE_MAX_BYTES: usize = 8 * 1024 * 1024;

/// Deterministic cache key for one tool result.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ToolCacheKey {
    /// Registered tool name.
    pub tool_name: String,
    /// Canonically serialized tool arguments.
    pub normalized_args: String,
    /// ACP session id the tool ran under.
    pub session_id: String,
    /// Path scope of the read (the file path argument, when present).
    pub scope: Option<String>,
}

/// Builds the cache key for one tool invocation.
///
/// Arguments are normalized through canonical JSON serialization (object
/// keys sorted recursively) so that equal argument objects always produce
/// equal keys regardless of map insertion order.
#[must_use]
pub fn cache_key(
    tool_name: impl Into<String>,
    arguments: &serde_json::Value,
    session_id: impl Into<String>,
    scope: Option<String>,
) -> ToolCacheKey {
    ToolCacheKey {
        tool_name: tool_name.into(),
        normalized_args: canonical_json(arguments),
        session_id: session_id.into(),
        scope: scope.map(|scope| normalize_path_scope(&scope)),
    }
}

/// Canonicalizes a cached path scope, resolving symlinks when the path exists
/// and otherwise normalizing lexical components (trailing/duplicate separators,
/// `.` and `..`) so equivalent paths share one cache key.
pub(crate) fn normalize_path_scope(path: &str) -> String {
    if let Ok(canonical) = std::fs::canonicalize(path) {
        return canonical.to_string_lossy().into_owned();
    }
    let mut normalized = PathBuf::new();
    for component in Path::new(path).components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                if !normalized.pop() && !normalized.has_root() {
                    normalized.push("..");
                }
            }
            other => normalized.push(other.as_os_str()),
        }
    }
    let text = normalized.to_string_lossy().into_owned();
    if text.is_empty() { path.to_string() } else { text }
}

fn normalize_key(mut key: ToolCacheKey) -> ToolCacheKey {
    if let Some(scope) = key.scope.take() {
        key.scope = Some(normalize_path_scope(&scope));
    }
    key
}

/// Canonical JSON serialization: object keys sorted recursively.
pub(crate) fn canonical_json(value: &serde_json::Value) -> String {
    serde_json::to_string(&canonical_value(value)).unwrap_or_else(|_| "{}".into())
}

fn canonical_value(value: &serde_json::Value) -> serde_json::Value {
    match value {
        serde_json::Value::Object(map) => {
            let mut pairs: Vec<(String, serde_json::Value)> =
                map.iter().map(|(key, value)| (key.clone(), canonical_value(value))).collect();
            pairs.sort_by(|a, b| a.0.cmp(&b.0));
            let mut sorted = serde_json::Map::new();
            for (key, value) in pairs {
                sorted.insert(key, value);
            }
            serde_json::Value::Object(sorted)
        }
        serde_json::Value::Array(items) => {
            serde_json::Value::Array(items.iter().map(canonical_value).collect())
        }
        other => other.clone(),
    }
}

/// The `path` string argument of a tool intent, when present.
pub(crate) fn path_argument(arguments: &serde_json::Value) -> Option<String> {
    arguments.get("path").and_then(serde_json::Value::as_str).map(str::to_string)
}

/// Every path scope a completed tool affects: the static dependency scope
/// plus path/cwd arguments, for write-result cache invalidation.
pub(crate) fn affected_paths(
    definition: &ToolDefinition,
    arguments: &serde_json::Value,
) -> Vec<String> {
    let mut paths = Vec::new();
    if let Some(path) = &definition.dependency.affected_path {
        paths.push(path.clone());
    }
    if let Some(path) = path_argument(arguments) {
        paths.push(path);
    }
    if let Some(cwd) = arguments.get("cwd").and_then(serde_json::Value::as_str) {
        paths.push(cwd.to_string());
    }
    paths
}

/// Whether a cached scope overlaps a written path: equal, the write is a
/// parent directory of the scope, or the write targets a file under the
/// scope directory.
fn scope_overlaps(scope: &str, written: &str) -> bool {
    scope == written
        || scope.starts_with(&format!("{written}/"))
        || written.starts_with(&format!("{scope}/"))
}

/// One cached result with its charged byte budget.
#[derive(Debug, Clone)]
struct CacheEntry {
    bytes: usize,
    result: ToolResult,
}

fn result_size_bytes(result: &ToolResult) -> usize {
    let structured_bytes = result
        .structured_output
        .as_ref()
        .map_or(0, |value| serde_json::to_vec(value).map_or(0, |bytes| bytes.len()));
    result.text_output.len().saturating_add(structured_bytes)
}

/// Bounded in-memory cache of successful read-only tool results.
#[derive(Debug, Clone)]
pub struct ToolResultCache {
    max_entries: usize,
    max_bytes: usize,
    total_bytes: usize,
    entries: HashMap<ToolCacheKey, CacheEntry>,
    order: VecDeque<ToolCacheKey>,
}

impl Default for ToolResultCache {
    fn default() -> Self {
        Self::new()
    }
}

impl ToolResultCache {
    /// Creates an empty cache with the default entry and byte bounds.
    #[must_use]
    pub fn new() -> Self {
        Self::with_limits(DEFAULT_CACHE_MAX_ENTRIES, DEFAULT_CACHE_MAX_BYTES)
    }

    /// Creates an empty cache with the given entry bound and default byte cap.
    #[must_use]
    pub fn with_max_entries(max_entries: usize) -> Self {
        Self::with_limits(max_entries, DEFAULT_CACHE_MAX_BYTES)
    }

    /// Creates an empty cache with the default entry bound and given byte cap.
    #[must_use]
    pub fn with_max_bytes(max_bytes: usize) -> Self {
        Self::with_limits(DEFAULT_CACHE_MAX_ENTRIES, max_bytes)
    }

    /// Creates an empty cache bounded by both entry count and total bytes;
    /// older entries are evicted first when either bound is exceeded.
    #[must_use]
    pub fn with_limits(max_entries: usize, max_bytes: usize) -> Self {
        Self {
            max_entries: max_entries.max(1),
            max_bytes: max_bytes.max(1),
            total_bytes: 0,
            entries: HashMap::new(),
            order: VecDeque::new(),
        }
    }

    /// Looks up a cached result; returns `None` on miss.
    #[must_use]
    pub fn get(&self, key: &ToolCacheKey) -> Option<ToolResult> {
        let key = normalize_key(key.clone());
        self.entries.get(&key).map(|entry| entry.result.clone())
    }

    /// Stores a result under the key.  Only successful results are stored;
    /// failures and results larger than the byte bound are never cached.
    /// When either bound is exceeded the oldest entry is evicted.
    pub fn insert(&mut self, key: ToolCacheKey, result: ToolResult) {
        if !result.success {
            return;
        }
        let key = normalize_key(key);
        if self.entries.contains_key(&key) {
            return;
        }
        let bytes = result_size_bytes(&result);
        if bytes > self.max_bytes {
            return;
        }
        self.total_bytes = self.total_bytes.saturating_add(bytes);
        self.entries.insert(key.clone(), CacheEntry { bytes, result });
        self.order.push_back(key);
        while self.entries.len() > self.max_entries || self.total_bytes > self.max_bytes {
            let Some(oldest) = self.order.pop_front() else { break };
            if let Some(entry) = self.entries.remove(&oldest) {
                self.total_bytes = self.total_bytes.saturating_sub(entry.bytes);
            }
        }
    }

    /// Removes every entry for the session whose canonical path scope overlaps
    /// the written path (exact match or one path under the other).
    pub fn invalidate_path(&mut self, session_id: &str, written: &str) {
        let written = normalize_path_scope(written);
        let matches = |key: &ToolCacheKey| {
            key.session_id == session_id
                && key.scope.as_deref().is_some_and(|scope| scope_overlaps(scope, &written))
        };
        let removed: Vec<ToolCacheKey> =
            self.entries.keys().filter(|key| matches(key)).cloned().collect();
        for key in removed {
            if let Some(entry) = self.entries.remove(&key) {
                self.total_bytes = self.total_bytes.saturating_sub(entry.bytes);
            }
        }
        self.order.retain(|key| self.entries.contains_key(key));
    }

    /// Number of cached entries.
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether the cache is empty.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Total bytes currently charged against the byte budget.
    #[must_use]
    pub fn total_bytes(&self) -> usize {
        self.total_bytes
    }

    /// Drops every entry (end of a turn).
    pub fn clear(&mut self) {
        self.entries.clear();
        self.order.clear();
        self.total_bytes = 0;
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use ee_agent_acp_server::server::OutboundEvent;
    use ee_agent_acp_server::{ClientBridge, UpdateSink};
    use ee_agent_protocol::{RawJsonRpcMessage, Response, SessionId, SessionUpdate};
    use serde_json::{Value, json};
    use tokio::sync::{mpsc, watch};

    use super::*;
    use crate::budget::BudgetTracker;
    use crate::config::OrchestratorConfig;
    use crate::destructive_policy::SideEffectSubclass;
    use crate::events::EventRecorder;
    use crate::policy::{PolicyEngine, ToolPolicy};
    use crate::tasks::TaskId;
    use crate::tool_dependencies::ToolDependency;
    use crate::tools::{
        ServerTool, SideEffectClass, ToolCallContext, ToolErrorKind, ToolExecutor, ToolFuture,
        ToolIntent, ToolRegistry,
    };

    fn key(name: &str, arguments: Value, session: &str, scope: Option<&str>) -> ToolCacheKey {
        cache_key(name, &arguments, session, scope.map(str::to_string))
    }

    #[test]
    fn hit_returns_cached_result() {
        let mut cache = ToolResultCache::new();
        let result = ToolResult::success("file contents");
        cache.insert(key("read_file", json!({ "path": "/a" }), "s-1", Some("/a")), result.clone());
        let cached =
            cache.get(&key("read_file", json!({ "path": "/a" }), "s-1", Some("/a"))).expect("hit");
        assert_eq!(cached, result);
        assert_eq!(cache.len(), 1);
    }

    #[test]
    fn miss_returns_none() {
        let mut cache = ToolResultCache::new();
        cache.insert(
            key("read_file", json!({ "path": "/a" }), "s-1", Some("/a")),
            ToolResult::success("x"),
        );
        assert!(
            cache.get(&key("read_file", json!({ "path": "/b" }), "s-1", Some("/b"))).is_none(),
            "different path misses"
        );
        assert!(
            cache.get(&key("read_file", json!({ "path": "/a" }), "s-2", Some("/a"))).is_none(),
            "different session misses"
        );
        assert!(
            cache.get(&key("write_file", json!({ "path": "/a" }), "s-1", Some("/a"))).is_none(),
            "different tool misses"
        );
    }

    #[test]
    fn only_successful_results_are_stored() {
        let mut cache = ToolResultCache::new();
        cache.insert(
            key("failing", json!({}), "s-1", None),
            ToolResult::failure(ToolErrorKind::Backend, "boom"),
        );
        assert!(cache.is_empty(), "failures are never cached");
        cache.insert(key("failing", json!({}), "s-1", None), ToolResult::success("ok"));
        assert_eq!(cache.len(), 1);
    }

    #[test]
    fn arguments_normalize_to_the_same_key() {
        let mut first = serde_json::Map::new();
        first.insert("path".into(), json!("/a"));
        first.insert("limit".into(), json!(2));
        let mut second = serde_json::Map::new();
        second.insert("limit".into(), json!(2));
        second.insert("path".into(), json!("/a"));
        let a = key("read_file", Value::Object(first), "s-1", Some("/a"));
        let b = key("read_file", Value::Object(second), "s-1", Some("/a"));
        assert_eq!(a, b, "argument order must not change the key");
        assert_eq!(a.normalized_args, b.normalized_args);
    }

    #[test]
    fn invalidate_path_removes_exact_and_nested_scopes() {
        let mut cache = ToolResultCache::new();
        cache.insert(
            key("read_file", json!({ "path": "/a/b.txt" }), "s-1", Some("/a/b.txt")),
            ToolResult::success("1"),
        );
        cache.insert(
            key("read_file", json!({ "path": "/a/c.txt" }), "s-1", Some("/a/c.txt")),
            ToolResult::success("2"),
        );
        cache.insert(
            key("read_file", json!({ "path": "/other.txt" }), "s-1", Some("/other.txt")),
            ToolResult::success("3"),
        );
        cache.insert(
            key("read_file", json!({ "path": "/a/b.txt" }), "s-2", Some("/a/b.txt")),
            ToolResult::success("4"),
        );

        cache.invalidate_path("s-1", "/a/b.txt");
        assert!(
            cache
                .get(&key("read_file", json!({ "path": "/a/b.txt" }), "s-1", Some("/a/b.txt")))
                .is_none(),
            "exact scope is invalidated"
        );
        assert!(
            cache
                .get(&key("read_file", json!({ "path": "/a/c.txt" }), "s-1", Some("/a/c.txt")))
                .is_some(),
            "sibling scopes survive"
        );
        assert!(
            cache
                .get(&key("read_file", json!({ "path": "/a/b.txt" }), "s-2", Some("/a/b.txt")))
                .is_some(),
            "other sessions survive"
        );
        assert_eq!(cache.len(), 3);
    }

    #[test]
    fn invalidate_path_covers_directory_prefixes() {
        let mut cache = ToolResultCache::new();
        cache.insert(
            key("read_file", json!({ "path": "/a/b.txt" }), "s-1", Some("/a/b.txt")),
            ToolResult::success("1"),
        );
        cache.invalidate_path("s-1", "/a");
        assert!(cache.is_empty(), "write under /a invalidates /a/b.txt");
    }

    #[test]
    fn invalidate_path_clears_scopes_under_a_written_directory() {
        let mut cache = ToolResultCache::new();
        cache.insert(
            key("read_file", json!({ "path": "/a/b.txt" }), "s-1", Some("/a")),
            ToolResult::success("1"),
        );
        cache.invalidate_path("s-1", "/a/b.txt");
        assert!(cache.is_empty(), "write of /a/b.txt invalidates scope /a");
    }

    #[test]
    fn max_entries_evicts_oldest_first() {
        let mut cache = ToolResultCache::with_max_entries(2);
        cache.insert(
            key("read_file", json!({ "path": "/1" }), "s-1", Some("/1")),
            ToolResult::success("1"),
        );
        cache.insert(
            key("read_file", json!({ "path": "/2" }), "s-1", Some("/2")),
            ToolResult::success("2"),
        );
        cache.insert(
            key("read_file", json!({ "path": "/3" }), "s-1", Some("/3")),
            ToolResult::success("3"),
        );
        assert_eq!(cache.len(), 2);
        assert!(
            cache.get(&key("read_file", json!({ "path": "/1" }), "s-1", Some("/1"))).is_none(),
            "oldest entry is evicted"
        );
        assert!(
            cache.get(&key("read_file", json!({ "path": "/3" }), "s-1", Some("/3"))).is_some(),
            "newest entry survives"
        );
    }

    #[test]
    fn invalidate_path_preserves_fifo_eviction_order() {
        let mut cache = ToolResultCache::with_max_entries(3);
        for path in ["/a", "/b", "/c"] {
            cache.insert(
                key("read_file", json!({ "path": path }), "s-1", Some(path)),
                ToolResult::success(path),
            );
        }
        cache.invalidate_path("s-1", "/b");
        assert_eq!(cache.len(), 2);

        for path in ["/d", "/e"] {
            cache.insert(
                key("read_file", json!({ "path": path }), "s-1", Some(path)),
                ToolResult::success(path),
            );
        }
        assert_eq!(cache.len(), 3, "entry bound still evicts after path invalidation");
        assert!(
            cache.get(&key("read_file", json!({ "path": "/a" }), "s-1", Some("/a"))).is_none(),
            "oldest surviving entry is evicted"
        );
        for path in ["/c", "/d", "/e"] {
            assert!(
                cache.get(&key("read_file", json!({ "path": path }), "s-1", Some(path))).is_some(),
                "{path} survives in FIFO order"
            );
        }
    }

    #[test]
    fn byte_cap_evicts_oldest_first_and_tracks_total_bytes() {
        let mut cache = ToolResultCache::with_limits(10, 10);
        cache.insert(
            key("read_file", json!({ "path": "/1" }), "s-1", Some("/1")),
            ToolResult::success("1111"),
        );
        cache.insert(
            key("read_file", json!({ "path": "/2" }), "s-1", Some("/2")),
            ToolResult::success("2222"),
        );
        assert_eq!(cache.total_bytes(), 8);
        cache.insert(
            key("read_file", json!({ "path": "/3" }), "s-1", Some("/3")),
            ToolResult::success("3333"),
        );
        assert_eq!(cache.len(), 2, "byte cap evicts the oldest entry");
        assert_eq!(cache.total_bytes(), 8);
        assert!(cache.get(&key("read_file", json!({ "path": "/1" }), "s-1", Some("/1"))).is_none());
        assert!(cache.get(&key("read_file", json!({ "path": "/3" }), "s-1", Some("/3"))).is_some());

        cache.insert(
            key("read_file", json!({ "path": "/huge" }), "s-1", Some("/huge")),
            ToolResult::success("01234567890"),
        );
        assert_eq!(cache.len(), 2, "single result larger than the byte cap is skipped");
        assert_eq!(cache.total_bytes(), 8);

        let mut structured = ToolResultCache::with_limits(10, 12);
        structured.insert(
            key("read_file", json!({ "path": "/structured" }), "s-1", Some("/structured")),
            ToolResult::success_structured("abc", json!({ "k": "v" })),
        );
        assert_eq!(structured.len(), 1);
        assert_eq!(
            structured.total_bytes(),
            12,
            "text (3) plus serialized structured output (9) counts against the cap"
        );
        structured.insert(
            key("read_file", json!({ "path": "/next" }), "s-1", Some("/next")),
            ToolResult::success("x"),
        );
        assert_eq!(structured.len(), 1, "byte cap evicts the structured entry");
        assert_eq!(structured.total_bytes(), 1);
    }

    #[test]
    fn clear_and_invalidate_recompute_total_bytes() {
        let mut cache = ToolResultCache::new();
        cache.insert(
            key("read_file", json!({ "path": "/a/b.txt" }), "s-1", Some("/a/b.txt")),
            ToolResult::success("12345"),
        );
        cache.insert(
            key("read_file", json!({ "path": "/a/c.txt" }), "s-1", Some("/a/c.txt")),
            ToolResult::success("678"),
        );
        assert_eq!(cache.total_bytes(), 8);
        cache.invalidate_path("s-1", "/a/b.txt");
        assert_eq!(cache.total_bytes(), 3);
        cache.clear();
        assert_eq!(cache.total_bytes(), 0);
    }

    #[test]
    fn path_scopes_normalize_lexically_and_canonically() {
        let mut cache = ToolResultCache::new();
        cache.insert(
            key("read_file", json!({ "path": "/a/c.txt" }), "s-1", Some("/a/b/../c.txt")),
            ToolResult::success("content"),
        );
        assert!(
            cache
                .get(&key("read_file", json!({ "path": "/a/c.txt" }), "s-1", Some("/a/./c.txt")))
                .is_some(),
            "lexically equivalent scopes share one key"
        );
        cache.invalidate_path("s-1", "/a/./c.txt");
        assert!(cache.is_empty());

        let dir = tempfile::tempdir().expect("tempdir");
        let file = dir.path().join("real.txt");
        std::fs::write(&file, "x").expect("write");
        #[cfg(unix)]
        let alias = {
            let alias = dir.path().join("alias.txt");
            std::os::unix::fs::symlink(&file, &alias).expect("symlink");
            alias
        };
        #[cfg(not(unix))]
        let alias = file.clone();
        let canonical = std::fs::canonicalize(&file).expect("canonical path");
        let alias_text = alias.to_string_lossy().into_owned();
        let canonical_text = canonical.to_string_lossy().into_owned();
        cache.insert(
            key("read_file", json!({ "path": canonical_text }), "s-1", Some(&alias_text)),
            ToolResult::success("symlinked"),
        );
        assert!(
            cache
                .get(&key(
                    "read_file",
                    json!({ "path": canonical_text }),
                    "s-1",
                    Some(&canonical_text),
                ))
                .is_some(),
            "symlink and target share the canonical cache key"
        );
        cache.invalidate_path("s-1", &canonical_text);
        assert!(cache.is_empty(), "canonical invalidation covers the symlink entry");
    }

    #[test]
    fn clear_drops_every_entry() {
        let mut cache = ToolResultCache::new();
        cache.insert(
            key("read_file", json!({ "path": "/a" }), "s-1", Some("/a")),
            ToolResult::success("1"),
        );
        cache.clear();
        assert!(cache.is_empty());
    }

    #[test]
    fn affected_paths_include_definition_scope_and_arguments() {
        let definition = ToolDefinition::new("write_file", "writes")
            .dependency(ToolDependency::default().affected_path("/static"));
        let arguments = json!({ "path": "/x", "cwd": "/work" });
        let paths = affected_paths(&definition, &arguments);
        assert_eq!(paths, vec!["/static", "/x", "/work"]);
    }

    // ── Executor integration ─────────────────────────────────────────────

    fn plumbing() -> (UpdateSink, ClientBridge, mpsc::UnboundedReceiver<OutboundEvent>) {
        let (tx, rx) = mpsc::unbounded_channel();
        (
            UpdateSink::new_for_test(SessionId::new("s-1"), tx.clone()),
            ClientBridge::new_for_test(Duration::from_secs(5), tx),
            rx,
        )
    }

    fn task_fixture() -> crate::tasks::TaskNode {
        crate::tasks::TaskNode::new(TaskId::new("task-1"), "t", "d")
    }

    async fn next_update(rx: &mut mpsc::UnboundedReceiver<OutboundEvent>) -> SessionUpdate {
        match rx.recv().await.expect("outbound event queued") {
            OutboundEvent::Update { update, .. } => *update,
            other => panic!("expected update event, got {other:?}"),
        }
    }

    /// Drains one tool lifecycle (pending → in-progress → completed/failed),
    /// responding to any interleaved client request with `result`, and
    /// returning whether the bridge was hit.
    async fn drain_lifecycle(
        rx: &mut mpsc::UnboundedReceiver<OutboundEvent>,
        bridge: &ClientBridge,
        result: Value,
    ) -> bool {
        assert!(matches!(next_update(rx).await, SessionUpdate::ToolCall(_)));
        assert!(matches!(next_update(rx).await, SessionUpdate::ToolCallUpdate(_)));
        let mut hit_bridge = false;
        loop {
            match rx.recv().await.expect("lifecycle completes") {
                OutboundEvent::ClientRequest { frame } => {
                    let RawJsonRpcMessage::Request(request) = frame else {
                        panic!("expected request frame");
                    };
                    bridge.handle_response(Response::Result {
                        id: request.id,
                        result: result.clone(),
                    });
                    hit_bridge = true;
                }
                OutboundEvent::Update { update, .. }
                    if matches!(*update, SessionUpdate::ToolCallUpdate(_)) =>
                {
                    return hit_bridge;
                }
                OutboundEvent::Update { update, .. } => panic!("unexpected update: {update:?}"),
                other => panic!("unexpected outbound event: {other:?}"),
            }
        }
    }

    /// Spawns one intent execution and drains its lifecycle with responses.
    async fn run_intent(
        executor: &ToolExecutor,
        sink: &UpdateSink,
        bridge: &ClientBridge,
        rx: &mut mpsc::UnboundedReceiver<OutboundEvent>,
        intent: &ToolIntent,
        result: Value,
    ) -> ToolResult {
        let (_cancel_tx, cancel_rx) = watch::channel(false);
        let task_executor = executor.clone();
        let task_sink = sink.clone();
        let task_bridge = bridge.clone();
        let task_intent = intent.clone();
        let task = tokio::spawn(async move {
            task_executor
                .execute(&task_intent, &task_sink, &task_bridge, cancel_rx, &task_fixture(), &[])
                .await
        });
        drain_lifecycle(rx, bridge, result).await;
        task.await.expect("task joins").expect("execution succeeds")
    }

    struct CountingReadTool {
        definition: ToolDefinition,
        calls: Arc<std::sync::atomic::AtomicUsize>,
    }

    impl CountingReadTool {
        fn new(name: &str, calls: Arc<std::sync::atomic::AtomicUsize>) -> Self {
            Self {
                definition: ToolDefinition::new(name, "volatile read")
                    .side_effect_class(SideEffectClass::Read),
                calls,
            }
        }
    }

    impl ServerTool for CountingReadTool {
        fn definition(&self) -> ToolDefinition {
            self.definition.clone()
        }

        fn execute(
            &self,
            _arguments: Value,
            _client: ClientBridge,
            _cancel: watch::Receiver<bool>,
            _context: ToolCallContext,
        ) -> ToolFuture<ToolResult> {
            let calls = self.calls.clone();
            Box::pin(async move {
                calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                ToolResult::success("volatile read result")
            })
        }
    }

    fn read_intent(id: &str) -> ToolIntent {
        ToolIntent::new(id, "read_file", json!({ "path": "/a.txt" }))
    }

    fn read_result() -> Value {
        json!({ "content": "/a.txt contents" })
    }

    fn executor_with_cache(
        cache: Arc<Mutex<ToolResultCache>>,
        policy: PolicyEngine,
    ) -> (ToolExecutor, Arc<Mutex<ToolRegistry>>) {
        let config = OrchestratorConfig::default();
        let tools = Arc::new(Mutex::new(ToolRegistry::new()));
        let executor = ToolExecutor::new(
            config,
            tools.clone(),
            Arc::new(Mutex::new(BudgetTracker::new(&OrchestratorConfig::default()))),
            policy,
            0,
            EventRecorder::new(),
        )
        .with_cache(cache);
        (executor, tools)
    }

    #[tokio::test]
    async fn read_cache_hit_skips_a_second_client_request() {
        let (sink, bridge, mut rx) = plumbing();
        let cache = Arc::new(Mutex::new(ToolResultCache::new()));
        let (executor, tools) = executor_with_cache(cache.clone(), PolicyEngine::default());
        tools
            .lock()
            .expect("registry")
            .register_builtins(&SessionId::new("s-1"))
            .expect("builtins");

        let first =
            run_intent(&executor, &sink, &bridge, &mut rx, &read_intent("tc-1"), read_result())
                .await;
        assert_eq!(first.text_output, "/a.txt contents");

        // Second identical read: cached, so the bridge must not see it.
        let second =
            run_intent(&executor, &sink, &bridge, &mut rx, &read_intent("tc-2"), read_result())
                .await;
        assert_eq!(second, first);
        assert!(
            rx.try_recv().is_err(),
            "cache hit emits no client request and leaves no stray events"
        );
        assert_eq!(cache.lock().expect("cache").len(), 1);
    }

    #[tokio::test]
    async fn write_invalidation_clears_scoped_reads() {
        let (sink, bridge, mut rx) = plumbing();
        let cache = Arc::new(Mutex::new(ToolResultCache::new()));
        let policy = PolicyEngine::new(
            ToolPolicy { allow_write: true, ..ToolPolicy::default() }
                .allow_side_effect_subclass(SideEffectSubclass::Overwrite),
        );
        let (executor, tools) = executor_with_cache(cache.clone(), policy);
        tools
            .lock()
            .expect("registry")
            .register_builtins(&SessionId::new("s-1"))
            .expect("builtins");

        run_intent(&executor, &sink, &bridge, &mut rx, &read_intent("tc-1"), read_result()).await;
        run_intent(&executor, &sink, &bridge, &mut rx, &read_intent("tc-2"), read_result()).await;
        assert_eq!(cache.lock().expect("cache").len(), 1, "second read is a cache hit");

        // Write the same path: the cached read is invalidated.
        let write =
            ToolIntent::new("tc-3", "write_file", json!({ "path": "/a.txt", "content": "new" }));
        let result = run_intent(&executor, &sink, &bridge, &mut rx, &write, json!({})).await;
        assert!(result.success);
        assert_eq!(cache.lock().expect("cache").len(), 0, "write invalidates the read");

        // The next read misses and hits the bridge again.
        run_intent(&executor, &sink, &bridge, &mut rx, &read_intent("tc-4"), read_result()).await;
        assert_eq!(cache.lock().expect("cache").len(), 1, "read after write reaches the bridge");
    }

    #[tokio::test]
    async fn volatile_reads_bypass_cache() {
        let (sink, bridge, mut rx) = plumbing();
        let cache = Arc::new(Mutex::new(ToolResultCache::new()));
        let (executor, tools) = executor_with_cache(cache.clone(), PolicyEngine::default());
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let names = ["ee_terminal_output", "ee_git_status", "ee_diagnostics"];
        for name in names {
            tools
                .lock()
                .expect("registry")
                .register(Arc::new(CountingReadTool::new(name, calls.clone())))
                .expect("registers volatile read");
        }
        for name in names {
            for id in ["tc-a", "tc-b"] {
                let intent = ToolIntent::new(id, name, json!({}));
                let result =
                    run_intent(&executor, &sink, &bridge, &mut rx, &intent, json!({})).await;
                assert!(result.success, "{name} succeeds");
            }
        }
        assert_eq!(
            calls.load(std::sync::atomic::Ordering::SeqCst),
            6,
            "every volatile read executes despite identical arguments"
        );
        assert!(cache.lock().expect("cache").is_empty(), "volatile reads never enter the cache");
    }

    #[tokio::test]
    async fn execute_success_clears_entire_cache() {
        let (sink, bridge, mut rx) = plumbing();
        let cache = Arc::new(Mutex::new(ToolResultCache::new()));
        let policy = PolicyEngine::new(
            ToolPolicy { allow_write: true, allow_execute: true, ..ToolPolicy::default() }
                .allow_side_effect_subclass(SideEffectSubclass::Overwrite),
        );
        let (executor, tools) = executor_with_cache(cache.clone(), policy);
        tools
            .lock()
            .expect("registry")
            .register_builtins(&SessionId::new("s-1"))
            .expect("builtins");

        run_intent(&executor, &sink, &bridge, &mut rx, &read_intent("tc-1"), read_result()).await;
        let other_read = ToolIntent::new("tc-2", "read_file", json!({ "path": "/b.txt" }));
        run_intent(&executor, &sink, &bridge, &mut rx, &other_read, json!({ "content": "other" }))
            .await;
        assert_eq!(cache.lock().expect("cache").len(), 2);

        let terminal =
            ToolIntent::new("tc-3", "create_terminal", json!({ "command": "cargo fmt" }));
        let result = run_intent(
            &executor,
            &sink,
            &bridge,
            &mut rx,
            &terminal,
            json!({ "terminalId": "term-1" }),
        )
        .await;
        assert!(result.success);
        assert!(
            cache.lock().expect("cache").is_empty(),
            "successful Execute clears every cached read"
        );

        run_intent(&executor, &sink, &bridge, &mut rx, &read_intent("tc-4"), read_result()).await;
        assert_eq!(cache.lock().expect("cache").len(), 1, "read after execute reaches the bridge");
    }

    #[tokio::test]
    async fn write_invalidates_overlapping_canonical_paths() {
        let (sink, bridge, mut rx) = plumbing();
        let cache = Arc::new(Mutex::new(ToolResultCache::new()));
        let policy = PolicyEngine::new(
            ToolPolicy { allow_write: true, ..ToolPolicy::default() }
                .allow_side_effect_subclass(SideEffectSubclass::Overwrite),
        );
        let (executor, tools) = executor_with_cache(cache.clone(), policy);
        tools
            .lock()
            .expect("registry")
            .register_builtins(&SessionId::new("s-1"))
            .expect("builtins");

        let read = ToolIntent::new("tc-1", "read_file", json!({ "path": "/a/b.txt" }));
        run_intent(&executor, &sink, &bridge, &mut rx, &read, json!({ "content": "contents" }))
            .await;
        assert_eq!(cache.lock().expect("cache").len(), 1);

        let write =
            ToolIntent::new("tc-2", "write_file", json!({ "path": "/a/./", "content": "new" }));
        let result = run_intent(&executor, &sink, &bridge, &mut rx, &write, json!({})).await;
        assert!(result.success);
        assert!(
            cache.lock().expect("cache").is_empty(),
            "writing parent directory /a invalidates canonical scope /a/b.txt"
        );
    }

    #[tokio::test]
    async fn write_and_execute_results_are_not_cached() {
        let (sink, bridge, mut rx) = plumbing();
        let cache = Arc::new(Mutex::new(ToolResultCache::new()));
        let policy = PolicyEngine::new(
            ToolPolicy { allow_write: true, allow_execute: true, ..ToolPolicy::default() }
                .allow_side_effect_subclass(SideEffectSubclass::Overwrite),
        );
        let (executor, tools) = executor_with_cache(cache.clone(), policy);
        tools
            .lock()
            .expect("registry")
            .register_builtins(&SessionId::new("s-1"))
            .expect("builtins");

        let write = ToolIntent::new("tc-1", "write_file", json!({ "path": "/a", "content": "x" }));
        let result = run_intent(&executor, &sink, &bridge, &mut rx, &write, json!({})).await;
        assert!(result.success);
        assert!(cache.lock().expect("cache").is_empty(), "write results are not cached");

        let terminal = ToolIntent::new("tc-2", "create_terminal", json!({ "command": "ls" }));
        let result = run_intent(
            &executor,
            &sink,
            &bridge,
            &mut rx,
            &terminal,
            json!({ "terminalId": "term-1" }),
        )
        .await;
        assert!(result.success);
        assert!(cache.lock().expect("cache").is_empty(), "execute results are not cached");
    }
}
