use std::collections::HashSet;

use ratatui::layout::Rect;

use crate::app::{Mode, Viewport};
use crate::buffer::BufferId;
use crate::ui::diff_view::DiffWorkspace;
use crate::ui::merge_view::MergeWorkspace;

pub(crate) type WindowId = u32;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SplitDir {
    /// Windows stacked top-to-bottom (`:sp` / `Ctrl-W s`).
    Horizontal,
    /// Windows side-by-side left-to-right (`:vs` / `Ctrl-W v`).
    Vertical,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ViewDirection {
    Left,
    Down,
    Up,
    Right,
}

/// One visible pane; owns a saved viewport used when the window is inactive.
#[derive(Debug, Clone)]
pub(crate) struct Window {
    pub(crate) id: WindowId,
    pub(crate) buffer_id: BufferId,
    /// Viewport saved when this window loses focus (active window's viewport
    /// lives in `App.viewport`).
    pub(crate) saved_viewport: Viewport,
}

/// Flat-list window layout: one or more windows in a single split direction.
///
/// The active window's viewport is kept in `App.viewport` (not here) for
/// backward compatibility with existing tests.  When focus changes the old
/// window's viewport is saved here and the new window's saved_viewport is
/// swapped into `App.viewport`.
#[derive(Debug)]
pub(crate) struct WindowLayout {
    windows: Vec<Window>,
    /// Index of the currently focused window in `windows`.
    focused: usize,
    /// Direction used when splitting.
    pub(crate) split_dir: SplitDir,
    next_id: WindowId,
}

impl WindowLayout {
    pub(crate) fn new(buffer_id: BufferId) -> Self {
        let win = Window { id: 1, buffer_id, saved_viewport: Viewport::default() };
        Self { windows: vec![win], focused: 0, split_dir: SplitDir::Horizontal, next_id: 2 }
    }

    pub(crate) fn from_parts(windows: Vec<Window>, focused: usize, split_dir: SplitDir) -> Self {
        let next_id = windows.iter().map(|window| window.id).max().unwrap_or(0).saturating_add(1);
        let focused = focused.min(windows.len().saturating_sub(1));
        Self { windows, focused, split_dir, next_id }
    }

    pub(crate) fn windows(&self) -> &[Window] {
        &self.windows
    }

    pub(crate) fn focused_idx(&self) -> usize {
        self.focused
    }

    pub(crate) fn focused_window(&self) -> &Window {
        &self.windows[self.focused]
    }

    /// Split the focused window, assigning `buffer_id` to the new pane.
    /// The new window becomes focused.  `dir` overrides the layout direction.
    ///
    /// Returns the id of the new window.
    pub(crate) fn split(
        &mut self,
        dir: SplitDir,
        buffer_id: BufferId,
        active_viewport: Viewport,
    ) -> (WindowId, Viewport) {
        // Save the current active viewport into the focused window.
        let focused_buffer_id = self.windows[self.focused].buffer_id;
        self.windows[self.focused].saved_viewport = active_viewport;
        self.split_dir = dir;

        let id = self.next_id;
        self.next_id += 1;
        let initial_viewport =
            if focused_buffer_id == buffer_id { active_viewport } else { Viewport::default() };
        let win = Window { id, buffer_id, saved_viewport: initial_viewport };
        self.windows.insert(self.focused + 1, win);
        self.focused += 1;

        (id, initial_viewport)
    }

    /// Close the focused window.  Fails (returns `None`) if it would leave
    /// zero windows.  Returns the viewport that should become `App.viewport`.
    pub(crate) fn close_focused(&mut self) -> Option<Viewport> {
        if self.windows.len() <= 1 {
            return None;
        }
        self.windows.remove(self.focused);
        if self.focused >= self.windows.len() {
            self.focused = self.windows.len() - 1;
        }
        let new_vp = self.windows[self.focused].saved_viewport;
        Some(new_vp)
    }

    pub(crate) fn close_others(&mut self, active_viewport: Viewport) -> Viewport {
        self.windows[self.focused].saved_viewport = active_viewport;
        let focused = self.windows[self.focused].clone();
        let viewport = focused.saved_viewport;
        self.windows = vec![focused];
        self.focused = 0;
        viewport
    }

    /// Move focus to the next window (wrapping), returning the viewport to
    /// restore into `App.viewport`.
    pub(crate) fn focus_next(&mut self, active_viewport: Viewport) -> Viewport {
        if self.windows.len() <= 1 {
            return active_viewport;
        }
        self.windows[self.focused].saved_viewport = active_viewport;
        self.focused = (self.focused + 1) % self.windows.len();
        self.windows[self.focused].saved_viewport
    }

    /// Move focus to the previous window (wrapping).
    pub(crate) fn focus_prev(&mut self, active_viewport: Viewport) -> Viewport {
        if self.windows.len() <= 1 {
            return active_viewport;
        }
        self.windows[self.focused].saved_viewport = active_viewport;
        self.focused = if self.focused == 0 { self.windows.len() - 1 } else { self.focused - 1 };
        self.windows[self.focused].saved_viewport
    }

    fn adjacent_index(&self, direction: ViewDirection) -> Option<usize> {
        let delta = match (self.split_dir, direction) {
            (SplitDir::Vertical, ViewDirection::Left)
            | (SplitDir::Horizontal, ViewDirection::Up) => -1,
            (SplitDir::Vertical, ViewDirection::Right)
            | (SplitDir::Horizontal, ViewDirection::Down) => 1,
            _ => return None,
        };

        match delta {
            -1 => self.focused.checked_sub(1),
            1 => {
                let next = self.focused + 1;
                (next < self.windows.len()).then_some(next)
            }
            _ => None,
        }
    }

    pub(crate) fn focus_direction(
        &mut self,
        direction: ViewDirection,
        active_viewport: Viewport,
    ) -> Viewport {
        let Some(target) = self.adjacent_index(direction) else {
            return active_viewport;
        };
        self.windows[self.focused].saved_viewport = active_viewport;
        self.focused = target;
        self.windows[self.focused].saved_viewport
    }

    pub(crate) fn swap_focused_with_direction(&mut self, direction: ViewDirection) -> bool {
        let Some(target) = self.adjacent_index(direction) else {
            return false;
        };
        self.windows.swap(self.focused, target);
        self.focused = target;
        true
    }

    pub(crate) fn transpose(&mut self) {
        self.split_dir = match self.split_dir {
            SplitDir::Horizontal => SplitDir::Vertical,
            SplitDir::Vertical => SplitDir::Horizontal,
        };
    }

    /// Return an iterator over `(window, rect)` pairs given the total area.
    /// Windows are distributed evenly.
    pub(crate) fn compute_rects(&self, area: Rect) -> Vec<(WindowId, Rect)> {
        let n = self.windows.len() as u16;
        if n == 0 {
            return Vec::new();
        }
        let mut result = Vec::with_capacity(self.windows.len());
        match self.split_dir {
            SplitDir::Horizontal => {
                let h = area.height / n;
                let extra = area.height % n;
                let mut y = area.y;
                for (i, win) in self.windows.iter().enumerate() {
                    let height = h + if i as u16 == n - 1 { extra } else { 0 };
                    result.push((win.id, Rect { x: area.x, y, width: area.width, height }));
                    y += height;
                }
            }
            SplitDir::Vertical => {
                let w = area.width / n;
                let extra = area.width % n;
                let mut x = area.x;
                for (i, win) in self.windows.iter().enumerate() {
                    let width = w + if i as u16 == n - 1 { extra } else { 0 };
                    result.push((win.id, Rect { x, y: area.y, width, height: area.height }));
                    x += width;
                }
            }
        }
        result
    }

    /// Returns a map of `WindowId -> (buffer_id, rect, is_focused)` for the UI.
    pub(crate) fn layout_for_area(&self, area: Rect) -> Vec<(WindowId, BufferId, Rect, bool)> {
        self.compute_rects(area)
            .into_iter()
            .map(|(id, rect)| {
                let win = self.windows.iter().find(|w| w.id == id).unwrap();
                let is_focused = self.windows[self.focused].id == id;
                (id, win.buffer_id, rect, is_focused)
            })
            .collect()
    }

    /// Update the buffer_id for a window (used when switching buffers in a
    /// given window without splitting).
    pub(crate) fn set_focused_buffer(&mut self, buffer_id: BufferId) {
        self.windows[self.focused].buffer_id = buffer_id;
    }

    pub(crate) fn retarget_invalid_buffers(
        &mut self,
        valid_buffers: &HashSet<BufferId>,
        fallback: BufferId,
    ) {
        for window in &mut self.windows {
            if !valid_buffers.contains(&window.buffer_id) {
                window.buffer_id = fallback;
                window.saved_viewport = Viewport::default();
            }
        }
    }

    /// Get the effective viewport for a window: the live `active_viewport` for
    /// the focused window, or the window's saved viewport for all others.
    pub(crate) fn viewport_for_window(
        &self,
        win_id: WindowId,
        active_viewport: crate::app::Viewport,
    ) -> crate::app::Viewport {
        let focused_id = self.windows[self.focused].id;
        if win_id == focused_id {
            active_viewport
        } else {
            self.windows
                .iter()
                .find(|w| w.id == win_id)
                .map(|w| w.saved_viewport)
                .unwrap_or_default()
        }
    }
}

// ---------------------------------------------------------------------------
// Tab page and tab manager
// ---------------------------------------------------------------------------

/// What kind of surface a tab hosts. Editor tabs keep the regular
/// `WindowLayout`; Diff/Merge tabs keep their layout untouched and host a
/// workspace alongside it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum TabKind {
    #[default]
    Editor,
    Diff,
    Merge,
}

/// One tab page: owns a `WindowLayout` plus the saved viewport of its active
/// window.  When this tab is the active one `App.viewport` is the live value;
/// `saved_viewport` is only up-to-date while the tab is inactive.
#[derive(Debug)]
pub(crate) struct TabPage {
    pub(crate) kind: TabKind,
    pub(crate) windows: WindowLayout,
    /// Viewport preserved when this tab is not focused.
    pub(crate) saved_viewport: Viewport,
    pub(crate) diff_workspace: Option<Box<DiffWorkspace>>,
    pub(crate) merge_workspace: Option<Box<MergeWorkspace>>,
}

impl TabKind {
    /// Maps a workspace mode to its tab kind. Editor modes map to `Editor`.
    pub(crate) fn from_mode(mode: Mode) -> Self {
        match mode {
            Mode::Diff => TabKind::Diff,
            Mode::Merge => TabKind::Merge,
            _ => TabKind::Editor,
        }
    }
}

impl TabPage {
    fn new(buffer_id: BufferId) -> Self {
        Self {
            kind: TabKind::Editor,
            windows: WindowLayout::new(buffer_id),
            saved_viewport: Viewport::default(),
            diff_workspace: None,
            merge_workspace: None,
        }
    }

    fn new_diff(buffer_id: BufferId, workspace: DiffWorkspace) -> Self {
        Self {
            kind: TabKind::from_mode(Mode::Diff),
            windows: WindowLayout::new(buffer_id),
            saved_viewport: Viewport::default(),
            diff_workspace: Some(Box::new(workspace)),
            merge_workspace: None,
        }
    }

    fn new_merge(buffer_id: BufferId, workspace: MergeWorkspace) -> Self {
        Self {
            kind: TabKind::from_mode(Mode::Merge),
            windows: WindowLayout::new(buffer_id),
            saved_viewport: Viewport::default(),
            diff_workspace: None,
            merge_workspace: Some(Box::new(workspace)),
        }
    }
}

/// Manages multiple tab pages.
#[derive(Debug)]
pub(crate) struct TabManager {
    tabs: Vec<TabPage>,
    /// Index of the currently active tab.
    focused: usize,
}

impl TabManager {
    pub(crate) fn new(buffer_id: BufferId) -> Self {
        Self { tabs: vec![TabPage::new(buffer_id)], focused: 0 }
    }

    pub(crate) fn tab_count(&self) -> usize {
        self.tabs.len()
    }

    pub(crate) fn focused_idx(&self) -> usize {
        self.focused
    }

    pub(crate) fn focused_windows(&self) -> &WindowLayout {
        &self.tabs[self.focused].windows
    }

    pub(crate) fn focused_windows_mut(&mut self) -> &mut WindowLayout {
        &mut self.tabs[self.focused].windows
    }

    /// Kind of the focused tab.
    pub(crate) fn focused_kind(&self) -> TabKind {
        self.tabs[self.focused].kind
    }

    /// Borrow the focused tab's diff workspace, if it hosts one.
    pub(crate) fn focused_diff_workspace(&self) -> Option<&DiffWorkspace> {
        self.tabs[self.focused].diff_workspace.as_deref()
    }

    /// Mutably borrow the focused tab's diff workspace, if it hosts one.
    pub(crate) fn focused_diff_workspace_mut(&mut self) -> Option<&mut DiffWorkspace> {
        self.tabs[self.focused].diff_workspace.as_deref_mut()
    }

    /// Borrow the focused tab's merge workspace, if it hosts one.
    pub(crate) fn focused_merge_workspace(&self) -> Option<&MergeWorkspace> {
        self.tabs[self.focused].merge_workspace.as_deref()
    }

    /// Mutably borrow the focused tab's merge workspace, if it hosts one.
    pub(crate) fn focused_merge_workspace_mut(&mut self) -> Option<&mut MergeWorkspace> {
        self.tabs[self.focused].merge_workspace.as_deref_mut()
    }

    /// Open a new focused Merge tab hosting `workspace`.
    pub(crate) fn new_merge_tab(
        &mut self,
        buffer_id: BufferId,
        active_viewport: Viewport,
        workspace: MergeWorkspace,
    ) -> Viewport {
        self.tabs[self.focused].saved_viewport = active_viewport;
        let page = TabPage::new_merge(buffer_id, workspace);
        self.focused += 1;
        self.tabs.insert(self.focused, page);
        Viewport::default()
    }

    /// Open a new focused Diff tab hosting `workspace`.
    pub(crate) fn new_diff_tab(
        &mut self,
        buffer_id: BufferId,
        active_viewport: Viewport,
        workspace: DiffWorkspace,
    ) -> Viewport {
        self.tabs[self.focused].saved_viewport = active_viewport;
        let page = TabPage::new_diff(buffer_id, workspace);
        self.focused += 1;
        self.tabs.insert(self.focused, page);
        Viewport::default()
    }

    /// Open a new tab showing `buffer_id`.  Saves `active_viewport` into the
    /// current tab, then focuses the new one.  Returns the new tab's viewport
    /// (always blank).
    pub(crate) fn new_tab(&mut self, buffer_id: BufferId, active_viewport: Viewport) -> Viewport {
        self.tabs[self.focused].saved_viewport = active_viewport;
        let page = TabPage::new(buffer_id);
        self.focused += 1;
        self.tabs.insert(self.focused, page);
        Viewport::default()
    }

    /// Close the focused tab.  Returns `Some(viewport)` with the viewport to
    /// restore if at least one tab remains; `None` if this is the only tab
    /// (caller should quit or refuse).
    pub(crate) fn close_tab(&mut self, active_viewport: Viewport) -> Option<Viewport> {
        if self.tabs.len() <= 1 {
            return None;
        }
        // Discard the current tab's active viewport (we're removing it).
        let _ = active_viewport;
        self.tabs.remove(self.focused);
        if self.focused >= self.tabs.len() {
            self.focused = self.tabs.len() - 1;
        }
        Some(self.tabs[self.focused].saved_viewport)
    }

    /// Move to the next tab (wrapping).  Returns the viewport to restore.
    pub(crate) fn focus_next(&mut self, active_viewport: Viewport) -> Viewport {
        if self.tabs.len() <= 1 {
            return active_viewport;
        }
        self.tabs[self.focused].saved_viewport = active_viewport;
        self.focused = (self.focused + 1) % self.tabs.len();
        self.tabs[self.focused].saved_viewport
    }

    /// Move to the previous tab (wrapping).  Returns the viewport to restore.
    pub(crate) fn focus_prev(&mut self, active_viewport: Viewport) -> Viewport {
        if self.tabs.len() <= 1 {
            return active_viewport;
        }
        self.tabs[self.focused].saved_viewport = active_viewport;
        self.focused = if self.focused == 0 { self.tabs.len() - 1 } else { self.focused - 1 };
        self.tabs[self.focused].saved_viewport
    }

    /// Iterator over all tabs for UI rendering: yields `(index, &TabPage)`.
    pub(crate) fn iter(&self) -> impl Iterator<Item = (usize, &TabPage)> {
        self.tabs.iter().enumerate()
    }

    pub(crate) fn replace_tabs(&mut self, tabs: Vec<TabPage>, focused: usize) {
        if tabs.is_empty() {
            return;
        }
        self.tabs = tabs;
        self.focused = focused.min(self.tabs.len().saturating_sub(1));
    }

    pub(crate) fn retarget_invalid_buffers(
        &mut self,
        valid_buffers: &HashSet<BufferId>,
        fallback: BufferId,
    ) {
        for tab in &mut self.tabs {
            tab.windows.retarget_invalid_buffers(valid_buffers, fallback);
        }
    }
}
