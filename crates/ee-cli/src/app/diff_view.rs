//! `impl App` methods: interactive two-way diff workspace lifecycle and keys.

use std::sync::atomic::{AtomicU64, Ordering};

use ee_diff::{AlignedDiff, DiffOptions, LineEnding, join_lines};

use super::*;
use crate::ui::diff_view::{DIFF_RE_DIFF_DEBOUNCE, DiffWorkspace};

const DIFF_MAX_FILE_BYTES: u64 = 5 * 1024 * 1024;
static DIFF_REFERENCE_COUNTER: AtomicU64 = AtomicU64::new(1);

impl App {
    /// Opens a `TabKind::Diff` workspace comparing the active buffer to HEAD.
    pub(crate) fn open_diff_workspace(&mut self) {
        if self.block_active_vlf_source_control("diff view") {
            return;
        }
        let right_id = self.backend.active().id;
        let Some(path) = self.backend.active().path.clone() else {
            self.backend.status_message =
                Some(String::from("diff: current buffer has no file path"));
            return;
        };
        if let Ok(metadata) = std::fs::metadata(&path)
            && metadata.len() > DIFF_MAX_FILE_BYTES
        {
            self.backend.status_message =
                Some(String::from("diff: file exceeds the 5 MiB diff view limit"));
            return;
        }
        if self.backend.active().line_count() > CONSTRAINED_GIT_REFRESH_MAX_LINES {
            self.backend.status_message =
                Some(String::from("diff: file exceeds the 50,000 line diff view limit"));
            return;
        }
        if !self.backend.active().is_fully_cached()
            && let Err(error) = self.backend.sync_pending_events_for_whole_document()
        {
            self.backend.status_message = Some(format!("diff: cannot load buffer: {error}"));
            return;
        }
        let Some(right_lines) = self
            .backend
            .all_bufs()
            .iter()
            .find(|buffer| buffer.id == right_id)
            .filter(|buffer| buffer.is_fully_cached())
            .map(|buffer| buffer.lines.clone())
        else {
            self.backend.status_message =
                Some(String::from("diff: buffer lines are not fully loaded yet"));
            return;
        };
        let repository = match git::GitRepository::discover(&path) {
            Ok(Some(repository)) => repository,
            Ok(None) => {
                self.backend.status_message =
                    Some(String::from("diff: current buffer is not inside a Git repository"));
                return;
            }
            Err(error) => {
                self.backend.status_message = Some(format!("diff: repository error: {error}"));
                return;
            }
        };
        let left_lines = match repository.head_blob_lines(&path) {
            Ok(lines) => lines.unwrap_or_default(),
            Err(error) => {
                self.backend.status_message = Some(format!("diff: cannot read HEAD blob: {error}"));
                return;
            }
        };

        let file_name =
            path.file_name().and_then(|name| name.to_str()).unwrap_or("reference.txt").to_owned();
        let title = file_name.clone();
        let reference_dir = std::env::temp_dir().join(format!(
            "ee-diff-{}-{}",
            std::process::id(),
            DIFF_REFERENCE_COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        if let Err(error) = std::fs::create_dir_all(&reference_dir) {
            self.backend.status_message =
                Some(format!("diff: cannot create reference directory: {error}"));
            return;
        }
        let reference_path = reference_dir.join(&file_name);
        let left_text = join_lines(&left_lines, LineEnding::Lf);
        if let Err(error) = std::fs::write(&reference_path, left_text) {
            let _ = std::fs::remove_dir_all(&reference_dir);
            self.backend.status_message = Some(format!("diff: cannot write reference: {error}"));
            return;
        }
        let left_id = match self.backend.open_buffer(Some(reference_path)) {
            Ok(id) => id,
            Err(error) => {
                let _ = std::fs::remove_dir_all(&reference_dir);
                self.backend.status_message =
                    Some(format!("diff: cannot open reference view: {error}"));
                return;
            }
        };
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            let _ = self.backend.sync_pending_events();
            if self
                .backend
                .all_bufs()
                .iter()
                .find(|buffer| buffer.id == left_id)
                .is_some_and(|buffer| buffer.is_fully_cached())
                || Instant::now() >= deadline
            {
                break;
            }
        }
        if let Err(error) = self.backend.sync_pending_events_for_whole_document() {
            let _ = self.backend.close_buffer(left_id);
            let _ = std::fs::remove_dir_all(&reference_dir);
            self.backend.status_message =
                Some(format!("diff: cannot load reference view: {error}"));
            return;
        }

        let options = DiffOptions::default();
        let diff = AlignedDiff::new(&left_lines, &right_lines, options);
        let workspace = DiffWorkspace::new(
            title.clone(),
            left_id,
            right_id,
            Some(reference_dir),
            diff,
            &right_lines,
        );
        let viewport = self.tabs.new_diff_tab(right_id, self.viewport, workspace);
        self.viewport = viewport;
        let _ = self.backend.switch_to_id(right_id);
        self.mode = Mode::Diff;
        self.input_state.reset();
        self.backend.status_message = Some(format!("diff view: {title}"));
    }

    /// Recomputes the focused diff workspace immediately from backend lines.
    pub(crate) fn recompute_diff_workspace_now(&mut self) {
        let Some(right_id) =
            self.tabs.focused_diff_workspace().map(|workspace| workspace.right_buffer_id)
        else {
            return;
        };
        self.sync_diff_backend_lines();
        let Some(right_lines) = self
            .backend
            .all_bufs()
            .iter()
            .find(|buffer| buffer.id == right_id)
            .map(|buffer| buffer.lines.clone())
        else {
            return;
        };
        if let Some(workspace) = self.tabs.focused_diff_workspace_mut() {
            workspace.rebuild_with_right(&right_lines);
            workspace.dirty_since = None;
        }
    }

    /// Debounced re-diff pump called from the event loop and tests.
    pub(crate) fn pump_diff_workspace(&mut self) {
        self.pump_diff_workspace_at(Instant::now());
    }

    pub(crate) fn pump_diff_workspace_at(&mut self, now: Instant) {
        if self.tabs.focused_kind() != TabKind::Diff {
            return;
        }
        let Some(right_id) =
            self.tabs.focused_diff_workspace().map(|workspace| workspace.right_buffer_id)
        else {
            return;
        };
        let Some(current_fingerprint) = self
            .backend
            .all_bufs()
            .iter()
            .find(|buffer| buffer.id == right_id)
            .map(|buffer| git::buffer_fingerprint(None, &buffer.lines))
        else {
            return;
        };
        let mut should_recompute = false;
        if let Some(workspace) = self.tabs.focused_diff_workspace_mut() {
            if workspace.right_fingerprint != current_fingerprint {
                workspace.right_fingerprint = current_fingerprint;
                workspace.dirty_since = Some(now);
            }
            if workspace
                .dirty_since
                .is_some_and(|since| now.duration_since(since) >= DIFF_RE_DIFF_DEBOUNCE)
            {
                should_recompute = true;
            }
        }
        if should_recompute {
            self.sync_diff_backend_lines();
            let right_lines = self
                .backend
                .all_bufs()
                .iter()
                .find(|buffer| buffer.id == right_id)
                .map(|buffer| buffer.lines.clone());
            if let Some(right_lines) = right_lines
                && let Some(workspace) = self.tabs.focused_diff_workspace_mut()
            {
                workspace.rebuild_with_right(&right_lines);
                workspace.dirty_since = None;
            }
        }
        let visible_rows = self.last_editor_height.saturating_sub(1).max(1);
        if let Some(workspace) = self.tabs.focused_diff_workspace_mut() {
            workspace.ensure_cursor_visible(visible_rows);
        }
    }

    pub(in crate::app) fn handle_diff_key(&mut self, key: KeyEvent) {
        if self.tabs.focused_kind() != TabKind::Diff {
            return;
        }
        if key.code == KeyCode::Char('c') && key.modifiers.contains(KeyModifiers::CONTROL) {
            if let Some(workspace) = self.tabs.focused_diff_workspace_mut() {
                workspace.pending_key = None;
            }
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
            KeyCode::Char('j') => {
                if let Some(workspace) = self.tabs.focused_diff_workspace_mut() {
                    workspace.move_cursor(1);
                }
                self.ensure_diff_cursor_visible();
            }
            KeyCode::Char('k') => {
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
            KeyCode::Char('/') => {
                self.mode = Mode::Search;
                self.search_backward = false;
                self.command_buffer.clear();
                self.input_state.reset();
            }
            KeyCode::Char('i') => self.diff_enter_insert_mode(),
            KeyCode::Char(':') => self.dispatch(Action::EnterCommandMode, key),
            KeyCode::Esc => {
                if let Some(workspace) = self.tabs.focused_diff_workspace_mut() {
                    workspace.pending_key = None;
                }
                self.input_state.reset();
            }
            _ => {}
        }
    }

    fn handle_diff_prefix_key(&mut self, pending: char, key: KeyEvent) {
        let KeyCode::Char(next) = key.code else {
            if let Some(workspace) = self.tabs.focused_diff_workspace_mut() {
                workspace.pending_key = None;
            }
            return;
        };
        let action = match (pending, next) {
            (']', 'c') => Some((']', true)),
            ('[', 'c') => Some(('[', false)),
            ('z', 'a') => Some(('a', true)),
            ('z', 'R') => Some(('R', true)),
            ('z', 'M') => Some(('M', true)),
            _ => None,
        };
        let Some((kind, forward)) = action else {
            if let Some(workspace) = self.tabs.focused_diff_workspace_mut() {
                workspace.pending_key = None;
            }
            return;
        };
        match kind {
            ']' | '[' => {
                let moved = self
                    .tabs
                    .focused_diff_workspace_mut()
                    .is_some_and(|workspace| workspace.goto_hunk(forward));
                if moved {
                    self.ensure_diff_cursor_visible();
                } else {
                    self.backend.status_message = Some(String::from("diff: no hunks"));
                }
            }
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

    fn sync_diff_backend_lines(&mut self) {
        let _ = self.backend.sync_pending_events();
        let _ = self.backend.sync_pending_events_for_whole_document();
    }

    fn ensure_diff_cursor_visible(&mut self) {
        let visible_rows = self.last_editor_height.saturating_sub(1).max(1);
        if let Some(workspace) = self.tabs.focused_diff_workspace_mut() {
            workspace.ensure_cursor_visible(visible_rows);
        }
    }

    fn diff_enter_insert_mode(&mut self) {
        let Some((right_id, target_line)) = self.tabs.focused_diff_workspace().map(|workspace| {
            (workspace.right_buffer_id, workspace.selected_right_line().unwrap_or(0))
        }) else {
            return;
        };
        let _ = self.backend.switch_to_id(right_id);
        let _ = self.backend.restore_cursor(right_id, target_line, 0);
        self.backend.cursor_line = target_line;
        self.backend.cursor_col = 0;
        self.input_state.reset();
        self.insert_buffer.clear();
        self.mode = Mode::Insert;
    }
}
