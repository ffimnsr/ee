//! Directory/search proxy snapshots and path/glob helpers.
//!
//! UI-thread code prepares scope checks and open-buffer snapshots; the
//! background read worker owns disk walks, file reads, and serialization.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::time::Duration;

use ee_agent_host::AgentError;
use globset::Glob;
use ignore::WalkBuilder;

use super::super::*;

#[cfg(test)]
use super::write::ActionLogEntry;

/// Cap on entries returned by one `ee_list_directory` call.
pub(super) const PROXY_LIST_DIRECTORY_LIMIT: usize = 500;
/// Cap on matches returned by one `ee_search_files` call.
pub(super) const PROXY_SEARCH_FILES_LIMIT: usize = 500;
/// Cap on matches returned by one `ee_search_text` call.
pub(super) const PROXY_SEARCH_TEXT_LIMIT: usize = 200;
/// Max visible context bytes returned for one `ee_search_text` match.
pub(super) const PROXY_SEARCH_TEXT_CONTEXT_BYTES: usize = 200;
/// Cap on diagnostics returned by one Phase 3 diagnostics tool.
pub(super) const PROXY_DIAGNOSTICS_LIMIT: usize = 500;
/// Cap on document symbols returned by one `ee_document_symbols` call.
pub(super) const PROXY_DOCUMENT_SYMBOLS_LIMIT: usize = 500;
/// Cap on references returned by one `ee_references` call.
pub(super) const PROXY_REFERENCES_LIMIT: usize = 500;
/// Cap on code actions returned by one `ee_list_code_actions` call.
pub(super) const PROXY_CODE_ACTIONS_LIMIT: usize = 100;
/// Cap on files returned by one rename preview.
pub(super) const PROXY_RENAME_FILES_LIMIT: usize = 100;
/// Cap on edits returned by one rename preview.
pub(super) const PROXY_RENAME_EDITS_LIMIT: usize = 1000;
/// Cap on symbols returned by one review-context request.
pub(super) const PROXY_REVIEW_SYMBOLS_LIMIT: usize = 500;
/// Cap on changed files queried for document symbols during review-context assembly.
pub(super) const PROXY_REVIEW_SYMBOL_FILE_LIMIT: usize = 32;
/// Max regex pattern length accepted by `ee_search_text_regex`.
pub(super) const PROXY_SEARCH_REGEX_MAX_PATTERN_BYTES: usize = 4096;
/// Max wall time spent in one regex search before fail-closed timeout.
pub(super) const PROXY_SEARCH_REGEX_TIMEOUT: Duration = Duration::from_secs(2);

impl App {
    /// Ensures live edits in open buffers are searchable beyond the viewport.
    ///
    /// Pristine buffers with partial line caches are searched from disk by the
    /// walker below instead of loading their whole document. Dirty partial
    /// buffers are synced from the core so unsaved edits stay searchable.
    pub(super) fn prepare_open_buffers_for_search(&mut self) -> Result<(), AgentError> {
        let needs_sync = self.backend.all_bufs().iter().any(|buf| {
            buf.path.is_some() && !buf.is_vlf && !buf.pristine && !buf.is_fully_cached()
        });
        if !needs_sync {
            return Ok(());
        }
        self.backend
            .sync_pending_events_for_whole_document()
            .map_err(|error| AgentError::Io(format!("cannot load open editor buffers: {error}")))?;
        if let Some(buf) = self.backend.all_bufs().iter().find(|buf| {
            buf.path.is_some() && !buf.is_vlf && !buf.pristine && !buf.is_fully_cached()
        }) {
            let path =
                buf.path.as_deref().map(|path| path.display().to_string()).unwrap_or_default();
            return Err(AgentError::Io(format!("open editor buffer is not fully loaded: {path}")));
        }
        Ok(())
    }

    /// The recorded agent file operations (test assertion surface).
    #[cfg(test)]
    pub(crate) fn agents_action_log(&self) -> &[ActionLogEntry] {
        &self.agents.action_log
    }
}

pub(super) fn visible_child_paths(dir: &Path) -> BTreeSet<PathBuf> {
    let mut visible = BTreeSet::new();
    let walker = WalkBuilder::new(dir)
        .max_depth(Some(1))
        .hidden(true)
        .ignore(true)
        .git_ignore(true)
        .git_exclude(true)
        .parents(true)
        .build();
    for entry in walker.flatten() {
        if entry.depth() == 0 {
            continue;
        }
        let path = entry.into_path();
        if path.parent() == Some(dir) {
            visible.insert(path);
        }
    }
    visible
}

pub(super) fn visible_descendant_paths(root: &Path) -> BTreeSet<PathBuf> {
    let mut visible = BTreeSet::new();
    let walker = WalkBuilder::new(root)
        .hidden(true)
        .ignore(true)
        .git_ignore(true)
        .git_exclude(true)
        .parents(true)
        .build();
    for entry in walker.flatten() {
        if entry.file_type().is_some_and(|ft| ft.is_file()) {
            visible.insert(entry.into_path());
        }
    }
    visible
}

pub(super) fn is_hidden_path(path: &Path) -> bool {
    path.file_name().and_then(|name| name.to_str()).is_some_and(|name| name.starts_with('.'))
}

pub(super) fn file_kind(path: &Path) -> String {
    match std::fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_symlink() => String::from("symlink"),
        Ok(metadata) if metadata.is_dir() => String::from("directory"),
        Ok(metadata) if metadata.is_file() => String::from("file"),
        Ok(_) => String::from("other"),
        Err(_) => String::from("other"),
    }
}

pub(super) fn entry_size(path: &Path) -> u64 {
    std::fs::symlink_metadata(path).map(|metadata| metadata.len()).unwrap_or(0)
}

pub(super) fn buffer_visible_size(buf: &crate::buffer::BufState) -> u64 {
    if buf.is_vlf {
        return 0;
    }
    buf.lines.iter().map(|line| line.len() + 1).sum::<usize>() as u64
}

pub(super) type PathMatcher = Box<dyn Fn(&Path, &Path) -> bool + Send + Sync>;

pub(super) fn build_path_matcher(pattern: &str) -> Result<PathMatcher, AgentError> {
    if pattern.chars().any(|ch| matches!(ch, '*' | '?' | '[' | '{')) {
        let glob = Glob::new(pattern)
            .map_err(|error| AgentError::invalid_params(format!("invalid glob pattern: {error}")))?
            .compile_matcher();
        Ok(Box::new(move |rel, path| glob.is_match(rel) || glob.is_match(path)))
    } else {
        let literal = pattern.to_string();
        Ok(Box::new(move |rel, path| {
            let rel = rel.to_string_lossy();
            let path_text = path.to_string_lossy();
            let file_name = path.file_name().and_then(|name| name.to_str()).unwrap_or_default();
            rel.contains(&literal) || path_text.contains(&literal) || file_name.contains(&literal)
        }))
    }
}

pub(super) fn compile_search_regex(pattern: &str) -> Result<regex::Regex, AgentError> {
    if pattern.is_empty() {
        return Err(AgentError::invalid_params("pattern must not be empty"));
    }
    if pattern.len() > PROXY_SEARCH_REGEX_MAX_PATTERN_BYTES {
        return Err(AgentError::invalid_params(format!(
            "regex pattern exceeds {} bytes",
            PROXY_SEARCH_REGEX_MAX_PATTERN_BYTES
        )));
    }
    regex::RegexBuilder::new(pattern)
        .unicode(true)
        .size_limit(1 << 20)
        .dfa_size_limit(1 << 22)
        .build()
        .map_err(|error| AgentError::invalid_params(format!("invalid regex pattern: {error}")))
}

pub(super) fn trim_search_context(line: &str, query: &str) -> String {
    let Some(start) = line.find(query) else {
        return truncate_chars(line, PROXY_SEARCH_TEXT_CONTEXT_BYTES);
    };
    let end = start.saturating_add(query.len());
    let left_budget = PROXY_SEARCH_TEXT_CONTEXT_BYTES / 2;
    let right_budget = PROXY_SEARCH_TEXT_CONTEXT_BYTES.saturating_sub(left_budget);
    let left_start = previous_char_boundary(line, start.saturating_sub(left_budget));
    let right_end = next_char_boundary(line, (end + right_budget).min(line.len()));
    let mut context = line[left_start..right_end].to_string();
    if left_start > 0 {
        context = format!("…{context}");
    }
    if right_end < line.len() {
        context.push('…');
    }
    context
}

pub(super) fn trim_regex_context(line: &str, regex: &regex::Regex) -> String {
    regex.find(line).map_or_else(
        || truncate_chars(line, PROXY_SEARCH_TEXT_CONTEXT_BYTES),
        |found| trim_search_context(line, found.as_str()),
    )
}

pub(super) fn next_char_boundary(text: &str, mut index: usize) -> usize {
    while index < text.len() && !text.is_char_boundary(index) {
        index += 1;
    }
    index
}

pub(super) fn truncate_chars(text: &str, max_bytes: usize) -> String {
    if text.len() <= max_bytes {
        return text.to_string();
    }
    let mut cut = max_bytes;
    while cut > 0 && !text.is_char_boundary(cut) {
        cut -= 1;
    }
    let mut truncated = text[..cut].to_string();
    if cut < text.len() {
        truncated.push('…');
    }
    truncated
}

/// Equivalent-path check: canonical equality when both resolve, lexical
/// equality otherwise.
pub(super) fn paths_equivalent(a: &Path, b: &Path) -> bool {
    if let (Ok(ca), Ok(cb)) = (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        return ca == cb;
    }
    a == b
}
