//! `impl App` methods: diff workspace lifecycle, background worker pumping,
//! and target resolution.

use std::sync::atomic::{AtomicU64, Ordering};

use ee_diff::DiffOptions;

use super::*;
use crate::buffer::BufferId;
use crate::diff_target::DiffTarget;
use crate::diff_worker::{DiffFileSnapshot, DiffLoadSpec, DiffStatusSnapshot, DiffWorkerResult};
use crate::ui::diff_view::{DIFF_RE_DIFF_DEBOUNCE, DiffWorkspace, DiffWorkspaceInit};

static DIFF_REFERENCE_COUNTER: AtomicU64 = AtomicU64::new(1);

impl App {
    /// Opens a `TabKind::Diff` workspace comparing the active buffer to HEAD.
    pub(crate) fn open_diff_workspace(&mut self) {
        self.open_diff_workspace_target(DiffTarget::WorkingTree, None);
    }

    /// Opens a `TabKind::Diff` workspace for `target`, optionally for an
    /// explicit path instead of the active buffer.
    pub(crate) fn open_diff_workspace_target(&mut self, target: DiffTarget, path: Option<PathBuf>) {
        if self.block_active_vlf_source_control("diff view") {
            return;
        }
        let active_id = self.backend.active().id;
        let (work_path, relative, repo_root) = match self.resolve_diff_target_path(&target, path) {
            Ok(resolved) => resolved,
            Err(message) => {
                self.backend.status_message = Some(message);
                return;
            }
        };
        let right_buffer_id = if target.right_is_live() {
            self.find_open_buffer_for_path(&work_path).unwrap_or(active_id)
        } else {
            active_id
        };
        let workspace = DiffWorkspace::new_loading(DiffWorkspaceInit {
            target: target.clone(),
            path: work_path,
            relative,
            repo_root,
            right_buffer_id,
            options: DiffOptions::default(),
            sidebar_open: DiffWorkspace::default_sidebar_open(&target),
        });
        let viewport = self.tabs.new_diff_tab(right_buffer_id, self.viewport, workspace);
        self.viewport = viewport;
        self.mode = Mode::Diff;
        self.input_state.reset();
        self.submit_diff_file_load();
        self.backend.status_message = Some(format!("diff: {}", target.label()));
    }

    /// Requests a fresh file load for the focused diff workspace.
    pub(crate) fn reload_diff_workspace(&mut self) {
        if let Some(ws) = self.tabs.focused_diff_workspace_mut() {
            ws.loading = true;
            ws.summary = None;
            ws.notes.clear();
            ws.visual_anchor = None;
            ws.sidebar.loaded_at = None;
        }
        self.submit_diff_file_load();
    }

    /// Replaces the focused workspace's file (sidebar navigation).
    pub(crate) fn load_diff_file_in_workspace(&mut self, path: PathBuf, relative: Option<PathBuf>) {
        if self.tabs.focused_kind() != TabKind::Diff {
            return;
        }
        if let Some(ws) = self.tabs.focused_diff_workspace_mut() {
            ws.path = path.clone();
            ws.relative = relative.clone();
            ws.title = relative
                .as_deref()
                .and_then(|path| path.file_name())
                .or_else(|| path.file_name())
                .and_then(|name| name.to_str())
                .unwrap_or("diff")
                .to_owned();
            ws.loading = true;
            ws.summary = None;
            ws.notes.clear();
            ws.visual_anchor = None;
            if let Some(relative) = &relative {
                ws.sidebar.select_path(relative);
            }
        }
        self.submit_diff_file_load();
    }

    /// Submits the worker file job for the focused workspace's current target.
    fn submit_diff_file_load(&mut self) {
        let Some((target, path, relative, repo_root)) =
            self.tabs.focused_diff_workspace().map(|ws| {
                (ws.target.clone(), ws.path.clone(), ws.relative.clone(), ws.repo_root.clone())
            })
        else {
            return;
        };
        let right_override =
            if target.right_is_live() { self.live_right_lines(&path) } else { None };
        let spec = DiffLoadSpec {
            target,
            repo_root: repo_root.clone(),
            path,
            relative,
            options: self.tabs.focused_diff_workspace().map(|ws| ws.options).unwrap_or_default(),
            right_override,
        };
        let generation = self.diff_worker.request_file(spec);
        if let Some(ws) = self.tabs.focused_diff_workspace_mut() {
            ws.load_generation = generation;
            ws.align_in_flight = false;
        }
        if let Some(root) = repo_root {
            self.request_diff_status(root);
        }
    }

    fn request_diff_status(&mut self, repo_root: PathBuf) {
        let generation = self.diff_worker.request_status(repo_root);
        if let Some(ws) = self.tabs.focused_diff_workspace_mut() {
            ws.status_generation = generation;
            ws.status_in_flight = true;
            if ws.sidebar.loaded_at.is_none() {
                ws.sidebar.loading = true;
            }
        }
    }

    /// Debounced diff pump called from the event loop and tests.
    pub(crate) fn pump_diff_workspace(&mut self) {
        self.pump_diff_workspace_at(Instant::now());
    }

    pub(crate) fn pump_diff_workspace_at(&mut self, now: Instant) {
        if self.tabs.focused_kind() != TabKind::Diff {
            return;
        }
        self.pump_diff_worker_results();
        let (repo_root, status_in_flight, sidebar_stale) = match self.tabs.focused_diff_workspace()
        {
            Some(ws) => (ws.repo_root.clone(), ws.status_in_flight, ws.sidebar.needs_refresh(now)),
            None => (None, true, false),
        };
        if !status_in_flight
            && sidebar_stale
            && let Some(root) = repo_root
        {
            self.request_diff_status(root);
        }
        self.pump_diff_realign(now);
        self.ensure_diff_cursor_visible();
    }

    fn pump_diff_realign(&mut self, now: Instant) {
        let Some((right_id, editable, loaded)) = self
            .tabs
            .focused_diff_workspace()
            .map(|ws| (ws.right_buffer_id, ws.right_editable, !ws.loading))
        else {
            return;
        };
        if !editable || !loaded {
            return;
        }
        let Some(current_fingerprint) = self
            .backend
            .all_bufs()
            .iter()
            .find(|buf| buf.id == right_id)
            .map(|buf| git::buffer_fingerprint(None, &buf.lines))
        else {
            return;
        };
        let mut request = None;
        if let Some(ws) = self.tabs.focused_diff_workspace_mut() {
            if ws.right_fingerprint != current_fingerprint {
                ws.right_fingerprint = current_fingerprint;
                ws.dirty_since = Some(now);
            }
            if !ws.align_in_flight
                && ws
                    .dirty_since
                    .is_some_and(|since| now.duration_since(since) >= DIFF_RE_DIFF_DEBOUNCE)
            {
                request = Some((
                    right_id,
                    ws.diff.left_lines().to_vec(),
                    ws.options,
                    current_fingerprint,
                ));
            }
        }
        let Some((right_buffer_id, left, options, fingerprint)) = request else {
            return;
        };
        self.sync_diff_backend_lines();
        let right = self
            .backend
            .all_bufs()
            .iter()
            .find(|buf| buf.id == right_buffer_id)
            .map(|buf| buf.lines.clone())
            .unwrap_or_default();
        let generation = self.diff_worker.request_align(left, right, options);
        if let Some(ws) = self.tabs.focused_diff_workspace_mut() {
            ws.align_generation = generation;
            ws.align_in_flight = true;
            ws.pending_align_fingerprint = fingerprint;
            ws.dirty_since = None;
        }
    }

    fn pump_diff_worker_results(&mut self) {
        let results = self.diff_worker.poll();
        for result in results {
            match result {
                DiffWorkerResult::Status { generation, result } => {
                    self.apply_diff_status_result(generation, result);
                }
                DiffWorkerResult::File { generation, result } => {
                    self.apply_diff_file_result(generation, *result);
                }
                DiffWorkerResult::Align { generation, diff } => {
                    let matches = self
                        .tabs
                        .focused_diff_workspace()
                        .is_some_and(|ws| ws.align_generation == generation);
                    if matches {
                        let fingerprint = self
                            .tabs
                            .focused_diff_workspace()
                            .map(|ws| ws.pending_align_fingerprint)
                            .unwrap_or_default();
                        if let Some(ws) = self.tabs.focused_diff_workspace_mut() {
                            ws.install_aligned(diff, fingerprint);
                        }
                    }
                }
            }
        }
    }

    /// Re-submits alignment for the current right lines (whitespace toggles).
    pub(crate) fn recompute_diff_workspace_now(&mut self) {
        let Some((right_id, left, options, right_fallback)) =
            self.tabs.focused_diff_workspace().filter(|ws| !ws.loading).map(|ws| {
                (
                    ws.right_buffer_id,
                    ws.diff.left_lines().to_vec(),
                    ws.options,
                    ws.diff.right_lines().to_vec(),
                )
            })
        else {
            return;
        };
        self.sync_diff_backend_lines();
        let right = self
            .backend
            .all_bufs()
            .iter()
            .find(|buf| buf.id == right_id)
            .map(|buf| buf.lines.clone())
            .unwrap_or(right_fallback);
        let fingerprint = git::buffer_fingerprint(None, &right);
        let generation = self.diff_worker.request_align(left, right, options);
        if let Some(ws) = self.tabs.focused_diff_workspace_mut() {
            ws.align_generation = generation;
            ws.align_in_flight = true;
            ws.pending_align_fingerprint = fingerprint;
            ws.dirty_since = None;
        }
    }

    fn apply_diff_status_result(
        &mut self,
        generation: u64,
        result: Result<DiffStatusSnapshot, String>,
    ) {
        let Some(expected) = self.tabs.focused_diff_workspace().map(|ws| ws.status_generation)
        else {
            return;
        };
        if generation != expected {
            return;
        }
        match result {
            Ok(snapshot) => {
                if let Some(ws) = self.tabs.focused_diff_workspace_mut() {
                    ws.sidebar.apply_snapshot(&snapshot);
                    ws.status_in_flight = false;
                }
            }
            Err(message) => {
                if let Some(ws) = self.tabs.focused_diff_workspace_mut() {
                    ws.sidebar.loading = false;
                    ws.sidebar.loaded_at = Some(Instant::now());
                    ws.status_in_flight = false;
                }
                self.backend.status_message = Some(format!("diff status: {message}"));
            }
        }
    }

    fn apply_diff_file_result(
        &mut self,
        generation: u64,
        result: Result<DiffFileSnapshot, String>,
    ) {
        let Some((expected, work_path)) =
            self.tabs.focused_diff_workspace().map(|ws| (ws.load_generation, ws.path.clone()))
        else {
            return;
        };
        if generation != expected {
            return;
        }
        let snapshot = match result {
            Ok(snapshot) => snapshot,
            Err(message) => {
                if let Some(ws) = self.tabs.focused_diff_workspace_mut() {
                    ws.install_error(message.clone());
                }
                self.backend.status_message = Some(format!("diff: {message}"));
                return;
            }
        };
        let temp_dir = diff_temp_dir();
        if let Err(error) = std::fs::create_dir_all(temp_dir.join("left"))
            .and_then(|()| std::fs::create_dir_all(temp_dir.join("right")))
        {
            let _ = std::fs::remove_dir_all(&temp_dir);
            self.fail_diff_file_load(format!("cannot create reference directory: {error}"));
            return;
        }
        let file_name = if snapshot.title.is_empty() {
            String::from("reference.txt")
        } else {
            snapshot.title.clone()
        };
        let left_path = temp_dir.join("left").join(&file_name);
        if let Err(error) = std::fs::write(&left_path, &snapshot.left.text) {
            let _ = std::fs::remove_dir_all(&temp_dir);
            self.fail_diff_file_load(format!("cannot write reference: {error}"));
            return;
        }
        let left_id = match self.backend.open_buffer(Some(left_path)) {
            Ok(id) => id,
            Err(error) => {
                let _ = std::fs::remove_dir_all(&temp_dir);
                self.fail_diff_file_load(format!("cannot open reference view: {error}"));
                return;
            }
        };
        let right_id = if snapshot.right_live {
            match self.find_or_open_worktree_buffer(&work_path) {
                Some(id) => id,
                None => {
                    let _ = std::fs::remove_dir_all(&temp_dir);
                    self.fail_diff_file_load(String::from("cannot open worktree buffer"));
                    return;
                }
            }
        } else {
            let right_path = temp_dir.join("right").join(&file_name);
            if let Err(error) = std::fs::write(&right_path, &snapshot.right.text) {
                let _ = std::fs::remove_dir_all(&temp_dir);
                self.fail_diff_file_load(format!("cannot write target reference: {error}"));
                return;
            }
            match self.backend.open_buffer(Some(right_path)) {
                Ok(id) => id,
                Err(error) => {
                    let _ = std::fs::remove_dir_all(&temp_dir);
                    self.fail_diff_file_load(format!("cannot open target view: {error}"));
                    return;
                }
            }
        };
        let _ = self.backend.switch_to_id(right_id);
        let _ = self.backend.sync_pending_events();
        let fingerprint = git::buffer_fingerprint(None, &snapshot.right.lines);
        if let Some(ws) = self.tabs.focused_diff_workspace_mut() {
            ws.install_snapshot(snapshot, left_id, right_id, Some(temp_dir), fingerprint);
        }
        self.tabs.focused_windows_mut().set_focused_buffer(right_id);
    }

    fn fail_diff_file_load(&mut self, message: String) {
        if let Some(ws) = self.tabs.focused_diff_workspace_mut() {
            ws.install_error(message.clone());
        }
        self.backend.status_message = Some(format!("diff: {message}"));
    }

    /// Resolves the worktree path, repo-relative path, and repo root for a
    /// target request.
    fn resolve_diff_target_path(
        &self,
        target: &DiffTarget,
        path: Option<PathBuf>,
    ) -> Result<(PathBuf, Option<PathBuf>, Option<PathBuf>), String> {
        if let DiffTarget::TwoFiles { left, right } = target {
            let left = self.absolutize_diff_path(left);
            let right = self.absolutize_diff_path(right);
            if !left.exists() {
                return Err(format!("diff: left file not found: {}", left.display()));
            }
            if !right.exists() {
                return Err(format!("diff: right file not found: {}", right.display()));
            }
            let repo_root = match git::GitRepository::discover(&right) {
                Ok(Some(repository)) => Some(repository.root().to_path_buf()),
                _ => match git::GitRepository::discover(&left) {
                    Ok(Some(repository)) => Some(repository.root().to_path_buf()),
                    _ => None,
                },
            };
            return Ok((right, None, repo_root));
        }
        let base = path
            .or_else(|| {
                self.tabs
                    .focused_diff_workspace()
                    .filter(|_| self.tabs.focused_kind() == TabKind::Diff)
                    .map(|ws| ws.path.clone())
            })
            .or_else(|| self.backend.active().path.clone())
            .ok_or_else(|| String::from("diff: current buffer has no file path"))?;
        let absolute = self.absolutize_diff_path(&base);
        let repository = git::GitRepository::discover(&absolute)
            .map_err(|error| format!("diff: repository error: {error}"))?
            .ok_or_else(|| String::from("diff: path is not inside a Git repository"))?;
        let relative = repository
            .relative_path_for(&absolute)
            .map_err(|error| format!("diff: cannot resolve path: {error}"))?;
        let root = repository.root().to_path_buf();
        Ok((absolute, Some(relative), Some(root)))
    }

    fn absolutize_diff_path(&self, path: &Path) -> PathBuf {
        if path.is_absolute() {
            return path.to_path_buf();
        }
        let candidate = self.working_dir.join(path);
        if candidate.exists() {
            return candidate;
        }
        if let Ok(Some(repository)) = git::GitRepository::discover(&self.working_dir)
            && repository.root().join(path).exists()
        {
            return repository.root().join(path);
        }
        candidate
    }

    /// Finds an already-open non-VLF buffer for `path`.
    pub(crate) fn find_open_buffer_for_path(&self, path: &Path) -> Option<BufferId> {
        let target = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        self.backend.all_bufs().iter().find_map(|buf| {
            if buf.is_vlf {
                return None;
            }
            let buf_path = buf.path.as_ref()?;
            let candidate = std::fs::canonicalize(buf_path).unwrap_or_else(|_| buf_path.clone());
            (candidate == target).then_some(buf.id)
        })
    }

    fn live_right_lines(&self, path: &Path) -> Option<Vec<String>> {
        let id = self.find_open_buffer_for_path(path)?;
        let buf = self.backend.all_bufs().iter().find(|buf| buf.id == id)?;
        buf.is_fully_cached().then(|| buf.lines.clone())
    }

    fn find_or_open_worktree_buffer(&mut self, path: &Path) -> Option<BufferId> {
        if let Some(id) = self.find_open_buffer_for_path(path) {
            let _ = self.backend.switch_to_id(id);
            return Some(id);
        }
        match self.backend.open_buffer(Some(path.to_path_buf())) {
            Ok(id) => Some(id),
            Err(error) => {
                self.backend.status_message =
                    Some(format!("diff: cannot open {}: {error}", path.display()));
                None
            }
        }
    }

    /// Aligns the editor mode with the focused tab's kind after tab switches.
    pub(crate) fn sync_mode_to_focused_tab(&mut self) {
        if self.mode == Mode::Insert {
            self.enter_normal_mode();
        }
        match self.tabs.focused_kind() {
            TabKind::Diff => self.mode = Mode::Diff,
            TabKind::Merge => self.mode = Mode::Merge,
            TabKind::Editor => {
                if matches!(self.mode, Mode::Diff | Mode::Merge) {
                    self.mode = Mode::Normal;
                }
            }
        }
    }

    pub(crate) fn sync_diff_backend_lines(&mut self) {
        let _ = self.backend.sync_pending_events();
        let _ = self.backend.sync_pending_events_for_whole_document();
    }
}

fn diff_temp_dir() -> PathBuf {
    std::env::temp_dir().join(format!(
        "ee-diff-{}-{}",
        std::process::id(),
        DIFF_REFERENCE_COUNTER.fetch_add(1, Ordering::Relaxed)
    ))
}
