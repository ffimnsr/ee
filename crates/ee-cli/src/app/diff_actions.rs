//! `impl App` methods: diff navigation keys, staging actions, target picker,
//! and `:Gdiff` command execution.

use std::ops::Range;

use ee_diff::{AlignedDiff, BlobSource, DiffOptions, left_span_for_right_span};

use super::*;
use crate::diff_target::DiffTarget;
use crate::picker::{PickerItem, PickerKind};
use crate::ui::diff_view::DiffWorkspace;

impl App {
    pub(in crate::app) fn handle_diff_key(&mut self, key: KeyEvent) {
        if self.tabs.focused_kind() != TabKind::Diff {
            return;
        }
        if key.code == KeyCode::Char('c') && key.modifiers.contains(KeyModifiers::CONTROL) {
            self.clear_diff_pending_state();
            self.input_state.reset();
            return;
        }
        if let Some(pending) = self.tabs.focused_diff_workspace().and_then(|ws| ws.pending_key) {
            self.handle_diff_prefix_key(pending, key);
            return;
        }
        if key.modifiers.contains(KeyModifiers::CONTROL)
            || key.modifiers.contains(KeyModifiers::ALT)
        {
            return;
        }
        match key.code {
            KeyCode::Char('j') | KeyCode::Down => {
                if let Some(workspace) = self.tabs.focused_diff_workspace_mut() {
                    workspace.move_cursor(1);
                }
                self.ensure_diff_cursor_visible();
            }
            KeyCode::Char('k') | KeyCode::Up => {
                if let Some(workspace) = self.tabs.focused_diff_workspace_mut() {
                    workspace.move_cursor(-1);
                }
                self.ensure_diff_cursor_visible();
            }
            KeyCode::Char('h') | KeyCode::Left => {
                if let Some(workspace) = self.tabs.focused_diff_workspace_mut() {
                    workspace.hscroll = workspace.hscroll.saturating_sub(4);
                }
            }
            KeyCode::Char('l') | KeyCode::Right => {
                if let Some(workspace) = self.tabs.focused_diff_workspace_mut() {
                    workspace.hscroll = workspace.hscroll.saturating_add(4);
                }
            }
            KeyCode::Char(']') | KeyCode::Char('[') | KeyCode::Char('z') => {
                if let KeyCode::Char(ch) = key.code
                    && let Some(workspace) = self.tabs.focused_diff_workspace_mut()
                {
                    workspace.pending_key = Some(ch);
                }
            }
            KeyCode::Char('v') => {
                if let Some(workspace) = self.tabs.focused_diff_workspace_mut() {
                    workspace.side_by_side = !workspace.side_by_side;
                }
            }
            KeyCode::Char('V') => {
                if let Some(workspace) = self.tabs.focused_diff_workspace_mut() {
                    workspace.toggle_visual_selection();
                }
            }
            KeyCode::Char('w') => {
                let mode =
                    self.tabs.focused_diff_workspace_mut().map(DiffWorkspace::cycle_whitespace);
                self.recompute_diff_workspace_now();
                if let Some(mode) = mode {
                    self.backend.status_message = Some(format!("diff whitespace: {mode:?}"));
                }
            }
            KeyCode::Char('H') => {
                if let Some(workspace) = self.tabs.focused_diff_workspace_mut() {
                    workspace.show_inline = !workspace.show_inline;
                }
            }
            KeyCode::Char('f') => {
                if let Some(workspace) = self.tabs.focused_diff_workspace_mut() {
                    workspace.sidebar.open = !workspace.sidebar.open;
                }
            }
            KeyCode::Char('s') => self.diff_stage_selection(),
            KeyCode::Char('u') => self.diff_unstage_selection(),
            KeyCode::Char('S') => self.diff_stage_file(),
            KeyCode::Char('U') => self.diff_unstage_file(),
            KeyCode::Char('X') => self.diff_revert_hunks(),
            KeyCode::Char('T') => self.open_diff_target_picker(),
            KeyCode::Char('/') => {
                self.mode = Mode::Search;
                self.search_backward = false;
                self.command_buffer.clear();
                self.input_state.reset();
            }
            KeyCode::Char('i') => self.diff_enter_insert_mode(),
            KeyCode::Char(':') => self.dispatch(Action::EnterCommandMode, key),
            KeyCode::Esc => {
                self.clear_diff_pending_state();
                self.input_state.reset();
            }
            _ => {}
        }
    }

    fn clear_diff_pending_state(&mut self) {
        if let Some(workspace) = self.tabs.focused_diff_workspace_mut() {
            workspace.pending_key = None;
            workspace.visual_anchor = None;
        }
    }

    fn handle_diff_prefix_key(&mut self, pending: char, key: KeyEvent) {
        let KeyCode::Char(next) = key.code else {
            self.clear_diff_pending_state();
            return;
        };
        let action = match (pending, next) {
            (']', 'c') => Some((']', true)),
            ('[', 'c') => Some(('[', false)),
            (']', 'f') => Some(('f', true)),
            ('[', 'f') => Some(('f', false)),
            ('z', 'a') => Some(('a', true)),
            ('z', 'R') => Some(('R', true)),
            ('z', 'M') => Some(('M', true)),
            _ => None,
        };
        let Some((kind, forward)) = action else {
            self.clear_diff_pending_state();
            return;
        };
        if let Some(workspace) = self.tabs.focused_diff_workspace_mut() {
            workspace.pending_key = None;
        }
        match kind {
            ']' | '[' => {
                let moved = self
                    .tabs
                    .focused_diff_workspace_mut()
                    .is_some_and(|workspace| workspace.goto_hunk(forward));
                if moved {
                    self.ensure_diff_cursor_visible();
                } else if workspace_has_no_hunks(self.tabs.focused_diff_workspace()) {
                    self.backend.status_message = Some(String::from("diff: no hunks"));
                }
            }
            'f' => self.diff_step_file(forward),
            'a' => {
                if let Some(workspace) = self.tabs.focused_diff_workspace_mut() {
                    workspace.toggle_fold_at_cursor();
                }
                self.ensure_diff_cursor_visible();
            }
            'R' => {
                if let Some(workspace) = self.tabs.focused_diff_workspace_mut() {
                    workspace.expand_all_folds();
                }
                self.ensure_diff_cursor_visible();
            }
            'M' => {
                if let Some(workspace) = self.tabs.focused_diff_workspace_mut() {
                    workspace.collapse_all_folds();
                }
                self.ensure_diff_cursor_visible();
            }
            _ => {}
        }
    }

    pub(in crate::app) fn handle_diff_search_key(&mut self, key: KeyEvent) {
        if self.tabs.focused_kind() != TabKind::Diff || self.mode != Mode::Search {
            return;
        }
        if key.modifiers.contains(KeyModifiers::CONTROL) {
            if key.code == KeyCode::Char('c') {
                self.mode = Mode::Diff;
                self.command_buffer.clear();
            }
            return;
        }
        match key.code {
            KeyCode::Esc => {
                self.mode = Mode::Diff;
                self.command_buffer.clear();
            }
            KeyCode::Enter => {
                let query = self.command_buffer.clone();
                self.mode = Mode::Diff;
                let found = self
                    .tabs
                    .focused_diff_workspace_mut()
                    .and_then(|workspace| workspace.search_next(&query));
                if found.is_some() {
                    self.ensure_diff_cursor_visible();
                }
                self.backend.status_message = Some(match found {
                    Some(row) => format!("diff match: row {}", row + 1),
                    None => format!("diff: no match for {query:?}"),
                });
            }
            KeyCode::Backspace => {
                self.command_buffer.pop();
            }
            KeyCode::Char(ch) if !key.modifiers.contains(KeyModifiers::ALT) => {
                self.command_buffer.push(ch);
            }
            _ => {}
        }
    }

    pub(in crate::app) fn diff_enter_insert_mode(&mut self) {
        let Some((right_id, target_line, editable)) =
            self.tabs.focused_diff_workspace().map(|workspace| {
                (
                    workspace.right_buffer_id,
                    workspace.selected_right_line().unwrap_or(0),
                    workspace.right_editable,
                )
            })
        else {
            return;
        };
        if !editable {
            self.backend.status_message =
                Some(String::from("diff: right side is read-only for this target"));
            return;
        }
        let _ = self.backend.switch_to_id(right_id);
        let _ = self.backend.restore_cursor(right_id, target_line, 0);
        self.backend.cursor_line = target_line;
        self.backend.cursor_col = 0;
        self.input_state.reset();
        self.insert_buffer.clear();
        self.mode = Mode::Insert;
    }

    pub(crate) fn ensure_diff_cursor_visible(&mut self) {
        let visible_rows = self.last_editor_height.saturating_sub(1).max(1);
        if let Some(workspace) = self.tabs.focused_diff_workspace_mut() {
            workspace.ensure_cursor_visible(visible_rows);
        }
    }

    fn diff_step_file(&mut self, forward: bool) {
        let next = self.tabs.focused_diff_workspace_mut().and_then(|ws| ws.sidebar.step(forward));
        let Some(entry) = next else {
            self.backend.status_message = Some(String::from("diff: no changed files"));
            return;
        };
        self.load_sidebar_entry(entry);
    }

    /// Loads the sidebar entry at `index` (used by mouse clicks).
    pub(crate) fn select_diff_sidebar_entry(&mut self, index: usize) -> bool {
        let entry = {
            let Some(ws) = self.tabs.focused_diff_workspace_mut() else {
                return false;
            };
            let Some(entry) = ws.sidebar.entries.get(index).cloned() else {
                return false;
            };
            ws.sidebar.selected = index;
            entry
        };
        self.load_sidebar_entry(entry)
    }

    fn load_sidebar_entry(&mut self, entry: crate::ui::diff_sidebar::SidebarEntry) -> bool {
        let Some((target, repo_root)) =
            self.tabs.focused_diff_workspace().map(|ws| (ws.target.clone(), ws.repo_root.clone()))
        else {
            return false;
        };
        if target.uses_repo_path() {
            let Some(root) = repo_root else {
                self.backend.status_message = Some(String::from("diff: no repository context"));
                return false;
            };
            let absolute = root.join(&entry.path);
            self.load_diff_file_in_workspace(absolute, Some(entry.path.clone()));
            self.backend.status_message = Some(format!("diff: {}", entry.path.display()));
            return true;
        }
        if target.directory_pair().is_some() {
            let Some((left, right)) = target.entry_paths(&entry.path) else {
                return false;
            };
            let Some(work_path) = right.or(left) else {
                self.backend.status_message =
                    Some(String::from("diff: entry missing on both sides"));
                return false;
            };
            self.load_diff_file_in_workspace(work_path, Some(entry.path.clone()));
            self.backend.status_message = Some(format!("diff: {}", entry.path.display()));
            return true;
        }
        self.backend.status_message =
            Some(String::from("diff: file navigation needs a repository or directory target"));
        false
    }

    fn diff_stage_selection(&mut self) {
        let Some((path, target, options, right_id, right_live)) =
            self.tabs.focused_diff_workspace().filter(|ws| !ws.loading).map(|ws| {
                (
                    ws.path.clone(),
                    ws.target.clone(),
                    ws.options,
                    ws.right_buffer_id,
                    ws.right_editable,
                )
            })
        else {
            return;
        };
        if target == DiffTarget::Staged {
            self.backend.status_message =
                Some(String::from("diff: already viewing the staged diff"));
            return;
        }
        let Some(span) =
            self.tabs.focused_diff_workspace().and_then(DiffWorkspace::action_right_span)
        else {
            self.backend.status_message = Some(String::from("diff: cursor not inside a hunk"));
            return;
        };
        if !self.tabs.focused_diff_workspace().is_some_and(|ws| ws.staging_enabled) {
            self.backend.status_message =
                Some(String::from("diff: staging unavailable for this target/file"));
            return;
        }
        let Some(repository) = self.diff_repository() else {
            self.backend.status_message = Some(String::from("diff: not inside a Git repository"));
            return;
        };
        self.sync_diff_backend_lines();
        let right_lines = if right_live {
            self.backend
                .all_bufs()
                .iter()
                .find(|buf| buf.id == right_id)
                .map(|buf| buf.lines.clone())
                .unwrap_or_default()
        } else {
            self.tabs
                .focused_diff_workspace()
                .map(|ws| ws.diff.right_lines().to_vec())
                .unwrap_or_default()
        };
        match repository.stage_right_span_from_lines(&path, &right_lines, span, options) {
            Ok(true) => {
                self.backend.status_message = Some(String::from("diff: staged hunk"));
                self.after_diff_stage_change(&target);
            }
            Ok(false) => {
                self.backend.status_message = Some(String::from("diff: nothing to stage"));
            }
            Err(error) => {
                self.backend.status_message = Some(format!("diff: stage failed: {error}"));
            }
        }
    }

    fn diff_unstage_selection(&mut self) {
        let Some((path, target, options, right_id, right_live)) =
            self.tabs.focused_diff_workspace().filter(|ws| !ws.loading).map(|ws| {
                (
                    ws.path.clone(),
                    ws.target.clone(),
                    ws.options,
                    ws.right_buffer_id,
                    ws.right_editable,
                )
            })
        else {
            return;
        };
        if !target.supports_staging() {
            self.backend.status_message =
                Some(String::from("diff: staging unavailable for this target"));
            return;
        }
        let Some(span) =
            self.tabs.focused_diff_workspace().and_then(DiffWorkspace::action_right_span)
        else {
            self.backend.status_message = Some(String::from("diff: cursor not inside a hunk"));
            return;
        };
        let Some(repository) = self.diff_repository() else {
            self.backend.status_message = Some(String::from("diff: not inside a Git repository"));
            return;
        };
        let unstage_span = if target == DiffTarget::Staged {
            Some(span)
        } else {
            match Self::map_unstage_span(
                &repository,
                &path,
                span,
                options,
                &mut self.backend,
                right_id,
                right_live,
            ) {
                Ok(span) => span,
                Err(message) => {
                    self.backend.status_message = Some(message);
                    return;
                }
            }
        };
        let Some(unstage_span) = unstage_span else {
            self.backend.status_message = Some(String::from("diff: no staged hunk in selection"));
            return;
        };
        match repository.unstage_right_span(&path, unstage_span, options) {
            Ok(true) => {
                self.backend.status_message = Some(String::from("diff: unstaged hunk"));
                self.after_diff_stage_change(&target);
            }
            Ok(false) => {
                self.backend.status_message = Some(String::from("diff: nothing to unstage"));
            }
            Err(error) => {
                self.backend.status_message = Some(format!("diff: unstage failed: {error}"));
            }
        }
    }

    /// Translates a worktree right-line span into the index line span of the
    /// staged hunks that cover it.
    fn map_unstage_span(
        repository: &git::GitRepository,
        path: &Path,
        worktree_span: Range<usize>,
        options: DiffOptions,
        backend: &mut BufferManager,
        right_id: crate::buffer::BufferId,
        right_live: bool,
    ) -> Result<Option<Range<usize>>, String> {
        let index_lines = repository
            .blob_lines(&BlobSource::Index, path)
            .map_err(|error| format!("diff: cannot read index blob: {error}"))?
            .unwrap_or_default();
        let worktree_lines = if right_live {
            let _ = backend.sync_pending_events();
            let _ = backend.sync_pending_events_for_whole_document();
            backend
                .all_bufs()
                .iter()
                .find(|buf| buf.id == right_id)
                .map(|buf| buf.lines.clone())
                .unwrap_or_default()
        } else {
            let bytes = std::fs::read(path).map_err(|error| format!("diff: {error}"))?;
            ee_diff::split_text_lines(&String::from_utf8_lossy(&bytes))
        };
        let worktree_diff = AlignedDiff::new(&index_lines, &worktree_lines, options);
        let Some(index_span) = left_span_for_right_span(&worktree_diff, &worktree_span) else {
            return Ok(None);
        };
        let head_lines = repository
            .blob_lines(&BlobSource::Head, path)
            .map_err(|error| format!("diff: cannot read HEAD blob: {error}"))?
            .unwrap_or_default();
        let staged_diff = AlignedDiff::new(&head_lines, &index_lines, options);
        let mut union: Option<Range<usize>> = None;
        for hunk in staged_diff.hunks() {
            let hunk_span = hunk.new_start..(hunk.new_start + hunk.new_len).max(hunk.new_start + 1);
            if hunk_span.start < index_span.end && hunk_span.end > index_span.start {
                union = Some(match union {
                    None => hunk_span,
                    Some(existing) => {
                        existing.start.min(hunk_span.start)..existing.end.max(hunk_span.end)
                    }
                });
            }
        }
        Ok(union)
    }

    fn diff_stage_file(&mut self) {
        let Some((path, target, right_id, right_live)) =
            self.tabs.focused_diff_workspace().filter(|ws| !ws.loading).map(|ws| {
                (ws.path.clone(), ws.target.clone(), ws.right_buffer_id, ws.right_editable)
            })
        else {
            return;
        };
        if target == DiffTarget::Staged {
            self.backend.status_message =
                Some(String::from("diff: already viewing the staged diff"));
            return;
        }
        if !self.tabs.focused_diff_workspace().is_some_and(|ws| ws.staging_enabled) {
            self.backend.status_message =
                Some(String::from("diff: staging unavailable for this target/file"));
            return;
        }
        let Some(repository) = self.diff_repository() else {
            self.backend.status_message = Some(String::from("diff: not inside a Git repository"));
            return;
        };
        let result = if right_live {
            self.sync_diff_backend_lines();
            match self.backend.all_bufs().iter().find(|buf| buf.id == right_id) {
                Some(buf) if buf.is_fully_cached() => {
                    repository.stage_lines(&path, &buf.lines.clone())
                }
                _ => repository.stage_file(&path),
            }
        } else {
            repository.stage_file(&path)
        };
        match result {
            Ok(()) => {
                self.backend.status_message = Some(String::from("diff: staged file"));
                self.after_diff_stage_change(&target);
            }
            Err(error) => {
                self.backend.status_message = Some(format!("diff: stage failed: {error}"));
            }
        }
    }

    fn diff_unstage_file(&mut self) {
        let Some(target) =
            self.tabs.focused_diff_workspace().filter(|ws| !ws.loading).map(|ws| ws.target.clone())
        else {
            return;
        };
        let Some(path) = self.tabs.focused_diff_workspace().map(|ws| ws.path.clone()) else {
            return;
        };
        if !target.supports_staging() {
            self.backend.status_message =
                Some(String::from("diff: staging unavailable for this target"));
            return;
        }
        let Some(repository) = self.diff_repository() else {
            self.backend.status_message = Some(String::from("diff: not inside a Git repository"));
            return;
        };
        match repository.unstage_file(&path) {
            Ok(()) => {
                self.backend.status_message = Some(String::from("diff: unstaged file"));
                self.after_diff_stage_change(&target);
            }
            Err(error) => {
                self.backend.status_message = Some(format!("diff: unstage failed: {error}"));
            }
        }
    }

    fn after_diff_stage_change(&mut self, target: &DiffTarget) {
        if let Some(ws) = self.tabs.focused_diff_workspace_mut() {
            ws.visual_anchor = None;
            ws.sidebar.loaded_at = None;
        }
        if *target == DiffTarget::Staged {
            self.reload_diff_workspace();
        } else if let Some(root) =
            self.tabs.focused_diff_workspace().and_then(|ws| ws.repo_root.clone())
        {
            self.request_diff_status_again(root);
        }
    }

    fn request_diff_status_again(&mut self, repo_root: PathBuf) {
        // Force an immediate refresh even when a refresh is already in flight.
        let target = self.tabs.focused_diff_workspace().map(|ws| ws.target.clone());
        let generation = match target {
            Some(target) => self.diff_worker.request_target_status(repo_root, target),
            None => self.diff_worker.request_status(repo_root),
        };
        if let Some(ws) = self.tabs.focused_diff_workspace_mut() {
            ws.status_generation = generation;
            ws.status_in_flight = true;
        }
    }

    fn diff_revert_hunks(&mut self) {
        let Some((right_id, editable, edits, target)) =
            self.tabs.focused_diff_workspace().filter(|ws| !ws.loading).map(|ws| {
                (ws.right_buffer_id, ws.right_editable, ws.hunk_revert_edits(), ws.target.clone())
            })
        else {
            return;
        };
        if !editable || !target.right_is_live() {
            self.backend.status_message =
                Some(String::from("diff: revert needs the live worktree buffer"));
            return;
        }
        if edits.is_empty() {
            self.backend.status_message = Some(String::from("diff: cursor not inside a hunk"));
            return;
        }
        let _ = self.backend.switch_to_id(right_id);
        self.sync_diff_backend_lines();
        for edit in &edits {
            if let Err(error) = self.backend.replace_line_span(
                edit.new_range.start,
                edit.new_range.end,
                &edit.lines,
            ) {
                self.backend.status_message = Some(format!("diff: revert failed: {error}"));
                return;
            }
        }
        self.sync_diff_backend_lines();
        if let Some(ws) = self.tabs.focused_diff_workspace_mut() {
            ws.visual_anchor = None;
            ws.sidebar.loaded_at = None;
        }
        self.backend.status_message =
            Some(String::from("diff: reverted hunk on right buffer (undo with :undo)"));
    }

    fn diff_repository(&self) -> Option<git::GitRepository> {
        let root = self
            .tabs
            .focused_diff_workspace()
            .and_then(|ws| ws.repo_root.clone())
            .or_else(|| self.backend.active().path.clone());
        root.and_then(|path| git::GitRepository::discover(&path).ok().flatten())
    }

    // ── Target picker ─────────────────────────────────────────────────────

    pub(crate) fn open_diff_target_picker(&mut self) {
        if self.diff_repository().is_none() {
            self.backend.status_message = Some(String::from("diff: not inside a Git repository"));
            return;
        }
        let items = vec![
            diff_target_item("Working Tree", "working tree vs HEAD", 0),
            diff_target_item("Staged", "index vs HEAD", 1),
            diff_target_item("All Changes", "all changed files in repo", 2),
            diff_target_item("HEAD~1..HEAD", "last commit range", 3),
            diff_target_item("main...HEAD", "merge-base of main and HEAD", 4),
            diff_target_item("Commit log…", "pick a commit from history", 5),
            diff_target_item("Two files…", "compare arbitrary files", 6),
        ];
        self.open_picker(PickerState::new_items(PickerKind::DiffTarget, "Diff Target", items));
    }

    pub(crate) fn open_diff_log_picker(&mut self) {
        let Some(repository) = self.diff_repository() else {
            self.backend.status_message = Some(String::from("diff: not inside a Git repository"));
            return;
        };
        let log = match repository.log(ee_diff::MAX_GIT_LOG_LIMIT) {
            Ok(log) => log,
            Err(error) => {
                self.backend.status_message = Some(format!("diff: cannot read log: {error}"));
                return;
            }
        };
        let items: Vec<PickerItem> = log
            .entries
            .into_iter()
            .map(|entry| {
                let short: String = entry.commit.chars().take(8).collect();
                PickerItem {
                    label: format!("{short} {}", entry.subject),
                    detail: Some(entry.commit),
                    path: None,
                    buf_id: None,
                    line: None,
                    col: None,
                    choice_index: None,
                }
            })
            .collect();
        self.open_picker(PickerState::new_items(PickerKind::DiffLog, "Diff Commit", items));
    }

    pub(crate) fn open_diff_two_file_picker(&mut self) {
        self.pending_diff_two_left = None;
        let cwd = self
            .backend
            .active()
            .path
            .as_ref()
            .and_then(|path| path.parent())
            .map(Path::to_path_buf)
            .unwrap_or_else(|| self.working_dir.clone());
        let mut picker = PickerState::new_files(cwd);
        picker.kind = PickerKind::DiffFile;
        picker.title = String::from("Diff: pick left file");
        self.open_picker(picker);
    }

    pub(crate) fn confirm_diff_picker(&mut self, kind: PickerKind, item: &PickerItem) {
        match kind {
            PickerKind::DiffTarget => {
                let Some(choice) = item.choice_index else { return };
                match choice {
                    0 => self.open_diff_workspace_target(DiffTarget::WorkingTree, None),
                    1 => self.open_diff_workspace_target(DiffTarget::Staged, None),
                    2 => self.open_diff_workspace_target(DiffTarget::AllChanges, None),
                    3 => self.open_diff_workspace_target(
                        DiffTarget::RevRange {
                            left: String::from("HEAD~1"),
                            right: Some(String::from("HEAD")),
                        },
                        None,
                    ),
                    4 => self.open_diff_workspace_target(
                        DiffTarget::MergeBase {
                            branch: String::from("main"),
                            head: String::from("HEAD"),
                        },
                        None,
                    ),
                    5 => self.open_diff_log_picker(),
                    6 => self.open_diff_two_file_picker(),
                    _ => {}
                }
            }
            PickerKind::DiffLog => {
                let Some(rev) = item.detail.clone().filter(|detail| !detail.is_empty()) else {
                    return;
                };
                self.open_diff_workspace_target(DiffTarget::Commit { rev }, None);
            }
            PickerKind::DiffFile => {
                let Some(path) = item.path.clone() else { return };
                match self.pending_diff_two_left.take() {
                    None => {
                        self.pending_diff_two_left = Some(path.clone());
                        let cwd = path
                            .parent()
                            .map(Path::to_path_buf)
                            .unwrap_or_else(|| self.working_dir.clone());
                        let mut picker = PickerState::new_files(cwd);
                        picker.kind = PickerKind::DiffFile;
                        let left_name =
                            path.file_name().and_then(|name| name.to_str()).unwrap_or("file");
                        picker.title = format!("Diff: pick right file (left: {left_name})");
                        self.open_picker(picker);
                    }
                    Some(left) => {
                        self.open_diff_workspace_target(
                            DiffTarget::TwoFiles { left, right: path },
                            None,
                        );
                    }
                }
            }
            _ => {}
        }
    }

    /// Executes `:Gdiff [--staged] [--raw] [rev]`.
    pub(crate) fn execute_gdiff_command(&mut self, tail: &str) {
        let mut staged = false;
        let mut raw = false;
        let mut rev: Option<String> = None;
        for token in tail.split_whitespace() {
            match token {
                "--staged" | "--cached" => staged = true,
                "--raw" => raw = true,
                other if other.starts_with("--") => {
                    self.backend.status_message = Some(format!("Gdiff: unknown flag {other}"));
                    return;
                }
                other => {
                    if rev.is_some() {
                        self.backend.status_message =
                            Some(String::from("Gdiff: expected a single revision argument"));
                        return;
                    }
                    rev = Some(other.to_owned());
                }
            }
        }
        if raw {
            self.open_raw_git_diff(staged);
            return;
        }
        let target = match rev.as_deref() {
            None if staged => DiffTarget::Staged,
            None => DiffTarget::WorkingTree,
            Some(spec) if spec.contains("...") => {
                let (branch, head) = spec.split_once("...").unwrap_or(("main", "HEAD"));
                DiffTarget::MergeBase {
                    branch: if branch.is_empty() {
                        String::from("main")
                    } else {
                        branch.to_owned()
                    },
                    head: if head.is_empty() { String::from("HEAD") } else { head.to_owned() },
                }
            }
            Some(spec) if spec.contains("..") => {
                let (left, right) = spec.split_once("..").unwrap_or(("HEAD", ""));
                DiffTarget::RevRange {
                    left: if left.is_empty() { String::from("HEAD") } else { left.to_owned() },
                    right: (!right.is_empty()).then(|| right.to_owned()),
                }
            }
            Some(spec) => DiffTarget::RevRange { left: spec.to_owned(), right: None },
        };
        self.open_diff_workspace_target(target, None);
    }

    fn open_raw_git_diff(&mut self, staged: bool) {
        if self.block_active_vlf_source_control("git diff") {
            return;
        }
        let Some(path) = self.backend.active().path.clone() else {
            self.backend.status_message =
                Some(String::from("Gdiff --raw: current buffer has no file path"));
            return;
        };
        let repository = match git::GitRepository::discover(&path) {
            Ok(Some(repository)) => repository,
            Ok(None) => {
                self.backend.status_message =
                    Some(String::from("Gdiff --raw: not inside a Git repository"));
                return;
            }
            Err(error) => {
                self.backend.status_message = Some(format!("Gdiff --raw: {error}"));
                return;
            }
        };
        let limits = git::GitReadLimits::default();
        let result = if staged {
            repository.staged_diff_for_path(&path, limits)
        } else {
            repository.unstaged_diff_for_path(&path, limits)
        };
        match result {
            Ok(diff) if diff.text.trim().is_empty() => {
                self.backend.status_message =
                    Some(String::from("Gdiff --raw: no changes for current buffer"));
            }
            Ok(diff) => {
                let mut text = diff.text;
                if diff.truncated {
                    text.push_str("\n[diff truncated]\n");
                }
                let title = if staged { "git diff --staged --raw" } else { "git diff --raw" };
                self.open_generated_buffer(title, &text);
            }
            Err(error) => {
                self.backend.status_message = Some(format!("Gdiff --raw: {error}"));
            }
        }
    }
}

fn diff_target_item(label: &str, hint: &str, choice: usize) -> PickerItem {
    PickerItem {
        label: label.to_owned(),
        detail: Some(hint.to_owned()),
        path: None,
        buf_id: None,
        line: None,
        col: None,
        choice_index: Some(choice),
    }
}

fn workspace_has_no_hunks(workspace: Option<&DiffWorkspace>) -> bool {
    workspace.is_some_and(|workspace| workspace.diff.hunks().is_empty())
}
