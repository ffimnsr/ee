//! Stat-validated ephemeral file cache for bridge reads.
//!
//! Open editor buffers remain authoritative and are checked before this cache.
//! Cached entries are keyed by canonical path and validated on every lookup
//! against one `stat()` tuple `(dev, ino, len, mtime)` so external edits,
//! shell commands, git operations, and subagent writes miss immediately.
//! The cache is byte-bounded (LRU) and expires idle entries after a short TTL.

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
#[cfg(test)]
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use ee_agent_host::AgentError;

use super::read::{
    BRIDGE_READ_MAX_BYTES, BRIDGE_READ_MAX_LINES, truncate_to_char_boundary, validate_read_window,
};
use super::write::text_revision_id;

/// Default total byte budget for cached file text (24 MiB).
pub(crate) const DEFAULT_CACHE_MAX_BYTES: usize = 24 * 1024 * 1024;
/// Default idle time-to-live for cached entries.
pub(crate) const DEFAULT_CACHE_IDLE_TTL: Duration = Duration::from_secs(30);

/// One cached disk file and the stat tuple that validated its bytes.
#[derive(Debug)]
pub(crate) struct CachedFile {
    /// Authoritative UTF-8 file bytes.
    pub(crate) content: String,
    /// Byte start offset of each line (lines match `read_disk_text_window`).
    pub(crate) line_offsets: Vec<usize>,
    /// FNV-1a revision id matching `text_revision_id`.
    pub(crate) revision_id: String,
    /// Device id at load time.
    pub(crate) dev: u64,
    /// Inode id at load time.
    pub(crate) ino: u64,
    /// File length at load time.
    pub(crate) len: u64,
    /// Modification time at load time as nanoseconds since the UNIX epoch.
    pub(crate) mtime: i128,
    /// Time the entry was inserted into the cache.
    pub(crate) inserted_at: Instant,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct FileStat {
    dev: u64,
    ino: u64,
    len: u64,
    mtime: i128,
}

impl CachedFile {
    fn matches(&self, stat: FileStat) -> bool {
        self.dev == stat.dev
            && self.ino == stat.ino
            && self.len == stat.len
            && self.mtime == stat.mtime
    }

    pub(super) fn byte_len(&self) -> usize {
        self.content
            .len()
            .saturating_add(self.line_offsets.len().saturating_mul(std::mem::size_of::<usize>()))
    }

    pub(super) fn line_count(&self) -> usize {
        self.line_offsets.len()
    }

    fn idle_since(&self, now: Instant, last_used: Instant) -> Duration {
        // `last_used` is updated on hits and seeded from `inserted_at`; keep the
        // insertion time as a floor so a non-monotonic clock cannot extend TTL.
        let baseline = if last_used >= self.inserted_at { last_used } else { self.inserted_at };
        now.checked_duration_since(baseline).unwrap_or_default()
    }

    fn line_end(&self, index: usize) -> usize {
        if index + 1 < self.line_offsets.len() {
            self.line_offsets[index + 1].saturating_sub(1)
        } else if self.content.ends_with('\n') {
            self.content.len().saturating_sub(1)
        } else {
            self.content.len()
        }
    }

    /// Serves an ACP line/limit window as an O(1) contiguous slice.
    pub(super) fn window(
        &self,
        line: Option<u32>,
        limit: Option<u32>,
    ) -> Result<String, AgentError> {
        let line_count = self.line_count();
        let start = validate_read_window(line, limit, Some(line_count))?;
        let max_lines = limit.map(|limit| limit as usize).unwrap_or(BRIDGE_READ_MAX_LINES);
        let end = start.saturating_add(max_lines).min(line_count);
        if start >= end {
            return Ok(String::new());
        }
        let first_start = self.line_offsets[start];
        let last_end = self.line_end(end - 1);
        let mut text = self.content.get(first_start..last_end).unwrap_or_default().to_string();
        if limit.is_none() && text.len() > BRIDGE_READ_MAX_BYTES {
            truncate_to_char_boundary(&mut text, BRIDGE_READ_MAX_BYTES);
        }
        Ok(text)
    }
}

#[derive(Debug)]
struct CacheEntry {
    file: Arc<CachedFile>,
    last_used: Instant,
}

/// Byte-bounded LRU cache of stat-validated disk file bytes.
#[derive(Debug)]
pub(crate) struct EphemeralFileCache {
    entries: HashMap<PathBuf, CacheEntry>,
    order: VecDeque<PathBuf>,
    total_bytes: usize,
    max_bytes: usize,
    idle_ttl: Duration,
}

impl Default for EphemeralFileCache {
    fn default() -> Self {
        Self::new()
    }
}

impl EphemeralFileCache {
    /// Creates the default 24 MiB / 30-second cache.
    pub(crate) fn new() -> Self {
        Self::with_limits(DEFAULT_CACHE_MAX_BYTES, DEFAULT_CACHE_IDLE_TTL)
    }

    /// Creates a cache with explicit byte and idle TTL limits.
    pub(crate) fn with_limits(max_bytes: usize, idle_ttl: Duration) -> Self {
        Self {
            entries: HashMap::new(),
            order: VecDeque::new(),
            total_bytes: 0,
            max_bytes,
            idle_ttl,
        }
    }

    /// Removes every cached entry.
    pub(crate) fn clear(&mut self) {
        self.entries.clear();
        self.order.clear();
        self.total_bytes = 0;
    }

    /// Removes one path from the cache.
    pub(crate) fn invalidate(&mut self, path: &Path) {
        let canonical = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        self.remove_key(&canonical);
        if canonical != path {
            self.remove_key(path);
        }
    }

    fn purge_expired_at(&mut self, now: Instant) {
        // `order` is maintained in least-recently-used order, so only the
        // front of the queue can hold entries idle past the TTL.
        while let Some(oldest) = self.order.front() {
            let Some(entry) = self.entries.get(oldest) else {
                self.order.pop_front();
                continue;
            };
            let idle = entry.file.idle_since(now, entry.last_used);
            if idle < self.idle_ttl {
                break;
            }
            let oldest = oldest.clone();
            self.remove_key(&oldest);
        }
    }

    fn lookup_hit(
        &mut self,
        canonical: &Path,
        stat: FileStat,
        now: Instant,
    ) -> Option<Arc<CachedFile>> {
        self.purge_expired_at(now);
        if let Some(entry) = self.entries.get_mut(canonical)
            && entry.file.matches(stat)
        {
            entry.last_used = now;
            let file = Arc::clone(&entry.file);
            self.touch(canonical);
            return Some(file);
        }
        None
    }

    fn load_cached_file(
        canonical: &Path,
        stat: FileStat,
        max_bytes: usize,
        now: Instant,
    ) -> Option<Arc<CachedFile>> {
        let max_from_cap = u64::try_from(max_bytes).unwrap_or(u64::MAX);
        let max_file_bytes = u64::try_from(BRIDGE_READ_MAX_BYTES).unwrap_or(u64::MAX);
        if stat.len > max_file_bytes || stat.len > max_from_cap {
            return None;
        }
        let bytes = std::fs::read(canonical).ok()?;
        let after = std::fs::metadata(canonical).ok()?;
        let after_stat = file_stat(&after);
        if after_stat != stat || bytes.len() as u64 != stat.len {
            return None;
        }
        let content = String::from_utf8(bytes).ok()?;
        let file = Arc::new(CachedFile {
            line_offsets: line_offsets(&content),
            revision_id: text_revision_id(&content),
            content,
            dev: stat.dev,
            ino: stat.ino,
            len: stat.len,
            mtime: stat.mtime,
            inserted_at: now,
        });
        (file.byte_len() <= max_bytes).then_some(file)
    }

    fn insert_entry(&mut self, canonical: PathBuf, file: Arc<CachedFile>, now: Instant) -> bool {
        let byte_len = file.byte_len();
        if byte_len > self.max_bytes {
            return false;
        }
        self.remove_key(&canonical);
        while self.total_bytes.saturating_add(byte_len) > self.max_bytes {
            let Some(evicted) = self.order.pop_front() else {
                break;
            };
            if let Some(entry) = self.entries.remove(&evicted) {
                self.total_bytes = self.total_bytes.saturating_sub(entry.file.byte_len());
            }
        }
        self.total_bytes = self.total_bytes.saturating_add(byte_len);
        self.entries.insert(canonical.clone(), CacheEntry { file, last_used: now });
        self.order.push_back(canonical);
        true
    }

    /// Returns the cached file for `path`, loading it from disk on a miss.
    ///
    /// Returns `None` when the file cannot be stat'd, is not a regular file,
    /// exceeds `BRIDGE_READ_MAX_BYTES`, is not UTF-8, or would exceed the
    /// cache byte budget. Callers then fall back to the streaming disk read.
    #[cfg(test)]
    pub(crate) fn get_or_load(&mut self, path: &Path) -> Option<Arc<CachedFile>> {
        self.get_or_load_at(path, Instant::now())
    }

    #[cfg(test)]
    fn get_or_load_at(&mut self, path: &Path, now: Instant) -> Option<Arc<CachedFile>> {
        let canonical = std::fs::canonicalize(path).ok()?;
        let metadata = std::fs::metadata(&canonical).ok()?;
        if !metadata.is_file() {
            return None;
        }
        let stat = file_stat(&metadata);
        if let Some(hit) = self.lookup_hit(&canonical, stat, now) {
            return Some(hit);
        }
        self.remove_key(&canonical);
        let file = Self::load_cached_file(&canonical, stat, self.max_bytes, now)?;
        self.insert_entry(canonical, Arc::clone(&file), now);
        Some(file)
    }

    fn touch(&mut self, canonical: &Path) {
        self.order.retain(|key| key != canonical);
        self.order.push_back(canonical.to_path_buf());
    }

    fn remove_key(&mut self, key: &Path) {
        if let Some(entry) = self.entries.remove(key) {
            self.total_bytes = self.total_bytes.saturating_sub(entry.file.byte_len());
        }
        self.order.retain(|existing| existing != key);
    }

    #[cfg(test)]
    fn cached_count(&self) -> usize {
        self.entries.len()
    }
}

fn line_offsets(content: &str) -> Vec<usize> {
    let mut offsets = Vec::new();
    offsets.push(0);
    for (index, byte) in content.bytes().enumerate() {
        if byte == b'\n' && index + 1 < content.len() {
            offsets.push(index + 1);
        }
    }
    offsets
}

fn file_stat(metadata: &std::fs::Metadata) -> FileStat {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        FileStat {
            dev: metadata.dev(),
            ino: metadata.ino(),
            len: metadata.len(),
            mtime: i128::from(metadata.mtime()) * 1_000_000_000 + i128::from(metadata.mtime_nsec()),
        }
    }
    #[cfg(not(unix))]
    {
        let mtime = metadata
            .modified()
            .ok()
            .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|duration| duration.as_nanos() as i128)
            .unwrap_or_default();
        FileStat { dev: 0, ino: 0, len: metadata.len(), mtime }
    }
}

#[derive(Default)]
struct InflightLoadState {
    done: bool,
    result: Option<Option<Arc<CachedFile>>>,
}

#[derive(Default)]
struct InflightLoad {
    state: Mutex<InflightLoadState>,
    ready: Condvar,
}

/// Thread-safe cache wrapper used by the UI read paths and background worker
/// pool. Disk I/O runs outside the cache lock and identical concurrent loads
/// coalesce through an in-flight table keyed by canonical path.
pub(crate) struct SharedEphemeralFileCache {
    inner: Mutex<EphemeralFileCache>,
    inflight: Mutex<HashMap<PathBuf, Arc<InflightLoad>>>,
    #[cfg(test)]
    disk_loads: AtomicUsize,
    #[cfg(test)]
    load_delay: Mutex<Option<Duration>>,
}

impl std::fmt::Debug for SharedEphemeralFileCache {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SharedEphemeralFileCache").finish_non_exhaustive()
    }
}

impl SharedEphemeralFileCache {
    pub(crate) fn new() -> Self {
        Self {
            inner: Mutex::new(EphemeralFileCache::new()),
            inflight: Mutex::new(HashMap::new()),
            #[cfg(test)]
            disk_loads: AtomicUsize::new(0),
            #[cfg(test)]
            load_delay: Mutex::new(None),
        }
    }

    pub(crate) fn clear(&self) {
        lock(&self.inner).clear();
    }

    pub(crate) fn invalidate(&self, path: &Path) {
        lock(&self.inner).invalidate(path);
    }

    pub(crate) fn get_or_load(&self, path: &Path) -> Option<Arc<CachedFile>> {
        let now = Instant::now();
        let canonical = std::fs::canonicalize(path).ok()?;
        let metadata = std::fs::metadata(&canonical).ok()?;
        if !metadata.is_file() {
            return None;
        }
        let stat = file_stat(&metadata);
        {
            let mut cache = lock(&self.inner);
            if let Some(hit) = cache.lookup_hit(&canonical, stat, now) {
                return Some(hit);
            }
        }
        let (inflight, leader) = {
            let mut table = lock(&self.inflight);
            if let Some(existing) = table.get(&canonical) {
                (Arc::clone(existing), false)
            } else {
                let new = Arc::new(InflightLoad::default());
                table.insert(canonical.clone(), Arc::clone(&new));
                (new, true)
            }
        };
        if !leader {
            let mut state = lock(&inflight.state);
            while !state.done {
                state = inflight.ready.wait(state).unwrap_or_else(|error| error.into_inner());
            }
            return state.result.clone().flatten();
        }

        // Re-check after claiming leadership so a caller that raced with a
        // completing leader hits the cache instead of loading twice.
        let hit = lock(&self.inner).lookup_hit(&canonical, stat, now);
        let loaded = if hit.is_some() {
            hit
        } else {
            let max_bytes = lock(&self.inner).max_bytes;
            #[cfg(test)]
            {
                let delay = *lock(&self.load_delay);
                if let Some(delay) = delay {
                    std::thread::sleep(delay);
                }
            }
            let loaded = EphemeralFileCache::load_cached_file(&canonical, stat, max_bytes, now);
            #[cfg(test)]
            self.disk_loads.fetch_add(1, Ordering::SeqCst);
            if let Some(file) = &loaded {
                lock(&self.inner).insert_entry(canonical.clone(), Arc::clone(file), now);
            }
            loaded
        };
        {
            let mut state = lock(&inflight.state);
            state.result = Some(loaded.clone());
            state.done = true;
            inflight.ready.notify_all();
        }
        lock(&self.inflight).remove(&canonical);
        loaded
    }

    #[cfg(test)]
    pub(crate) fn disk_load_count(&self) -> usize {
        self.disk_loads.load(Ordering::SeqCst)
    }

    #[cfg(test)]
    pub(crate) fn set_load_delay(&self, delay: Duration) {
        *lock(&self.load_delay) = Some(delay);
    }
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;
    use crate::app::agent_bridge::read::read_disk_text_window;

    fn write_file(path: &Path, content: &str) {
        std::fs::write(path, content).expect("write test file");
    }

    #[test]
    fn cache_hit_reuses_entry_and_stat_change_reloads() {
        let temp = tempfile::tempdir().expect("tempdir");
        let path = temp.path().join("file.txt");
        write_file(&path, "one\ntwo\n");
        let mut cache = EphemeralFileCache::new();
        let first = cache.get_or_load(&path).expect("loads");
        let second = cache.get_or_load(&path).expect("hit");
        assert!(Arc::ptr_eq(&first, &second), "unchanged file must hit cache");
        assert_eq!(first.revision_id, text_revision_id("one\ntwo\n"));

        write_file(&path, "one\ntwo\nthree\n");
        let third = cache.get_or_load(&path).expect("reloads after edit");
        assert!(!Arc::ptr_eq(&first, &third), "stat change must miss cache");
        assert_eq!(third.content, "one\ntwo\nthree\n");
        assert_eq!(third.revision_id, text_revision_id(&third.content));
    }

    #[test]
    fn stat_change_on_replace_invalidates_cached_bytes() {
        let temp = tempfile::tempdir().expect("tempdir");
        let path = temp.path().join("file.txt");
        write_file(&path, "original\n");
        let mut cache = EphemeralFileCache::new();
        let first = cache.get_or_load(&path).expect("loads");

        let replacement = temp.path().join("replacement.txt");
        write_file(&replacement, "replaced\n");
        std::fs::rename(&replacement, &path).expect("replace file");
        let second = cache.get_or_load(&path).expect("reloads after replace");
        assert!(!Arc::ptr_eq(&first, &second), "replacement must invalidate");
        assert_eq!(second.content, "replaced\n");
    }

    #[test]
    fn non_utf8_and_oversized_files_are_skipped() {
        let temp = tempfile::tempdir().expect("tempdir");
        let binary = temp.path().join("binary.bin");
        std::fs::write(&binary, [0xff, 0xfe, 0xfd]).expect("write binary");
        let huge = temp.path().join("huge.txt");
        std::fs::write(&huge, vec![b'a'; BRIDGE_READ_MAX_BYTES + 1]).expect("write huge");
        let mut cache = EphemeralFileCache::new();
        assert!(cache.get_or_load(&binary).is_none(), "non-UTF-8 is not cached");
        assert!(cache.get_or_load(&huge).is_none(), "oversized files are not cached");
        assert_eq!(cache.cached_count(), 0);
    }

    #[test]
    fn line_windows_match_disk_streaming_and_clamp_beyond_eof() {
        let temp = tempfile::tempdir().expect("tempdir");
        let mut cache = EphemeralFileCache::new();
        for (index, content) in
            ["one\ntwo\nthree\n", "one\ntwo\nthree", "", "\n", "one\n\ntwo\n", "α\nβ\n"]
                .into_iter()
                .enumerate()
        {
            let path = temp.path().join(format!("window-{index}.txt"));
            write_file(&path, content);
            let cached = cache.get_or_load(&path).expect("caches small UTF-8 file");
            for line in [None, Some(1), Some(2), Some(3), Some(150)] {
                for limit in [None, Some(0), Some(1), Some(2), Some(5)] {
                    assert_eq!(
                        cached.window(line, limit).expect("cached window"),
                        read_disk_text_window(&path, line, limit).expect("disk window"),
                        "content={content:?} line={line:?} limit={limit:?}",
                    );
                }
            }
            assert_eq!(cached.window(Some(150), Some(5)).expect("beyond EOF"), "");
        }
    }

    #[test]
    fn byte_budget_evicts_least_recently_used_entry() {
        let temp = tempfile::tempdir().expect("tempdir");
        let a = temp.path().join("a.txt");
        let b = temp.path().join("b.txt");
        let c = temp.path().join("c.txt");
        write_file(&a, &"a".repeat(200));
        write_file(&b, &"b".repeat(200));
        write_file(&c, &"c".repeat(200));
        let max_bytes = 600;
        let mut cache = EphemeralFileCache::with_limits(max_bytes, Duration::from_secs(30));
        let first_a = cache.get_or_load(&a).expect("a caches");
        let first_b = cache.get_or_load(&b).expect("b caches");
        assert_eq!(cache.cached_count(), 2);
        let hit_a = cache.get_or_load(&a).expect("a hit");
        assert!(Arc::ptr_eq(&first_a, &hit_a));
        let _c = cache.get_or_load(&c).expect("c caches");
        assert!(cache.total_bytes <= max_bytes, "byte budget respected");
        assert_eq!(cache.cached_count(), 2, "one entry evicted");
        assert!(Arc::ptr_eq(&first_a, &cache.get_or_load(&a).expect("a still cached")));
        let reloaded_b = cache.get_or_load(&b).expect("b reloads");
        assert!(!Arc::ptr_eq(&first_b, &reloaded_b), "least recently used entry was evicted");
    }

    #[test]
    fn windowed_read_scales_as_o1_slice_on_cached_large_file() {
        let line_count = 200_000usize;
        let content = "line\n".repeat(line_count);
        let file = CachedFile {
            line_offsets: line_offsets(&content),
            revision_id: text_revision_id(&content),
            content,
            dev: 0,
            ino: 0,
            len: 0,
            mtime: 0,
            inserted_at: Instant::now(),
        };
        assert_eq!(file.line_count(), line_count);
        assert_eq!(file.window(Some(line_count as u32), Some(1)).expect("tail"), "line");

        let started = Instant::now();
        for index in 0..10_000usize {
            let line = ((index * 7919) % line_count) as u32 + 1;
            let text = file.window(Some(line), Some(1)).expect("window");
            std::hint::black_box(&text);
            assert_eq!(text, "line");
        }
        let elapsed = started.elapsed();
        assert!(
            elapsed < Duration::from_secs(5),
            "10k cached window slices must be O(1), took {elapsed:?}"
        );
    }

    #[test]
    fn shared_cache_coalesces_concurrent_identical_loads() {
        let temp = tempfile::tempdir().expect("tempdir");
        let path = temp.path().join("shared.txt");
        write_file(&path, "shared content\n");
        let cache = Arc::new(SharedEphemeralFileCache::new());
        cache.set_load_delay(Duration::from_millis(50));
        let barrier = Arc::new(std::sync::Barrier::new(8));
        let handles = (0..8)
            .map(|_| {
                let cache = Arc::clone(&cache);
                let barrier = Arc::clone(&barrier);
                let path = path.clone();
                std::thread::spawn(move || {
                    barrier.wait();
                    cache.get_or_load(&path).expect("shared load")
                })
            })
            .collect::<Vec<_>>();
        let files = handles
            .into_iter()
            .map(|handle| handle.join().expect("loader thread"))
            .collect::<Vec<_>>();
        assert_eq!(cache.disk_load_count(), 1, "identical reads coalesce to one disk load");
        assert!(files.iter().all(|file| Arc::ptr_eq(&files[0], file)));
        assert!(Arc::ptr_eq(&files[0], &cache.get_or_load(&path).expect("cached hit")));
        assert_eq!(cache.disk_load_count(), 1);
    }

    #[test]
    fn singleflight_coalesces_canonical_symlink_aliases() {
        let temp = tempfile::tempdir().expect("tempdir");
        let path = temp.path().join("real.txt");
        write_file(&path, "alias content\n");
        #[cfg(unix)]
        let alias = {
            let alias = temp.path().join("alias.txt");
            std::os::unix::fs::symlink(&path, &alias).expect("symlink");
            alias
        };
        #[cfg(not(unix))]
        let alias = path.clone();

        let cache = Arc::new(SharedEphemeralFileCache::new());
        cache.set_load_delay(Duration::from_millis(50));
        let barrier = Arc::new(std::sync::Barrier::new(4));
        let handles = (0..4)
            .map(|index| {
                let cache = Arc::clone(&cache);
                let barrier = Arc::clone(&barrier);
                let target = if index % 2 == 0 { alias.clone() } else { path.clone() };
                std::thread::spawn(move || {
                    barrier.wait();
                    cache.get_or_load(&target).expect("shared load")
                })
            })
            .collect::<Vec<_>>();
        let files = handles
            .into_iter()
            .map(|handle| handle.join().expect("loader thread"))
            .collect::<Vec<_>>();
        assert_eq!(
            cache.disk_load_count(),
            1,
            "symlink and target canonicalize to one singleflight key"
        );
        assert!(files.iter().all(|file| Arc::ptr_eq(&files[0], file)));
    }

    #[test]
    fn idle_ttl_expires_entries_and_clear_and_invalidate_remove_them() {
        let temp = tempfile::tempdir().expect("tempdir");
        let path = temp.path().join("ttl.txt");
        write_file(&path, "ttl\n");
        let mut cache = EphemeralFileCache::with_limits(1024, Duration::from_secs(30));
        let t0 = Instant::now();
        let first = cache.get_or_load_at(&path, t0).expect("loads");
        let fresh = cache.get_or_load_at(&path, t0 + Duration::from_secs(20)).expect("hit");
        assert!(Arc::ptr_eq(&first, &fresh));
        let expired = cache.get_or_load_at(&path, t0 + Duration::from_secs(60)).expect("reloads");
        assert!(!Arc::ptr_eq(&first, &expired), "idle TTL expiry must reload");

        cache.invalidate(&path);
        assert_eq!(cache.cached_count(), 0);
        let after_invalidate = cache.get_or_load(&path).expect("reloads");
        assert!(!Arc::ptr_eq(&expired, &after_invalidate));

        cache.clear();
        assert_eq!(cache.cached_count(), 0);
        assert_eq!(cache.total_bytes, 0);
    }
}
