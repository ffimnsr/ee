//! `impl App` methods: three-way merge workspace lifecycle, conflict hotkeys,
//! and save guards.

use std::sync::atomic::{AtomicU64, Ordering};

use ee_diff::{ConflictResolution, MergeSession, MergeSide};

use super::*;
use crate::buffer::BufferId;
use crate::ui::merge_view::{MergeWorkspace, MergeWorkspaceInit};

static MERGE_REFERENCE_COUNTER: AtomicU64 = AtomicU64::new(1);

impl App {
    /// Executes `:Gmerge [path]`.
    pub(crate) fn execute_gmerge_command(&mut self, tail: &str) {
        let arg = tail.split_whitespace().next().map(str::to_owned);
        let _ = self.open_merge_workspace_for(arg.as_deref());
    }

    pub(crate) fn open_merge_workspace_for(&mut self, arg: Option<&str>) -> bool {
        if self.block_active_vlf_source_control("merge view") {
            return false;
        }
        let explicit = arg.map(|value| self.resolve_merge_cli_path(value));
        let active = self.backend.active().path.clone();
        let candidate = explicit.clone().or(active);
        let repository = match candidate.as_deref() {
            Some(path) => match git::GitRepository::discover(path) {
                Ok(Some(repository)) => Some(repository),
                Ok(None) => None,
                Err(error) => {
                    self.backend.status_message = Some(format!("merge: {error}"));
                    return false;
                }
            },
            None => None,
        }
        .or_else(|| git::GitRepository::discover(&self.working_dir).ok().flatten());
        let Some(repository) = repository else {
            self.backend.status_message = Some(String::from("merge: not inside a Git repository"));
            return false;
        };
        let relative_path = if let Some(candidate) = &candidate {
            repository.relative_path_for(candidate).ok()
        } else {
            None
        };
        let conflicts = repository
            .status(git::GitReadLimits::default())
            .map(|report| report.conflicts)
            .unwrap_or_default();
        let relative = match relative_path {
            Some(relative) if explicit.is_some() || conflicts.contains(&relative) => relative,
            _ => match conflicts.first() {
                Some(first) => first.clone(),
                None => {
                    self.backend.status_message =
                        Some(String::from("merge: no conflicted files found"));
                    return false;
                }
            },
        };
        let session = match MergeSession::from_git_index(repository.root(), &relative) {
            Ok(session) => session,
            Err(error) => {
                self.backend.status_message = Some(format!("merge: cannot load conflict: {error}"));
                return false;
            }
        };
        if session.conflicts.is_empty() {
            self.backend.status_message =
                Some(format!("merge: no conflict markers or stages in {}", relative.display()));
            return false;
        }
        let absolute = repository.root().join(&relative);
        let relative_display = relative.to_string_lossy().replace('\\', "/");
        let file_name =
            relative.file_name().and_then(|name| name.to_str()).unwrap_or("merge.txt").to_owned();
        self.open_merge_session_workspace(session, absolute, relative_display, file_name, conflicts)
    }

    /// Opens a `MergeWorkspace` for an already-built session, writing the
    /// result file when it does not exist yet.
    pub(crate) fn open_merge_session_workspace(
        &mut self,
        session: MergeSession,
        result_path: PathBuf,
        relative_display: String,
        title: String,
        conflict_files: Vec<PathBuf>,
    ) -> bool {
        if !result_path.exists() {
            if let Some(parent) = result_path.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            if let Err(error) = std::fs::write(&result_path, session.result_text()) {
                self.backend.status_message = Some(format!("merge: cannot write result: {error}"));
                return false;
            }
        }
        let result_id = match self.find_open_buffer_for_path(&result_path) {
            Some(id) => {
                let _ = self.backend.switch_to_id(id);
                id
            }
            None => match self.backend.open_buffer(Some(result_path.clone())) {
                Ok(id) => {
                    let _ = self.backend.switch_to_id(id);
                    id
                }
                Err(error) => {
                    self.backend.status_message =
                        Some(format!("merge: cannot open result buffer: {error}"));
                    return false;
                }
            },
        };
        let _ = self.backend.sync_pending_events();

        let temp_dir = merge_temp_dir();
        let ours_buffer_id =
            self.open_merge_side(&temp_dir, "ours", &title, session.stages.ours.as_ref());
        let base_buffer_id =
            self.open_merge_side(&temp_dir, "base", &title, session.stages.base.as_ref());
        let theirs_buffer_id =
            self.open_merge_side(&temp_dir, "theirs", &title, session.stages.theirs.as_ref());
        let conflict_count = session.conflicts.len();
        let mut workspace = MergeWorkspace::new(MergeWorkspaceInit {
            title,
            relative: relative_display.clone(),
            session,
            result_buffer_id: result_id,
            ours_buffer_id,
            base_buffer_id,
            theirs_buffer_id,
            reference_dir: Some(temp_dir),
            conflict_files,
        });
        workspace.apply_settings(self.config.merge.layout, self.config.merge.show_base);
        let ending = workspace.session.result_line_ending.as_str();
        let _ = self.backend.send_edit("normalize_line_endings", json!({ "line_ending": ending }));
        let viewport = self.tabs.new_merge_tab(result_id, self.viewport, workspace);
        self.viewport = viewport;
        self.mode = Mode::Merge;
        self.input_state.reset();
        self.backend.status_message =
            Some(format!("merge: {relative_display} ({conflict_count} conflicts)"));
        true
    }

    fn resolve_merge_cli_path(&self, value: &str) -> PathBuf {
        let path = PathBuf::from(value);
        if path.is_absolute() {
            return path;
        }
        let candidate = self.working_dir.join(&path);
        if candidate.exists() {
            return candidate;
        }
        if let Ok(Some(repository)) = git::GitRepository::discover(&self.working_dir) {
            let from_root = repository.root().join(&path);
            if from_root.exists() {
                return from_root;
            }
        }
        candidate
    }

    fn open_merge_side(
        &mut self,
        temp_dir: &Path,
        name: &str,
        file_name: &str,
        side: Option<&MergeSide>,
    ) -> Option<BufferId> {
        let side = side?;
        let dir = temp_dir.join(name);
        std::fs::create_dir_all(&dir).ok()?;
        let path = dir.join(file_name);
        std::fs::write(&path, side.text()).ok()?;
        self.backend.open_buffer(Some(path)).ok()
    }

    /// Per-tick merge sync: anchors follow live result edits and the cursor
    /// tracks the active result buffer in Insert mode.
    pub(crate) fn pump_merge_workspace(&mut self) {
        if self.tabs.focused_kind() != TabKind::Merge {
            return;
        }
        self.sync_merge_workspace_from_backend();
        let active_result_cursor = self.tabs.focused_merge_workspace().and_then(|ws| {
            (self.mode == Mode::Insert && self.backend.active().id == ws.result_buffer_id)
                .then_some(self.backend.cursor_line)
        });
        if let Some(ws) = self.tabs.focused_merge_workspace_mut() {
            if let Some(cursor) = active_result_cursor {
                let line_count = ws.session.result_lines.len();
                ws.cursor_row = cursor.min(line_count.saturating_sub(1));
                ws.selected_conflict = ws.session.conflict_at_line(ws.cursor_row);
            }
            let visible = self.last_editor_height.saturating_sub(3).max(1);
            ws.ensure_cursor_visible(visible);
        }
    }

    fn sync_merge_workspace_from_backend(&mut self) {
        let Some(result_id) = self.tabs.focused_merge_workspace().map(|ws| ws.result_buffer_id)
        else {
            return;
        };
        let _ = self.backend.sync_pending_events();
        let _ = self.backend.sync_pending_events_for_whole_document();
        let lines = self
            .backend
            .all_bufs()
            .iter()
            .find(|buf| buf.id == result_id)
            .map(|buf| buf.lines.clone());
        if let (Some(ws), Some(lines)) = (self.tabs.focused_merge_workspace_mut(), lines)
            && ws.sync_from_buffer(&lines)
        {
            ws.saved = false;
        }
    }

    /// Returns a blocking message when `:w`/`:wq` should refuse to save the
    /// focused merge result.
    pub(crate) fn merge_save_block_message(&mut self) -> Option<String> {
        if self.tabs.focused_kind() != TabKind::Merge {
            return None;
        }
        self.sync_merge_workspace_from_backend();
        let ws = self.tabs.focused_merge_workspace()?;
        let unresolved = ws.session.unresolved_count();
        if unresolved > 0 {
            return Some(format!(
                "merge: {unresolved} unresolved conflict(s); resolve first or use :w!/:wq! to force"
            ));
        }
        let stray = if self.config.merge.guard_conflict_markers {
            ws.session.stray_markers().len()
        } else {
            0
        };
        if stray > 0 {
            return Some(format!(
                "merge: {stray} conflict marker line(s) remain; resolve first or use :w!/:wq! to force"
            ));
        }
        None
    }

    /// Marks a merge quit as an abort when unresolved conflicts remain or the
    /// result was never saved since the last edit.
    pub(crate) fn note_merge_quit(&mut self) {
        if self.tabs.focused_kind() != TabKind::Merge {
            return;
        }
        let blocked = self.merge_save_block_message().is_some();
        let saved = self.tabs.focused_merge_workspace().is_some_and(|ws| ws.saved);
        if blocked || !saved {
            self.exit_code = 1;
        }
    }

    pub(in crate::app) fn handle_merge_key(&mut self, key: KeyEvent) {
        if self.tabs.focused_kind() != TabKind::Merge {
            return;
        }
        if key.modifiers.contains(KeyModifiers::CONTROL) {
            match key.code {
                KeyCode::Char('c') => {
                    if let Some(ws) = self.tabs.focused_merge_workspace_mut() {
                        ws.pending_key = None;
                    }
                    self.input_state.reset();
                }
                KeyCode::Char('r') => {
                    let _ = self.backend.send_edit("redo", json!([]));
                    self.backend.status_message = Some(String::from("merge: redo"));
                }
                _ => {}
            }
            return;
        }
        if key.modifiers.contains(KeyModifiers::ALT) {
            return;
        }
        if let Some(pending) = self.tabs.focused_merge_workspace().and_then(|ws| ws.pending_key) {
            self.handle_merge_prefix_key(pending, key);
            return;
        }
        match key.code {
            KeyCode::Char('j') | KeyCode::Down => self.move_merge_cursor(1),
            KeyCode::Char('k') | KeyCode::Up => self.move_merge_cursor(-1),
            KeyCode::Char(']') | KeyCode::Char('[') | KeyCode::Char('c') => {
                if let KeyCode::Char(ch) = key.code
                    && let Some(ws) = self.tabs.focused_merge_workspace_mut()
                {
                    ws.pending_key = Some(ch);
                }
            }
            KeyCode::Char('1') => self.resolve_merge_conflict(ConflictResolution::Ours),
            KeyCode::Char('2') => self.resolve_merge_conflict(ConflictResolution::Theirs),
            KeyCode::Char('3') => self.resolve_merge_conflict(ConflictResolution::BothOursFirst),
            KeyCode::Char('4') => self.resolve_merge_conflict(ConflictResolution::BothTheirsFirst),
            KeyCode::Char('0') => self.resolve_merge_conflict(ConflictResolution::Base),
            KeyCode::Char('r') => self.resolve_merge_conflict(ConflictResolution::Unresolved),
            KeyCode::Char('i') => self.merge_enter_insert_mode(),
            KeyCode::Char('u') => {
                let _ = self.backend.send_edit("undo", json!([]));
                self.backend.status_message = Some(String::from("merge: undo"));
            }
            KeyCode::Char('V') => {
                if let Some(ws) = self.tabs.focused_merge_workspace_mut() {
                    ws.layout = ws.layout.next();
                    ws.pending_key = None;
                    self.backend.status_message =
                        Some(format!("merge layout: {}", ws.layout.label()));
                }
            }
            KeyCode::Char('b') => {
                if let Some(ws) = self.tabs.focused_merge_workspace_mut() {
                    ws.show_base = !ws.show_base;
                }
            }
            KeyCode::Char('F') => {
                if let Some(ws) = self.tabs.focused_merge_workspace_mut() {
                    ws.drawer_open = !ws.drawer_open;
                }
            }
            KeyCode::Char('h') | KeyCode::Left => {
                if let Some(ws) = self.tabs.focused_merge_workspace_mut() {
                    ws.hscroll = ws.hscroll.saturating_sub(4);
                }
            }
            KeyCode::Char('l') | KeyCode::Right => {
                if let Some(ws) = self.tabs.focused_merge_workspace_mut() {
                    ws.hscroll = ws.hscroll.saturating_add(4);
                }
            }
            KeyCode::Char(':') => self.dispatch(Action::EnterCommandMode, key),
            KeyCode::Esc => {
                if let Some(ws) = self.tabs.focused_merge_workspace_mut() {
                    ws.pending_key = None;
                }
                self.input_state.reset();
            }
            _ => {}
        }
    }

    fn handle_merge_prefix_key(&mut self, pending: char, key: KeyEvent) {
        let KeyCode::Char(next) = key.code else {
            if let Some(ws) = self.tabs.focused_merge_workspace_mut() {
                ws.pending_key = None;
            }
            return;
        };
        if let Some(ws) = self.tabs.focused_merge_workspace_mut() {
            ws.pending_key = None;
        }
        match (pending, next) {
            (']', 'x') => self.goto_merge_conflict(true),
            ('[', 'x') => self.goto_merge_conflict(false),
            ('c', 'o') => self.resolve_merge_conflict(ConflictResolution::Ours),
            ('c', 't') => self.resolve_merge_conflict(ConflictResolution::Theirs),
            ('c', 'b') => self.resolve_merge_conflict(ConflictResolution::BothOursFirst),
            ('c', 'B') => self.resolve_merge_conflict(ConflictResolution::BothTheirsFirst),
            ('c', 'a') => self.resolve_merge_conflict(ConflictResolution::Base),
            _ => {}
        }
    }

    fn move_merge_cursor(&mut self, delta: isize) {
        if let Some(ws) = self.tabs.focused_merge_workspace_mut() {
            ws.move_cursor(delta);
            ws.pending_key = None;
        }
        self.ensure_merge_cursor_visible();
    }

    fn goto_merge_conflict(&mut self, forward: bool) {
        let moved =
            self.tabs.focused_merge_workspace_mut().is_some_and(|ws| ws.goto_conflict(forward));
        if moved {
            self.ensure_merge_cursor_visible();
        } else {
            self.backend.status_message = Some(String::from("merge: no conflicts"));
        }
    }

    fn ensure_merge_cursor_visible(&mut self) {
        let visible = self.last_editor_height.saturating_sub(3).max(1);
        if let Some(ws) = self.tabs.focused_merge_workspace_mut() {
            ws.ensure_cursor_visible(visible);
        }
    }

    fn merge_enter_insert_mode(&mut self) {
        let Some((result_id, row)) =
            self.tabs.focused_merge_workspace().map(|ws| (ws.result_buffer_id, ws.cursor_row))
        else {
            return;
        };
        let _ = self.backend.switch_to_id(result_id);
        let _ = self.backend.restore_cursor(result_id, row, 0);
        self.backend.cursor_line = row;
        self.backend.cursor_col = 0;
        self.input_state.reset();
        self.insert_buffer.clear();
        self.mode = Mode::Insert;
    }

    pub(crate) fn resolve_merge_conflict(&mut self, resolution: ConflictResolution) {
        let resolved = {
            let Some(ws) = self.tabs.focused_merge_workspace_mut() else {
                return;
            };
            let Some(index) = ws.current_conflict() else {
                self.backend.status_message =
                    Some(String::from("merge: cursor not inside a conflict"));
                return;
            };
            let result_id = ws.result_buffer_id;
            ws.session.resolve(index, resolution).map(|edit| (index, edit, result_id))
        };
        let Some((index, edit, result_id)) = resolved else {
            return;
        };
        let _ = self.backend.switch_to_id(result_id);
        if let Err(error) =
            self.backend.replace_line_span(edit.range.start, edit.range.end, &edit.lines)
        {
            self.backend.status_message = Some(format!("merge: edit failed: {error}"));
            return;
        }
        self.sync_merge_workspace_from_backend();
        let mut summary = {
            let Some(ws) = self.tabs.focused_merge_workspace_mut() else {
                return;
            };
            // Re-sync anchors against the actual backend lines in case the edit
            // was normalized differently by the core.
            ws.result_fingerprint = 0;
            let line_count = ws.session.result_lines.len();
            ws.cursor_row = edit.range.start.min(line_count.saturating_sub(1));
            ws.selected_conflict = Some(index);
            let total = ws.session.conflicts.len();
            let label = ws.session.conflicts.get(index).map(|hunk| hunk.resolution.label());
            let done = !ws.session.has_pending_conflicts();
            (index + 1, total, label.unwrap_or("?"), done)
        };
        self.sync_merge_workspace_from_backend();
        if self.config.merge.auto_advance_conflict && !summary.3 {
            let next = self.tabs.focused_merge_workspace_mut().and_then(|ws| {
                let total = ws.session.conflicts.len();
                if total == 0 {
                    return None;
                }
                let start = (index + 1) % total;
                for offset in 0..total {
                    let candidate = (start + offset) % total;
                    let hunk = ws.session.conflicts.get(candidate)?;
                    if !hunk.is_resolved() {
                        ws.cursor_row = hunk.result_range.start;
                        ws.selected_conflict = Some(candidate);
                        return Some(candidate);
                    }
                }
                None
            });
            if let Some(next) = next {
                summary.0 = next + 1;
                summary.2 = self
                    .tabs
                    .focused_merge_workspace()
                    .and_then(|ws| ws.session.conflicts.get(next))
                    .map(|hunk| hunk.resolution.label())
                    .unwrap_or("?");
            }
        }
        self.ensure_merge_cursor_visible();
        self.backend.status_message = Some(if summary.3 {
            format!("merge: conflict {}/{} {} — all resolved", summary.0, summary.1, summary.2)
        } else {
            format!("merge: conflict {}/{} -> {}", summary.0, summary.1, summary.2)
        });
    }
}

fn merge_temp_dir() -> PathBuf {
    std::env::temp_dir().join(format!(
        "ee-merge-{}-{}",
        std::process::id(),
        MERGE_REFERENCE_COUNTER.fetch_add(1, Ordering::Relaxed)
    ))
}
