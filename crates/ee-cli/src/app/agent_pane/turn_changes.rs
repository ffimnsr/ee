//! `impl App` + state: `/changes` turn diff dialog, diff overlay, and hover stats.
//!
//! All snapshot queries run on the agent host worker thread and are polled in
//! `pump_agents`.  The UI thread only caches bounded summaries, moves selection
//! or scroll offsets, and renders visible rows.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::mpsc as std_mpsc;

use ee_agent_protocol::{
    DIFF_COMMAND_NAME, SessionTurnDiffChange, SessionTurnDiffFile, SessionTurnDiffResponse,
};

use super::super::*;
use super::thread_ui::ThreadUiState;

/// Bounded turn summary cached for the hover status overlay.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TurnChangesCache {
    pub(crate) turn: u64,
    pub(crate) file_count: usize,
    pub(crate) additions: u64,
    pub(crate) deletions: u64,
    pub(crate) truncated: bool,
    pub(crate) response: SessionTurnDiffResponse,
}

impl TurnChangesCache {
    fn from_response(response: SessionTurnDiffResponse) -> Self {
        let mut additions = 0u64;
        let mut deletions = 0u64;
        for file in &response.files {
            additions = additions.saturating_add(file.additions);
            deletions = deletions.saturating_add(file.deletions);
        }
        Self {
            turn: response.turn,
            file_count: response.files.len(),
            additions,
            deletions,
            truncated: response.truncated,
            response,
        }
    }

    #[cfg(test)]
    pub(crate) fn from_response_for_test(response: SessionTurnDiffResponse) -> Self {
        Self::from_response(response)
    }

    /// Compact stats label for the hover status overlay.
    pub(crate) fn hover_label(&self) -> String {
        let files = if self.file_count == 1 {
            String::from("1 file")
        } else {
            format!("{} files", self.file_count)
        };
        let mut label = format!("{files} +{} -{}", self.additions, self.deletions);
        if self.truncated {
            label.push_str(" (truncated)");
        }
        label
    }
}

/// Floating `/changes` file list state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TurnChangesDialog {
    pub(crate) session_id: String,
    pub(crate) cache: TurnChangesCache,
    pub(crate) selected: usize,
    pub(crate) loading_patch: Option<String>,
}

/// One line in the read-only colored diff overlay.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TurnDiffLine {
    pub(crate) kind: TurnDiffLineKind,
    pub(crate) text: String,
}

/// Visual classification for one diff overlay line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TurnDiffLineKind {
    Header,
    Hunk,
    Add,
    Del,
    Context,
    Meta,
}

/// Read-only colored diff overlay for one selected file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TurnDiffOverlay {
    pub(crate) session_id: String,
    pub(crate) path: String,
    pub(crate) change: SessionTurnDiffChange,
    pub(crate) additions: u64,
    pub(crate) deletions: u64,
    pub(crate) binary: bool,
    pub(crate) patch_truncated: bool,
    pub(crate) lines: Vec<TurnDiffLine>,
    pub(crate) scroll: usize,
}

/// Pending asynchronous turn diff query.
#[derive(Debug)]
struct PendingTurnChanges {
    kind: TurnChangesRequestKind,
    epoch: u64,
    reply: std_mpsc::Receiver<Result<SessionTurnDiffResponse, String>>,
}

#[derive(Debug)]
enum TurnChangesRequestKind {
    HoverSummary { session_id: String },
    OpenDialog { session_id: String, thread_index: usize },
    OpenPatch { session_id: String, thread_index: usize, path: String },
    OpenFullDiff { session_id: String, thread_index: usize, path: String },
}

/// Per-pane turn diff state (summaries, pending queries, dialog, overlay).
#[derive(Debug, Default)]
pub(crate) struct TurnChangesState {
    pub(crate) summaries: BTreeMap<String, TurnChangesCache>,
    pub(crate) unavailable: BTreeSet<String>,
    epochs: BTreeMap<String, u64>,
    pending: BTreeMap<u64, PendingTurnChanges>,
    next_request: u64,
    pub(crate) dialog: Option<TurnChangesDialog>,
    pub(crate) diff: Option<TurnDiffOverlay>,
}

impl TurnChangesState {
    fn epoch(&self, session_id: &str) -> u64 {
        self.epochs.get(session_id).copied().unwrap_or(0)
    }

    fn begin_turn(&mut self, session_id: &str) {
        let entry = self.epochs.entry(session_id.to_string()).or_insert(0);
        *entry = entry.wrapping_add(1);
        self.summaries.remove(session_id);
        self.unavailable.remove(session_id);
        if self.dialog.as_ref().is_some_and(|dialog| dialog.session_id == session_id) {
            self.dialog = None;
        }
        if self.diff.as_ref().is_some_and(|diff| diff.session_id == session_id) {
            self.diff = None;
        }
    }

    fn next_request_id(&mut self) -> u64 {
        let id = self.next_request;
        self.next_request = self.next_request.wrapping_add(1);
        id
    }

    /// Cached summary for the active session, when present.
    pub(crate) fn cached(&self, session_id: &str) -> Option<&TurnChangesCache> {
        self.summaries.get(session_id)
    }

    /// Whether the last query reported snapshot changes unsupported.
    pub(crate) fn is_unavailable(&self, session_id: &str) -> bool {
        self.unavailable.contains(session_id)
    }

    /// Whether any modal owns the keyboard.
    pub(crate) fn modal_open(&self) -> bool {
        self.dialog.is_some() || self.diff.is_some()
    }
}

/// Result of a diff scroll or dialog move; `true` consumes the event.
pub(super) fn turn_changes_advertised(thread: &super::thread_ui::AgentThreadUi) -> bool {
    thread.available_commands.iter().any(|command| command.name == DIFF_COMMAND_NAME)
}

fn unsupported_error(error: &str) -> bool {
    let lower = error.to_ascii_lowercase();
    lower.contains("not supported")
        || lower.contains("method not found")
        || lower.contains("method_not_found")
        || lower.contains("unknown method")
        || lower.contains("does not support")
}

impl App {
    /// Clears stale per-turn stats when a new turn starts for `session_id`.
    pub(super) fn turn_changes_begin_turn(&mut self, session_id: &str) {
        self.agents.turn_changes.begin_turn(session_id);
    }

    /// Requests the compact summary asynchronously after a turn completes so
    /// the hover status overlay can show stats without blocking the UI thread.
    pub(super) fn turn_changes_turn_completed(&mut self, session_id: &str) {
        let Some(index) = self.agents.thread_index(session_id) else {
            return;
        };
        let advertised = turn_changes_advertised(&self.agents.threads[index]);
        self.agents.turn_changes.summaries.remove(session_id);
        self.agents.turn_changes.unavailable.remove(session_id);
        if !advertised {
            self.agents.turn_changes.unavailable.insert(session_id.to_string());
            return;
        }
        let epoch = self.agents.turn_changes.epoch(session_id);
        self.enqueue_turn_diff(
            index,
            None,
            false,
            None,
            TurnChangesRequestKind::HoverSummary { session_id: session_id.to_string() },
            epoch,
        );
    }

    /// `/changes` — open the floating changed-files dialog for the latest
    /// settled turn in the active session.
    pub(super) fn agents_open_turn_changes(&mut self) {
        let Some(index) = self.agents.active_thread_index() else {
            self.backend.status_message = Some(String::from("no active agent session"));
            return;
        };
        let (session_id, advertised, running) = {
            let thread = &self.agents.threads[index];
            let running = thread.host.is_turn_running()
                || matches!(
                    thread.state,
                    ThreadUiState::Queued
                        | ThreadUiState::Running
                        | ThreadUiState::AwaitingPermission
                        | ThreadUiState::AwaitingElicitation
                        | ThreadUiState::Cancelling
                );
            (thread.session_id.clone(), turn_changes_advertised(thread), running)
        };
        if running {
            self.backend.status_message = Some(String::from(
                "turn in progress; /changes is available after the final response",
            ));
            return;
        }
        if !advertised {
            self.backend.status_message = Some(String::from(
                "changes unavailable: agent does not support per-turn workspace snapshots",
            ));
            return;
        }
        if self.agents.host.is_none() {
            self.backend.status_message = Some(String::from("agent host not ready"));
            return;
        }
        self.agents.turn_changes.diff = None;
        if let Some(cache) = self.agents.turn_changes.summaries.get(&session_id).cloned() {
            self.open_turn_changes_dialog(index, &session_id, cache);
            return;
        }
        if self.agents.turn_changes.is_unavailable(&session_id) {
            self.backend.status_message = Some(String::from(
                "changes unavailable: agent does not support per-turn workspace snapshots",
            ));
            return;
        }
        let epoch = self.agents.turn_changes.epoch(&session_id);
        self.agents.turn_changes.dialog = None;
        self.enqueue_turn_diff(
            index,
            None,
            false,
            None,
            TurnChangesRequestKind::OpenDialog { session_id, thread_index: index },
            epoch,
        );
        self.backend.status_message = Some(String::from("loading turn changes…"));
    }

    fn open_turn_changes_dialog(
        &mut self,
        thread_index: usize,
        session_id: &str,
        cache: TurnChangesCache,
    ) {
        if self.agents.active_thread_index() != Some(thread_index) {
            return;
        }
        let summary = format!("turn {} changes: {}", cache.turn, cache.hover_label());
        self.agents.turn_changes.diff = None;
        self.agents.turn_changes.dialog = Some(TurnChangesDialog {
            session_id: session_id.to_string(),
            cache,
            selected: 0,
            loading_patch: None,
        });
        self.backend.status_message = Some(summary);
    }

    fn enqueue_turn_diff(
        &mut self,
        thread_index: usize,
        turn: Option<u64>,
        include_patches: bool,
        path: Option<String>,
        kind: TurnChangesRequestKind,
        epoch: u64,
    ) {
        let reply = {
            let Some(host) = self.agents.host.as_ref() else { return };
            let Some(thread) = self.agents.threads.get(thread_index) else { return };
            host.request_turn_diff(thread.host.clone(), turn, include_patches, path)
        };
        let id = self.agents.turn_changes.next_request_id();
        self.agents.turn_changes.pending.insert(id, PendingTurnChanges { kind, epoch, reply });
    }

    /// Polls completed turn diff replies once per `pump_agents` tick.
    pub(super) fn pump_turn_changes(&mut self) {
        let mut completed = Vec::new();
        let ids: Vec<u64> = self.agents.turn_changes.pending.keys().copied().collect();
        for id in ids {
            let result = match self.agents.turn_changes.pending.get(&id) {
                Some(pending) => match pending.reply.try_recv() {
                    Ok(result) => Some(result),
                    Err(std_mpsc::TryRecvError::Empty) => None,
                    Err(std_mpsc::TryRecvError::Disconnected) => {
                        Some(Err(String::from("agent host worker stopped")))
                    }
                },
                None => None,
            };
            if let Some(result) = result
                && let Some(pending) = self.agents.turn_changes.pending.remove(&id)
            {
                completed.push((pending.kind, pending.epoch, result));
            }
        }
        for (kind, epoch, result) in completed {
            self.finish_turn_diff_request(kind, epoch, result);
        }
    }

    fn finish_turn_diff_request(
        &mut self,
        kind: TurnChangesRequestKind,
        epoch: u64,
        result: Result<SessionTurnDiffResponse, String>,
    ) {
        match kind {
            TurnChangesRequestKind::HoverSummary { session_id } => {
                if self.agents.turn_changes.epoch(&session_id) != epoch {
                    return;
                }
                match result {
                    Ok(response) => {
                        self.agents.turn_changes.unavailable.remove(&session_id);
                        self.agents
                            .turn_changes
                            .summaries
                            .insert(session_id, TurnChangesCache::from_response(response));
                    }
                    Err(error) if unsupported_error(&error) => {
                        self.agents.turn_changes.unavailable.insert(session_id);
                    }
                    Err(_) => {}
                }
            }
            TurnChangesRequestKind::OpenDialog { session_id, thread_index } => {
                if self.agents.turn_changes.epoch(&session_id) != epoch {
                    return;
                }
                match result {
                    Ok(response) => {
                        let cache = TurnChangesCache::from_response(response);
                        self.agents.turn_changes.unavailable.remove(&session_id);
                        self.agents
                            .turn_changes
                            .summaries
                            .insert(session_id.clone(), cache.clone());
                        if self.agents.active_thread_index() == Some(thread_index) {
                            self.open_turn_changes_dialog(thread_index, &session_id, cache);
                        }
                    }
                    Err(error) => {
                        if unsupported_error(&error) {
                            self.agents.turn_changes.unavailable.insert(session_id);
                            self.backend.status_message = Some(String::from(
                                "changes unavailable: agent does not support per-turn workspace snapshots",
                            ));
                        } else {
                            self.backend.status_message =
                                Some(format!("changes unavailable: {error}"));
                        }
                    }
                }
            }
            TurnChangesRequestKind::OpenPatch { session_id, thread_index, path } => {
                if self.agents.turn_changes.epoch(&session_id) != epoch {
                    return;
                }
                if self
                    .agents
                    .turn_changes
                    .dialog
                    .as_ref()
                    .is_none_or(|dialog| dialog.session_id != session_id)
                {
                    return;
                }
                if let Some(dialog) = self.agents.turn_changes.dialog.as_mut()
                    && dialog.session_id == session_id
                    && dialog.loading_patch.as_deref() == Some(path.as_str())
                {
                    dialog.loading_patch = None;
                }
                if self.agents.active_thread_index() != Some(thread_index) {
                    return;
                }
                match result {
                    Ok(response) => {
                        let Some(file) = response.files.into_iter().find(|file| file.path == path)
                        else {
                            self.backend.status_message =
                                Some(format!("diff unavailable: {path} is no longer in this turn"));
                            return;
                        };
                        let overlay = TurnDiffOverlay::from_file(&session_id, file);
                        self.agents.turn_changes.diff = Some(overlay);
                    }
                    Err(error) => {
                        self.backend.status_message = Some(format!("diff unavailable: {error}"));
                    }
                }
            }
            TurnChangesRequestKind::OpenFullDiff { session_id, thread_index, path } => {
                if self.agents.turn_changes.epoch(&session_id) != epoch {
                    return;
                }
                if let Some(dialog) = self.agents.turn_changes.dialog.as_mut()
                    && dialog.session_id == session_id
                    && dialog.loading_patch.as_deref() == Some(path.as_str())
                {
                    dialog.loading_patch = None;
                }
                if self.agents.active_thread_index() != Some(thread_index) {
                    return;
                }
                match result {
                    Ok(response) => {
                        let Some(file) = response.files.into_iter().find(|file| file.path == path)
                        else {
                            self.backend.status_message =
                                Some(format!("diff unavailable: {path} is no longer in this turn"));
                            return;
                        };
                        self.open_turn_diff_workspace(&session_id, file);
                    }
                    Err(error) => {
                        self.backend.status_message = Some(format!("diff unavailable: {error}"));
                    }
                }
            }
        }
    }

    /// Opens the selected `/changes` file in the full side-by-side diff view.
    fn open_turn_changes_full_diff(&mut self) {
        let (session_id, path, turn, thread_index, has_patch) =
            if let Some(diff) = self.agents.turn_changes.diff.as_ref() {
                let session_id = diff.session_id.clone();
                let path = diff.path.clone();
                let turn = self.agents.turn_changes.dialog.as_ref().map(|d| d.cache.turn);
                (session_id, path, turn, self.agents.active_thread_index(), true)
            } else if let Some(dialog) = self.agents.turn_changes.dialog.as_ref() {
                let Some(file) = dialog.cache.response.files.get(dialog.selected) else {
                    self.backend.status_message = Some(String::from("no changed file selected"));
                    return;
                };
                (
                    dialog.session_id.clone(),
                    file.path.clone(),
                    Some(dialog.cache.turn),
                    self.agents.active_thread_index(),
                    false,
                )
            } else {
                return;
            };
        let Some(thread_index) = thread_index else {
            self.backend.status_message = Some(String::from("agent session is no longer open"));
            return;
        };
        let _ = has_patch;
        if let Some(dialog) = self.agents.turn_changes.dialog.as_mut()
            && dialog.session_id == session_id
        {
            if dialog.loading_patch.as_deref() == Some(path.as_str()) {
                return;
            }
            dialog.loading_patch = Some(path.clone());
        }
        let epoch = self.agents.turn_changes.epoch(&session_id);
        self.enqueue_turn_diff(
            thread_index,
            turn,
            true,
            Some(path.clone()),
            TurnChangesRequestKind::OpenFullDiff { session_id, thread_index, path: path.clone() },
            epoch,
        );
        self.backend.status_message = Some(format!("loading diff: {path}"));
    }

    fn open_turn_diff_workspace(&mut self, _session_id: &str, file: SessionTurnDiffFile) {
        if file.binary {
            self.backend.status_message =
                Some(format!("diff unavailable: {} is binary", file.path));
            return;
        }
        let protected = crate::policy::is_protected_relative_path(&file.path);
        let (left_text, right_text) = if protected {
            (String::new(), String::new())
        } else {
            let (left, right) = split_unified_patch(file.patch.as_deref().unwrap_or_default());
            let secrets = self.agents_secret_values();
            (
                ee_agent_host::redact::redact_secret_values(&left, &secrets),
                ee_agent_host::redact::redact_secret_values(&right, &secrets),
            )
        };
        let title = std::path::Path::new(&file.path)
            .file_name()
            .and_then(|name| name.to_str())
            .filter(|name| !name.is_empty())
            .unwrap_or("diff")
            .to_owned();
        let mut notes = Vec::new();
        if protected {
            notes.push(String::from("protected path — content withheld"));
        }
        if file.patch_truncated {
            notes.push(String::from("patch truncated"));
        }
        self.agents.turn_changes.diff = None;
        self.agents.turn_changes.dialog = None;
        if self.agents_focused() {
            if self.agents_layout() == AgentPaneLayout::Full {
                self.agents_toggle_focus();
            } else {
                self.return_to_editor();
            }
        }
        let target = crate::diff_target::DiffTarget::TextPair {
            title,
            left: left_text,
            right: right_text,
            left_label: String::from("BEFORE"),
            right_label: String::from("AFTER"),
            note: (!notes.is_empty()).then(|| notes.join(" · ")),
        };
        let path = file.path.clone();
        self.open_diff_workspace_target(target, None);
        self.backend.status_message = Some(format!("diff: {path}"));
    }

    fn confirm_turn_changes_selection(&mut self) {
        let Some(dialog) = self.agents.turn_changes.dialog.as_ref() else {
            return;
        };
        let Some(file) = dialog.cache.response.files.get(dialog.selected).cloned() else {
            self.backend.status_message = Some(String::from("no changed file selected"));
            return;
        };
        let session_id = dialog.session_id.clone();
        let turn = dialog.cache.turn;
        if dialog.loading_patch.is_some() {
            return;
        }
        if file.binary {
            self.agents.turn_changes.diff = Some(TurnDiffOverlay::from_file(&session_id, file));
            return;
        }
        let Some(index) = self.agents.thread_index(&session_id) else {
            self.backend.status_message = Some(String::from("agent session is no longer open"));
            return;
        };
        let path = file.path.clone();
        if let Some(dialog) = self.agents.turn_changes.dialog.as_mut() {
            dialog.loading_patch = Some(path.clone());
        }
        let epoch = self.agents.turn_changes.epoch(&session_id);
        self.enqueue_turn_diff(
            index,
            Some(turn),
            true,
            Some(path.clone()),
            TurnChangesRequestKind::OpenPatch { session_id, thread_index: index, path },
            epoch,
        );
        self.backend.status_message = Some(format!("loading diff: {}", file.path));
    }

    fn move_turn_changes_selection(&mut self, delta: isize) {
        let Some(dialog) = self.agents.turn_changes.dialog.as_mut() else {
            return;
        };
        let count = dialog.cache.response.files.len();
        if count == 0 {
            dialog.selected = 0;
            return;
        }
        dialog.selected = dialog.selected.saturating_add_signed(delta).min(count - 1);
    }

    fn scroll_turn_diff(&mut self, delta: isize) {
        let Some(overlay) = self.agents.turn_changes.diff.as_mut() else {
            return;
        };
        overlay.scroll = overlay.scroll.saturating_add_signed(delta);
    }

    /// Handles one key while `/changes` dialog or diff overlay is open.
    pub(crate) fn handle_turn_changes_key(&mut self, key: KeyEvent) -> bool {
        if !self.agents.turn_changes.modal_open() {
            return false;
        }
        if self.agents.turn_changes.diff.is_some() {
            match key.code {
                KeyCode::Char('D') => {
                    self.open_turn_changes_full_diff();
                }
                KeyCode::Esc | KeyCode::Char('q') => {
                    self.agents.turn_changes.diff = None;
                    self.backend.status_message = Some(String::from("diff closed"));
                }
                KeyCode::Up | KeyCode::Char('k') => self.scroll_turn_diff(-1),
                KeyCode::Down | KeyCode::Char('j') => self.scroll_turn_diff(1),
                KeyCode::PageUp => self.scroll_turn_diff(-15),
                KeyCode::PageDown | KeyCode::Char(' ') => self.scroll_turn_diff(15),
                KeyCode::Home | KeyCode::Char('g') => {
                    if let Some(overlay) = self.agents.turn_changes.diff.as_mut() {
                        overlay.scroll = 0;
                    }
                }
                KeyCode::End | KeyCode::Char('G') => {
                    if let Some(overlay) = self.agents.turn_changes.diff.as_mut() {
                        overlay.scroll = overlay.lines.len().saturating_sub(1);
                    }
                }
                _ => {}
            }
            return true;
        }
        match key.code {
            KeyCode::Esc | KeyCode::Char('q') => {
                self.agents.turn_changes.dialog = None;
                self.backend.status_message = Some(String::from("changes closed"));
            }
            KeyCode::Up | KeyCode::Char('k') => self.move_turn_changes_selection(-1),
            KeyCode::Down | KeyCode::Char('j') => self.move_turn_changes_selection(1),
            KeyCode::PageUp => self.move_turn_changes_selection(-10),
            KeyCode::PageDown => self.move_turn_changes_selection(10),
            KeyCode::Home | KeyCode::Char('g') => {
                if let Some(dialog) = self.agents.turn_changes.dialog.as_mut() {
                    dialog.selected = 0;
                }
            }
            KeyCode::End | KeyCode::Char('G') => {
                if let Some(dialog) = self.agents.turn_changes.dialog.as_mut() {
                    dialog.selected = dialog.cache.response.files.len().saturating_sub(1);
                }
            }
            KeyCode::Enter => self.confirm_turn_changes_selection(),
            KeyCode::Char('D') => self.open_turn_changes_full_diff(),
            _ => {}
        }
        true
    }

    /// Mouse wheel support while a changes overlay is open.
    pub(crate) fn handle_turn_changes_wheel(&mut self, delta: isize) -> bool {
        if self.agents.turn_changes.diff.is_some() {
            self.scroll_turn_diff(delta);
            return true;
        }
        if self.agents.turn_changes.dialog.is_some() {
            self.move_turn_changes_selection(delta);
            return true;
        }
        false
    }
}

/// Splits a unified patch into reconstructed before/after text for the
/// side-by-side diff view. Header lines and truncation markers are skipped.
fn split_unified_patch(patch: &str) -> (String, String) {
    let mut left = Vec::new();
    let mut right = Vec::new();
    let mut in_hunk = false;
    for line in patch.lines() {
        if line.starts_with("@@") {
            in_hunk = true;
            continue;
        }
        if !in_hunk {
            continue;
        }
        if let Some(rest) = line.strip_prefix('+') {
            right.push(rest.to_owned());
        } else if let Some(rest) = line.strip_prefix('-') {
            left.push(rest.to_owned());
        } else if let Some(rest) = line.strip_prefix(' ') {
            left.push(rest.to_owned());
            right.push(rest.to_owned());
        } else if line.starts_with('\\') {
            continue;
        } else if line.is_empty() {
            left.push(String::new());
            right.push(String::new());
        }
    }
    (left.join("\n"), right.join("\n"))
}

impl TurnDiffOverlay {
    pub(crate) fn from_file(session_id: &str, file: SessionTurnDiffFile) -> Self {
        let mut lines = Vec::new();
        if file.binary {
            lines.push(TurnDiffLine {
                kind: TurnDiffLineKind::Meta,
                text: String::from("binary file changed — no text diff"),
            });
        } else if let Some(patch) = file.patch.as_deref() {
            for line in patch.lines() {
                let kind = if line.starts_with("diff --git")
                    || line.starts_with("index ")
                    || line.starts_with("--- ")
                    || line.starts_with("+++ ")
                {
                    TurnDiffLineKind::Header
                } else if line.starts_with("@@") {
                    TurnDiffLineKind::Hunk
                } else if line.starts_with('+') {
                    TurnDiffLineKind::Add
                } else if line.starts_with('-') {
                    TurnDiffLineKind::Del
                } else if line.starts_with('\\') {
                    TurnDiffLineKind::Meta
                } else {
                    TurnDiffLineKind::Context
                };
                lines.push(TurnDiffLine { kind, text: line.to_string() });
            }
            if file.patch_truncated {
                lines.push(TurnDiffLine {
                    kind: TurnDiffLineKind::Meta,
                    text: String::from("patch truncated by snapshot patch cap"),
                });
            }
        } else {
            let text = if file.patch_truncated {
                "patch omitted because the turn diff exceeded the response cap"
            } else {
                "no unified patch available"
            };
            lines.push(TurnDiffLine { kind: TurnDiffLineKind::Meta, text: text.to_string() });
        }
        Self {
            session_id: session_id.to_string(),
            path: file.path,
            change: file.change,
            additions: file.additions,
            deletions: file.deletions,
            binary: file.binary,
            patch_truncated: file.patch_truncated,
            lines,
            scroll: 0,
        }
    }
}
