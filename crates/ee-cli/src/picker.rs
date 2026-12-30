//! Picker overlay: file picker, buffer picker, live grep.
//!
//! All expensive I/O (walking the filesystem, grepping) is done synchronously
//! in `new_*` constructors because the pickers are only opened by an explicit
//! user action and the UI is blocked during construction anyway.  Result sets
//! are capped to avoid unbounded memory usage.

use std::path::{Path, PathBuf};
use std::sync::mpsc as std_mpsc;

use ee_plugin_api::model::{CodeAction as CodeActionDescriptor, SymbolItem};
use grep_regex::RegexMatcherBuilder;
use grep_searcher::{BinaryDetection, SearcherBuilder, sinks::UTF8};
use ignore::WalkBuilder;

use crate::backend::CompletionSuggestion;

use crate::buffer::BufferId;

// ── Public types ──────────────────────────────────────────────────────────────

/// What kind of items a picker is showing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PickerKind {
    Files,
    Buffers,
    LiveGrep,
    Help,
    Completions,
    CodeActions,
    Symbols,
    Locations,
    CommandHistory,
    UndoList,
    DiffTarget,
    DiffLog,
    DiffFile,
    #[cfg(feature = "agents")]
    AgentThreads,
    #[cfg(feature = "agents")]
    AgentArchive,
    #[cfg(feature = "agents")]
    AgentServers,
    #[cfg(feature = "agents")]
    AgentSetup,
    #[cfg(feature = "agents")]
    AgentModels,
    #[cfg(feature = "agents")]
    AgentMentions,
    #[cfg(feature = "agents")]
    AgentQueue,
}

/// Marks an agent-archive choice as an archived entry. Open-session choices
/// stay below this bit, so a background thread registration cannot shift an
/// archived row onto an open one.
#[cfg(feature = "agents")]
pub(crate) const AGENT_ARCHIVE_CHOICE_TAG: usize = 1 << (usize::BITS - 1);

/// Marks an `AgentThreads` choice as an ACP-listed session that is not open
/// locally. Local thread indices stay below this bit, and it never collides
/// with [`AGENT_ARCHIVE_CHOICE_TAG`].
#[cfg(feature = "agents")]
pub(crate) const AGENT_REMOTE_SESSION_CHOICE_TAG: usize = 1 << (usize::BITS - 2);

/// A single entry in a picker list.
#[derive(Debug, Clone)]
pub(crate) struct PickerItem {
    /// Primary text rendered in the list row.
    pub(crate) label: String,
    /// Short annotation rendered on the right side (directory, match context).
    pub(crate) detail: Option<String>,
    /// Filesystem path for file / grep results.
    pub(crate) path: Option<PathBuf>,
    /// Buffer to switch to for buffer pickers.
    pub(crate) buf_id: Option<BufferId>,
    /// 0-based line offset inside `path` for grep results.
    pub(crate) line: Option<usize>,
    /// 0-based byte column for navigation targets.
    pub(crate) col: Option<usize>,
    /// Picker-specific selection payload used by confirm handlers.
    pub(crate) choice_index: Option<usize>,
}

/// Picker overlay state.
#[derive(Debug)]
pub(crate) struct PickerState {
    pub(crate) kind: PickerKind,
    pub(crate) title: String,
    /// Text the user has typed since the picker opened.
    pub(crate) query: String,
    /// Root directory used for filesystem walks.
    cwd: PathBuf,
    /// All candidates (pre-filtered for LiveGrep, full list otherwise).
    items: Vec<PickerItem>,
    /// Indices into `items` that match the current `query`.
    pub(crate) filtered: Vec<usize>,
    /// Currently highlighted row within `filtered`.
    pub(crate) selected: usize,
    /// In-flight background live-grep result.  Only one walk runs at a time;
    /// newer queries replace the result once the current walk completes.
    grep_rx: Option<std_mpsc::Receiver<(String, Vec<PickerItem>)>>,
}

impl Clone for PickerState {
    fn clone(&self) -> Self {
        Self {
            kind: self.kind,
            title: self.title.clone(),
            query: self.query.clone(),
            cwd: self.cwd.clone(),
            items: self.items.clone(),
            filtered: self.filtered.clone(),
            selected: self.selected,
            grep_rx: None,
        }
    }
}

impl PickerState {
    /// Open a file picker rooted at `cwd`.
    pub(crate) fn new_files(cwd: PathBuf) -> Self {
        let items = collect_files(&cwd);
        let filtered = (0..items.len()).collect();
        Self {
            kind: PickerKind::Files,
            title: "Files".to_owned(),
            query: String::new(),
            cwd,
            items,
            filtered,
            selected: 0,
            grep_rx: None,
        }
    }

    /// Open a buffer picker from the given `(id, title, path)` triples.
    pub(crate) fn new_buffers(
        bufs: impl IntoIterator<Item = (BufferId, String, Option<PathBuf>)>,
    ) -> Self {
        let items: Vec<PickerItem> = bufs
            .into_iter()
            .map(|(id, title, path)| PickerItem {
                detail: path.as_ref().and_then(|p| p.to_str()).map(str::to_owned),
                label: title,
                path,
                buf_id: Some(id),
                line: None,
                col: None,
                choice_index: None,
            })
            .collect();
        let filtered = (0..items.len()).collect();
        Self {
            kind: PickerKind::Buffers,
            title: "Buffers".to_owned(),
            query: String::new(),
            cwd: PathBuf::from("."),
            items,
            filtered,
            selected: 0,
            grep_rx: None,
        }
    }

    /// Open a live-grep picker with an optional seed query.
    pub(crate) fn new_grep(initial_query: String, cwd: PathBuf) -> Self {
        let items =
            if initial_query.is_empty() { Vec::new() } else { grep_files(&initial_query, &cwd) };
        let filtered = (0..items.len()).collect();
        Self {
            kind: PickerKind::LiveGrep,
            title: "Live Grep".to_owned(),
            query: initial_query,
            cwd,
            items,
            filtered,
            selected: 0,
            grep_rx: None,
        }
    }

    /// Open a static help or discovery picker.
    pub(crate) fn new_help(
        title: impl Into<String>,
        lines: impl IntoIterator<Item = impl Into<String>>,
    ) -> Self {
        let items: Vec<PickerItem> = lines
            .into_iter()
            .map(|line| PickerItem {
                label: line.into(),
                detail: None,
                path: None,
                buf_id: None,
                line: None,
                col: None,
                choice_index: None,
            })
            .collect();
        let filtered = (0..items.len()).collect();
        let selected = items
            .iter()
            .position(|item| Self::first_help_command(&item.label).is_some())
            .unwrap_or(0);
        Self {
            kind: PickerKind::Help,
            title: title.into(),
            query: String::new(),
            cwd: PathBuf::from("."),
            items,
            filtered,
            selected,
            grep_rx: None,
        }
    }

    /// Open a picker from pre-built items with a fixed kind and title.
    pub(crate) fn new_items(
        kind: PickerKind,
        title: impl Into<String>,
        items: Vec<PickerItem>,
    ) -> Self {
        let filtered = (0..items.len()).collect();
        Self {
            kind,
            title: title.into(),
            query: String::new(),
            cwd: PathBuf::from("."),
            items,
            filtered,
            selected: 0,
            grep_rx: None,
        }
    }

    /// Extracts the first editor (`:`) or agent (`/`) command from a help row.
    pub(crate) fn first_help_command(label: &str) -> Option<(char, &str)> {
        label.split_whitespace().find_map(|token| {
            let prefix = token.chars().next()?;
            if prefix != ':' && prefix != '/' {
                return None;
            }
            let alias = token[1..].trim_end_matches(['/', ',', '|']);
            (!alias.is_empty()).then_some((prefix, alias))
        })
    }

    /// Open the undo-history picker from the given entries, oldest first.
    /// `current` is the index of the current state within `items` (the row
    /// preselected when the picker opens).
    pub(crate) fn new_undo_list(items: Vec<PickerItem>, current: usize) -> Self {
        let filtered = (0..items.len()).collect();
        let selected = current.min(items.len().saturating_sub(1));
        Self {
            kind: PickerKind::UndoList,
            title: "Undo List".to_owned(),
            query: String::new(),
            cwd: PathBuf::from("."),
            items,
            filtered,
            selected,
            grep_rx: None,
        }
    }

    /// Open the command-history window (`q:`) from the given entries,
    /// newest first.  Confirming an entry pre-fills the command line.
    pub(crate) fn new_command_history(entries: impl IntoIterator<Item = String>) -> Self {
        let items: Vec<PickerItem> = entries
            .into_iter()
            .map(|label| PickerItem {
                label,
                detail: None,
                path: None,
                buf_id: None,
                line: None,
                col: None,
                choice_index: None,
            })
            .collect();
        let filtered = (0..items.len()).collect();
        Self {
            kind: PickerKind::CommandHistory,
            title: String::from("Command History"),
            query: String::new(),
            cwd: PathBuf::from("."),
            items,
            filtered,
            selected: 0,
            grep_rx: None,
        }
    }

    pub(crate) fn new_completions(items: &[CompletionSuggestion]) -> Self {
        let items: Vec<PickerItem> = items
            .iter()
            .enumerate()
            .map(|(index, item)| PickerItem {
                label: item.label.clone(),
                detail: item.detail.clone(),
                path: None,
                buf_id: None,
                line: None,
                col: None,
                choice_index: Some(index + 1),
            })
            .collect();
        let filtered = (0..items.len()).collect();
        Self {
            kind: PickerKind::Completions,
            title: String::from("Completions"),
            query: String::new(),
            cwd: PathBuf::from("."),
            items,
            filtered,
            selected: 0,
            grep_rx: None,
        }
    }

    pub(crate) fn new_code_actions(actions: &[CodeActionDescriptor]) -> Self {
        let items: Vec<PickerItem> = actions
            .iter()
            .enumerate()
            .map(|(index, action)| PickerItem {
                label: action.title.clone(),
                detail: None,
                path: None,
                buf_id: None,
                line: None,
                col: None,
                choice_index: Some(index + 1),
            })
            .collect();
        let filtered = (0..items.len()).collect();
        Self {
            kind: PickerKind::CodeActions,
            title: String::from("Code Actions"),
            query: String::new(),
            cwd: PathBuf::from("."),
            items,
            filtered,
            selected: 0,
            grep_rx: None,
        }
    }

    /// Open a symbol picker from LSP document/workspace symbol results.
    pub(crate) fn new_symbols(title: impl Into<String>, symbols: Vec<SymbolItem>) -> Self {
        let mut items = Vec::new();
        append_symbol_items(&symbols, 0, &mut items);
        let filtered = (0..items.len()).collect();
        Self {
            kind: PickerKind::Symbols,
            title: title.into(),
            query: String::new(),
            cwd: PathBuf::from("."),
            items,
            filtered,
            selected: 0,
            grep_rx: None,
        }
    }

    pub(crate) fn new_locations(title: impl Into<String>, items: Vec<PickerItem>) -> Self {
        let filtered = (0..items.len()).collect();
        Self {
            kind: PickerKind::Locations,
            title: title.into(),
            query: String::new(),
            cwd: PathBuf::from("."),
            items,
            filtered,
            selected: 0,
            grep_rx: None,
        }
    }

    #[cfg(feature = "agents")]
    pub(crate) fn new_agent_threads(items: Vec<PickerItem>) -> Self {
        let filtered = (0..items.len()).collect();
        Self {
            kind: PickerKind::AgentThreads,
            title: String::from("Agent Sessions"),
            query: String::new(),
            cwd: PathBuf::from("."),
            items,
            filtered,
            selected: 0,
            grep_rx: None,
        }
    }

    /// Replaces the items of an open agent-session picker, keeping the filter
    /// query. Used when an asynchronous `session/list` reply adds remote rows.
    #[cfg(feature = "agents")]
    pub(crate) fn replace_agent_thread_items(&mut self, items: Vec<PickerItem>) {
        if self.kind != PickerKind::AgentThreads {
            return;
        }
        self.items = items;
        self.refresh();
    }

    #[cfg(feature = "agents")]
    pub(crate) fn new_agent_archive(items: Vec<PickerItem>) -> Self {
        let filtered = (0..items.len()).collect();
        Self {
            kind: PickerKind::AgentArchive,
            title: String::from("Sessions"),
            query: String::new(),
            cwd: PathBuf::from("."),
            items,
            filtered,
            selected: 0,
            grep_rx: None,
        }
    }

    #[cfg(feature = "agents")]
    pub(crate) fn new_agent_setup(items: Vec<PickerItem>) -> Self {
        let filtered = (0..items.len()).collect();
        Self {
            kind: PickerKind::AgentSetup,
            title: String::from("Set Up an Agent"),
            query: String::new(),
            cwd: PathBuf::from("."),
            items,
            filtered,
            selected: 0,
            grep_rx: None,
        }
    }

    #[cfg(feature = "agents")]
    pub(crate) fn new_agent_servers(items: Vec<PickerItem>) -> Self {
        let filtered = (0..items.len()).collect();
        Self {
            kind: PickerKind::AgentServers,
            title: String::from("New Agent Session"),
            query: String::new(),
            cwd: PathBuf::from("."),
            items,
            filtered,
            selected: 0,
            grep_rx: None,
        }
    }

    #[cfg(feature = "agents")]
    pub(crate) fn new_agent_models(items: Vec<PickerItem>, selected: usize) -> Self {
        let filtered: Vec<usize> = (0..items.len()).collect();
        let selected = selected.min(filtered.len().saturating_sub(1));
        Self {
            kind: PickerKind::AgentModels,
            title: String::from("Switch Model"),
            query: String::new(),
            cwd: PathBuf::from("."),
            items,
            filtered,
            selected,
            grep_rx: None,
        }
    }

    #[cfg(feature = "agents")]
    pub(crate) fn new_agent_mentions(items: Vec<PickerItem>) -> Self {
        let filtered: Vec<usize> = (0..items.len()).collect();
        Self {
            kind: PickerKind::AgentMentions,
            title: String::from("Insert Mention"),
            query: String::new(),
            cwd: PathBuf::from("."),
            items,
            filtered,
            selected: 0,
            grep_rx: None,
        }
    }

    /// Open the agent prompt-queue picker: pending steers and queued follow-ups.
    #[cfg(feature = "agents")]
    pub(crate) fn new_agent_queue(items: Vec<PickerItem>) -> Self {
        let filtered: Vec<usize> = (0..items.len()).collect();
        Self {
            kind: PickerKind::AgentQueue,
            title: String::from("Prompt Queue"),
            query: String::new(),
            cwd: PathBuf::from("."),
            items,
            filtered,
            selected: 0,
            grep_rx: None,
        }
    }

    /// Append a character to the query and update filtered results.
    pub(crate) fn push_char(&mut self, c: char) {
        self.query.push(c);
        self.refresh();
    }

    /// Remove the last character from the query and update filtered results.
    pub(crate) fn pop_char(&mut self) {
        self.query.pop();
        self.refresh();
    }

    /// Move the selection cursor up.
    pub(crate) fn move_up(&mut self) {
        if self.selected > 0 {
            self.selected -= 1;
        }
    }

    /// Move the selection cursor down.
    pub(crate) fn move_down(&mut self) {
        if self.selected + 1 < self.filtered.len() {
            self.selected += 1;
        }
    }

    /// Return the currently highlighted item, if any.
    pub(crate) fn selected_item(&self) -> Option<&PickerItem> {
        self.filtered.get(self.selected).map(|&i| &self.items[i])
    }

    /// Number of items visible after filtering.
    #[cfg(test)]
    pub(crate) fn visible_count(&self) -> usize {
        self.filtered.len()
    }

    /// Return a slice of display labels for `count` items starting at `offset`
    /// within the filtered list.
    pub(crate) fn visible_items_range(&self, offset: usize, count: usize) -> Vec<String> {
        self.filtered
            .iter()
            .skip(offset)
            .take(count)
            .map(|&i| self.items[i].label.clone())
            .collect()
    }

    // ── Private ───────────────────────────────────────────────────────────

    fn refresh(&mut self) {
        if matches!(self.kind, PickerKind::LiveGrep) {
            // Run grep off the UI thread; one walk at a time, and a stale
            // result is replaced by the latest query when it arrives.
            self.selected = 0;
            if self.query.is_empty() {
                self.items.clear();
                self.filtered.clear();
                return;
            }
            if self.grep_rx.is_none() {
                self.start_grep_worker();
            }
            return;
        }
        self.refilter();
        self.selected = 0;
    }

    fn start_grep_worker(&mut self) {
        if self.grep_rx.is_some() || self.query.is_empty() {
            return;
        }
        let query = self.query.clone();
        let cwd = self.cwd.clone();
        let (tx, rx) = std_mpsc::channel();
        let sent_query = query.clone();
        let spawned =
            std::thread::Builder::new().name(String::from("ee-picker-grep")).spawn(move || {
                let items = grep_files(&query, &cwd);
                let _ = tx.send((sent_query, items));
            });
        if spawned.is_ok() {
            self.grep_rx = Some(rx);
        }
    }

    /// Completes one background live-grep request (call once per UI tick).
    pub(crate) fn pump_background(&mut self) {
        if !matches!(self.kind, PickerKind::LiveGrep) {
            return;
        }
        let outcome = self.grep_rx.as_ref().map(|rx| rx.try_recv());
        match outcome {
            Some(Ok((query, items))) => {
                self.grep_rx = None;
                if self.query.is_empty() {
                    self.items.clear();
                    self.filtered.clear();
                    self.selected = 0;
                } else if query == self.query {
                    self.items = items;
                    self.filtered = (0..self.items.len()).collect();
                    self.selected = 0;
                } else {
                    self.start_grep_worker();
                }
            }
            Some(Err(std_mpsc::TryRecvError::Disconnected)) => {
                self.grep_rx = None;
            }
            Some(Err(std_mpsc::TryRecvError::Empty)) | None => {}
        }
    }

    /// Fuzzy-substring filter for Files/Buffers pickers.
    fn refilter(&mut self) {
        if self.query.is_empty() {
            self.filtered = (0..self.items.len()).collect();
        } else {
            let matcher = QueryMatcher::new(&self.query);
            self.filtered = self
                .items
                .iter()
                .enumerate()
                .filter(|(_, item)| matcher.matches(&item.label))
                .map(|(i, _)| i)
                .collect();
        }
        self.selected = 0;
    }
}

/// Linear-time case-insensitive substring matcher shared by one filter pass.
///
/// ASCII uses a KMP prefix table so each label is scanned once instead of
/// comparing every query-length window (which was O(label × query)).
struct QueryMatcher {
    lower_query: String,
    prefix: Vec<usize>,
}

impl QueryMatcher {
    fn new(query: &str) -> Self {
        let lower_query = query.to_lowercase();
        let prefix = if lower_query.is_ascii() {
            ascii_prefix_table(lower_query.as_bytes())
        } else {
            Vec::new()
        };
        Self { lower_query, prefix }
    }

    fn matches(&self, label: &str) -> bool {
        if self.lower_query.is_empty() {
            return true;
        }
        if label.is_ascii() && self.lower_query.is_ascii() {
            return ascii_contains_folded(
                label.as_bytes(),
                self.lower_query.as_bytes(),
                &self.prefix,
            );
        }
        label.to_lowercase().contains(&self.lower_query)
    }
}

fn ascii_prefix_table(needle: &[u8]) -> Vec<usize> {
    let mut prefix = vec![0usize; needle.len()];
    let mut matched = 0usize;
    for index in 1..needle.len() {
        let byte = needle[index].to_ascii_lowercase();
        while matched > 0 && needle[matched].to_ascii_lowercase() != byte {
            matched = prefix[matched - 1];
        }
        if needle[matched].to_ascii_lowercase() == byte {
            matched += 1;
            prefix[index] = matched;
        }
    }
    prefix
}

fn ascii_contains_folded(haystack: &[u8], needle: &[u8], prefix: &[usize]) -> bool {
    if needle.is_empty() {
        return true;
    }
    if needle.len() > haystack.len() {
        return false;
    }
    let mut matched = 0usize;
    for &byte in haystack {
        let byte = byte.to_ascii_lowercase();
        while matched > 0 && needle[matched].to_ascii_lowercase() != byte {
            matched = prefix[matched - 1];
        }
        if needle[matched].to_ascii_lowercase() == byte {
            matched += 1;
            if matched == needle.len() {
                return true;
            }
        }
    }
    false
}

const SYMBOL_PICKER_LIMIT: usize = 4_096;

fn append_symbol_items(symbols: &[SymbolItem], depth: usize, items: &mut Vec<PickerItem>) {
    for symbol in symbols {
        if items.len() >= SYMBOL_PICKER_LIMIT {
            return;
        }
        items.push(PickerItem {
            label: format!("{}{} ({})", "  ".repeat(depth.min(32)), symbol.name, symbol.kind),
            detail: Some(symbol.path.clone()),
            path: Some(PathBuf::from(&symbol.path)),
            buf_id: None,
            line: Some(symbol.line),
            col: Some(symbol.column),
            choice_index: None,
        });
        append_symbol_items(&symbol.children, depth + 1, items);
    }
}

// ── Filesystem helpers ────────────────────────────────────────────────────────

/// Maximum files returned by the file picker to keep UI responsive.
const FILE_LIMIT: usize = 10_000;

/// Collect all files reachable from `cwd`, honoring `.gitignore`.
fn collect_files(cwd: &Path) -> Vec<PickerItem> {
    let mut items = Vec::new();
    let walker = WalkBuilder::new(cwd).hidden(false).git_ignore(true).max_depth(Some(10)).build();
    for entry in walker.flatten() {
        if !entry.file_type().is_some_and(|ft| ft.is_file()) {
            continue;
        }
        let path = entry.into_path();
        if path.components().any(|component| component.as_os_str() == ".git") {
            continue;
        }
        let label = path.strip_prefix(cwd).unwrap_or(&path).to_string_lossy().into_owned();
        items.push(PickerItem {
            label,
            detail: None,
            path: Some(path),
            buf_id: None,
            line: None,
            col: None,
            choice_index: None,
        });
        if items.len() >= FILE_LIMIT {
            break;
        }
    }
    items
}

/// Maximum grep matches returned to prevent unbounded memory usage.
const GREP_LIMIT: usize = 500;

/// Search all files under `cwd` for lines containing `query` (case-insensitive).
///
/// Uses ripgrep crates so matching streams file content instead of loading whole
/// files into memory.
fn grep_files(query: &str, cwd: &Path) -> Vec<PickerItem> {
    if query.is_empty() {
        return Vec::new();
    }

    let Ok(matcher) =
        RegexMatcherBuilder::new().case_insensitive(true).build(&regex::escape(query))
    else {
        return Vec::new();
    };

    let mut items = Vec::new();
    let mut searcher = SearcherBuilder::new()
        .binary_detection(BinaryDetection::quit(b'\x00'))
        .line_number(true)
        .build();
    let walker = WalkBuilder::new(cwd).hidden(false).git_ignore(true).max_depth(Some(10)).build();
    for entry in walker.flatten() {
        if !entry.file_type().is_some_and(|ft| ft.is_file()) {
            continue;
        }
        let path = entry.into_path();
        if path.components().any(|component| component.as_os_str() == ".git") {
            continue;
        }
        let rel = path.strip_prefix(cwd).unwrap_or(&path).to_string_lossy().into_owned();

        let path_for_match = path.clone();
        let rel_for_match = rel.clone();
        let search_result = searcher.search_path(
            &matcher,
            &path,
            UTF8(|line_number, line| {
                let line_text = line.trim_end_matches(['\r', '\n']);
                items.push(PickerItem {
                    label: format!("{}:{}: {}", rel_for_match, line_number, line_text.trim()),
                    detail: Some(rel_for_match.clone()),
                    path: Some(path_for_match.clone()),
                    buf_id: None,
                    line: Some(line_number.saturating_sub(1) as usize),
                    col: Some(0),
                    choice_index: None,
                });
                Ok(items.len() < GREP_LIMIT)
            }),
        );
        if search_result.is_err() {
            continue;
        }
        if items.len() >= GREP_LIMIT {
            break;
        }
    }
    items
}

// ── Tests ─────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    use tempfile::tempdir;

    #[test]
    fn buffer_picker_filters_by_query() {
        let bufs = vec![
            (1u32, "main.rs".to_owned(), None),
            (2u32, "lib.rs".to_owned(), None),
            (3u32, "README.md".to_owned(), None),
        ];
        let mut picker = PickerState::new_buffers(bufs);
        assert_eq!(picker.visible_count(), 3);

        picker.push_char('r');
        // "main.rs", "lib.rs", "README.md" all contain 'r' (case-insensitive).
        assert_eq!(picker.visible_count(), 3);

        picker.push_char('s'); // "rs" -> "main.rs", "lib.rs"
        assert_eq!(picker.visible_count(), 2);
    }

    #[test]
    fn picker_navigation_clamps() {
        let bufs = vec![(1u32, "a.rs".to_owned(), None), (2u32, "b.rs".to_owned(), None)];
        let mut picker = PickerState::new_buffers(bufs);
        picker.move_up(); // already at 0, should stay
        assert_eq!(picker.selected, 0);
        picker.move_down();
        assert_eq!(picker.selected, 1);
        picker.move_down(); // past end, should stay
        assert_eq!(picker.selected, 1);
    }

    #[test]
    fn picker_pop_char_restores_filter() {
        let bufs = vec![(1u32, "foo.rs".to_owned(), None), (2u32, "bar.rs".to_owned(), None)];
        let mut picker = PickerState::new_buffers(bufs);
        picker.push_char('f'); // only "foo.rs"
        assert_eq!(picker.visible_count(), 1);
        picker.pop_char(); // back to all
        assert_eq!(picker.visible_count(), 2);
    }

    #[test]
    fn grep_files_finds_case_insensitive_matches() {
        let temp = tempdir().unwrap();
        let path = temp.path().join("sample.txt");
        fs::write(&path, "alpha\nBeta match\ngamma\n").unwrap();

        let items = grep_files("beta", temp.path());

        assert_eq!(items.len(), 1);
        assert_eq!(items[0].label, "sample.txt:2: Beta match");
        assert_eq!(items[0].line, Some(1));
    }

    #[test]
    fn symbol_picker_flattens_hierarchy_and_keeps_zero_based_locations() {
        let symbols = vec![SymbolItem {
            name: String::from("Parent"),
            kind: String::from("section"),
            path: String::from("/tmp/README.md"),
            line: 0,
            column: 2,
            children: vec![SymbolItem {
                name: String::from("Child"),
                kind: String::from("section"),
                path: String::from("/tmp/README.md"),
                line: 3,
                column: 3,
                children: Vec::new(),
            }],
        }];
        let mut picker = PickerState::new_symbols("Symbols", symbols);

        assert_eq!(picker.visible_items_range(0, 2), ["Parent (section)", "  Child (section)"]);
        assert_eq!(picker.selected_item().unwrap().line, Some(0));
        assert_eq!(picker.selected_item().unwrap().col, Some(2));

        picker.move_down();
        assert_eq!(picker.selected_item().unwrap().line, Some(3));
        picker.push_char('c');
        picker.push_char('h');
        assert_eq!(picker.visible_count(), 1);
        assert_eq!(picker.selected_item().unwrap().line, Some(3));
    }

    #[test]
    fn live_grep_keypress_runs_background_and_pumps_latest_result() {
        let temp = tempdir().unwrap();
        fs::write(temp.path().join("sample.txt"), "needle here\n").unwrap();
        let mut picker = PickerState::new_grep(String::new(), temp.path().to_path_buf());
        for ch in "needle".chars() {
            picker.push_char(ch);
        }
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        while picker.visible_count() == 0 && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(5));
            picker.pump_background();
        }
        assert_eq!(picker.visible_count(), 1, "background grep must publish the latest query");
        for _ in 0..6 {
            picker.pop_char();
        }
        picker.pump_background();
        assert!(picker.query.is_empty());
        assert_eq!(picker.visible_count(), 0, "empty query clears stale results immediately");
    }

    #[test]
    fn grep_files_skips_binary_content() {
        let temp = tempdir().unwrap();
        let text_path = temp.path().join("sample.txt");
        let binary_path = temp.path().join("sample.bin");
        fs::write(&text_path, "needle\n").unwrap();
        fs::write(&binary_path, b"needle\0hidden").unwrap();

        let items = grep_files("needle", temp.path());

        assert_eq!(items.len(), 1);
        assert_eq!(items[0].path.as_deref(), Some(text_path.as_path()));
    }
}
