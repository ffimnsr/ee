//! Mouse hit-testing for diff and merge workspaces: sidebar/drawer clicks,
//! synced scroll wheel, fold-band clicks, conflict banner chips, and border
//! drag resizing.

use ratatui::layout::Position;

use super::*;
use crate::ui::diff_sidebar::{SIDEBAR_MAX_WIDTH, SIDEBAR_MIN_WIDTH, sidebar_entry_at};
use crate::ui::{diff_view, merge_view};

impl App {
    /// Routes mouse input to the focused diff/merge workspace when the pointer
    /// is inside the editor area.
    pub(super) fn handle_diff_merge_mouse(&mut self, m: MouseEvent, area: Rect) -> bool {
        let editor = crate::ui::editor_area_for(area, self);
        if editor.width == 0 || editor.height == 0 {
            return false;
        }
        let pos = Position { x: m.column, y: m.row };
        if !editor.contains(pos) {
            return false;
        }
        match self.tabs.focused_kind() {
            TabKind::Diff => self.handle_diff_mouse(m, editor),
            TabKind::Merge => self.handle_merge_mouse(m, editor),
            TabKind::Editor => false,
        }
    }

    fn handle_diff_mouse(&mut self, m: MouseEvent, editor: Rect) -> bool {
        let Some(ws) = self.tabs.focused_diff_workspace() else {
            return false;
        };
        let areas = diff_view::layout_areas(editor, ws);
        let pos = Position { x: m.column, y: m.row };
        match m.kind {
            MouseEventKind::ScrollUp => {
                self.scroll_diff_workspace(-3, areas.body);
                true
            }
            MouseEventKind::ScrollDown => {
                self.scroll_diff_workspace(3, areas.body);
                true
            }
            MouseEventKind::Down(MouseButton::Left) => {
                if let Some(sidebar) = areas.sidebar {
                    if sidebar_border_hit(sidebar, m.column) {
                        if let Some(ws) = self.tabs.focused_diff_workspace_mut() {
                            ws.sidebar_drag = true;
                        }
                        return true;
                    }
                    if sidebar.contains(pos) {
                        if let Some(index) = sidebar_entry_at(sidebar, &ws.sidebar, m.column, m.row)
                        {
                            self.select_diff_sidebar_entry(index);
                        }
                        return true;
                    }
                }
                if !areas.body.contains(pos) {
                    return false;
                }
                let offset = m.row.saturating_sub(areas.body.y);
                if offset >= 1 {
                    let row_index = ws.vscroll + (offset - 1) as usize;
                    if let Some(row) = ws.diff.rows().get(row_index).copied() {
                        let is_fold = matches!(row, ee_diff::AlignedRow::ContextFold { .. });
                        if let Some(ws) = self.tabs.focused_diff_workspace_mut() {
                            ws.cursor_row = row_index;
                            ws.visual_anchor = None;
                            if is_fold {
                                ws.toggle_fold_at_cursor();
                            }
                            let visible = areas.body.height.saturating_sub(1).max(1) as usize;
                            ws.ensure_cursor_visible(visible);
                        }
                    }
                }
                true
            }
            MouseEventKind::Drag(MouseButton::Left) => {
                let Some(ws) = self.tabs.focused_diff_workspace_mut() else {
                    return false;
                };
                if !ws.sidebar_drag {
                    return false;
                }
                let max_width = SIDEBAR_MAX_WIDTH.min((editor.width / 2).max(SIDEBAR_MIN_WIDTH));
                ws.sidebar_width =
                    m.column.saturating_sub(editor.x).clamp(SIDEBAR_MIN_WIDTH, max_width);
                true
            }
            MouseEventKind::Up(MouseButton::Left) => {
                if let Some(ws) = self.tabs.focused_diff_workspace_mut() {
                    ws.sidebar_drag = false;
                }
                true
            }
            _ => false,
        }
    }

    fn scroll_diff_workspace(&mut self, delta: isize, body: Rect) {
        let visible = body.height.saturating_sub(1).max(1) as usize;
        if let Some(ws) = self.tabs.focused_diff_workspace_mut() {
            ws.move_cursor(delta);
            ws.ensure_cursor_visible(visible);
        }
    }

    fn handle_merge_mouse(&mut self, m: MouseEvent, editor: Rect) -> bool {
        let Some(ws) = self.tabs.focused_merge_workspace() else {
            return false;
        };
        let (drawer, content) = merge_view::drawer_and_content(editor, ws);
        let pos = Position { x: m.column, y: m.row };
        match m.kind {
            MouseEventKind::ScrollUp => {
                self.scroll_merge_workspace(-3, content);
                true
            }
            MouseEventKind::ScrollDown => {
                self.scroll_merge_workspace(3, content);
                true
            }
            MouseEventKind::Down(MouseButton::Left) => {
                if let Some(drawer) = drawer {
                    if drawer_border_hit(drawer, m.column) {
                        if let Some(ws) = self.tabs.focused_merge_workspace_mut() {
                            ws.drawer_drag = true;
                        }
                        return true;
                    }
                    if drawer.contains(pos) {
                        if m.row > drawer.y {
                            let index = (m.row - drawer.y - 1) as usize;
                            if let Some(path) = ws.conflict_files.get(index).cloned()
                                && path.display().to_string() != ws.relative
                            {
                                let arg = path.to_string_lossy().into_owned();
                                self.open_merge_workspace_for(Some(&arg));
                            }
                        }
                        return true;
                    }
                }
                if let Some(resolution) = merge_view::header_chip_at(content, ws, m.column, m.row) {
                    self.resolve_merge_conflict(resolution);
                    return true;
                }
                content.contains(pos)
            }
            MouseEventKind::Drag(MouseButton::Left) => {
                let Some(ws) = self.tabs.focused_merge_workspace_mut() else {
                    return false;
                };
                if !ws.drawer_drag {
                    return false;
                }
                let max_width = merge_view::MERGE_DRAWER_MAX_WIDTH.min((editor.width / 2).max(16));
                ws.drawer_width = m.column.saturating_sub(editor.x).clamp(16, max_width);
                true
            }
            MouseEventKind::Up(MouseButton::Left) => {
                if let Some(ws) = self.tabs.focused_merge_workspace_mut() {
                    ws.drawer_drag = false;
                }
                true
            }
            _ => false,
        }
    }

    fn scroll_merge_workspace(&mut self, delta: isize, content: Rect) {
        let visible = content.height.saturating_sub(3).max(1) as usize;
        if let Some(ws) = self.tabs.focused_merge_workspace_mut() {
            ws.move_cursor(delta);
            ws.ensure_cursor_visible(visible);
        }
    }
}

fn sidebar_border_hit(sidebar: Rect, column: u16) -> bool {
    column >= sidebar.right().saturating_sub(1) && column <= sidebar.right()
}

fn drawer_border_hit(drawer: Rect, column: u16) -> bool {
    column >= drawer.right().saturating_sub(1) && column <= drawer.right()
}
