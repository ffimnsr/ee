//! `impl App` methods: mouse input domain.
use super::*;

impl App {
    pub(super) fn handle_mouse_event(&mut self, m: MouseEvent) {
        let Ok((width, height)) = crossterm::terminal::size() else {
            return;
        };
        self.handle_mouse_event_in_area(m, Rect { x: 0, y: 0, width, height });
    }
    pub(crate) fn handle_mouse_event_in_area(&mut self, m: MouseEvent, area: Rect) {
        let over_lsp_badge = matches!(m.kind, MouseEventKind::Moved)
            && crate::ui::lsp_status_badge_hit(area, self, m.column, m.row);
        self.lsp_status_hovered = over_lsp_badge;
        #[cfg(feature = "agents")]
        if let Some(pane) = crate::ui::agents_pane_rect_for(area, self) {
            let pos = ratatui::layout::Position { x: m.column, y: m.row };
            if self.agents.terminal_attach.is_open() {
                match m.kind {
                    MouseEventKind::ScrollUp => {
                        let _ = self.handle_terminal_attach_wheel(-1);
                    }
                    MouseEventKind::ScrollDown => {
                        let _ = self.handle_terminal_attach_wheel(1);
                    }
                    _ => {}
                }
                return;
            }
            if self.agents.turn_changes.modal_open() {
                match m.kind {
                    MouseEventKind::ScrollUp => {
                        self.handle_turn_changes_wheel(-1);
                    }
                    MouseEventKind::ScrollDown => {
                        self.handle_turn_changes_wheel(1);
                    }
                    _ => {}
                }
                return;
            }
            let rows = crate::ui::agents_pane::agents_pane_rows(self, pane);
            let over_footer = rows[1].contains(pos) || rows[2].contains(pos);
            if pane.contains(pos) {
                match m.kind {
                    MouseEventKind::Moved => {
                        self.agents.status_bar_hovered = over_footer;
                    }
                    MouseEventKind::ScrollUp => {
                        self.agents.status_bar_hovered = false;
                        self.agents_scroll(-1);
                    }
                    MouseEventKind::ScrollDown => {
                        self.agents.status_bar_hovered = false;
                        self.agents_scroll(1);
                    }
                    MouseEventKind::Down(MouseButton::Left) => {
                        if !over_footer {
                            self.agents.status_bar_hovered = false;
                        }
                        self.agents_selection_begin(pane, m.column, m.row);
                    }
                    MouseEventKind::Drag(MouseButton::Left) => {
                        self.agents.status_bar_hovered = false;
                        self.agents_selection_drag(pane, m.column, m.row);
                    }
                    MouseEventKind::Up(MouseButton::Left) => {
                        self.agents_selection_finish(pane, m.column, m.row);
                    }
                    _ => {}
                }
                return;
            }
            if matches!(m.kind, MouseEventKind::Moved | MouseEventKind::Down(_)) {
                self.agents.status_bar_hovered = false;
            }
        }
        if self.handle_diff_merge_mouse(m, area) {
            return;
        }
        match m.kind {
            MouseEventKind::ScrollUp => {
                if self.backend.is_vlf {
                    self.handle_vlf_navigation("move_up", 3);
                } else {
                    let _ = self.backend.send_edit("scroll_up", json!([]));
                }
            }
            MouseEventKind::ScrollDown => {
                if self.backend.is_vlf {
                    self.handle_vlf_navigation("move_down", 3);
                } else {
                    let _ = self.backend.send_edit("scroll_down", json!([]));
                }
            }
            MouseEventKind::Down(MouseButton::Left) => {
                let Some((row, col)) = crate::ui::hit_test_buffer_cell(area, self, m.column, m.row)
                else {
                    return;
                };
                let line_count = self.backend.line_count();
                if row < line_count {
                    let byte_col = if self.backend.get_line(row).is_some() {
                        self.backend.active().display_col_to_byte(row, col, self.config.tab_width)
                    } else {
                        0
                    };
                    let _ = self.backend.send_edit(
                        "gesture",
                        json!({
                            "line": row as u64,
                            "col": byte_col as u64,
                            "ty": {
                                "select": {
                                    "granularity": "point",
                                    "multi": false
                                }
                            }
                        }),
                    );
                    // Exit any special mode on click.
                    if !matches!(self.mode, Mode::Normal | Mode::Insert) {
                        self.enter_normal_mode();
                    }
                }
            }
            MouseEventKind::Drag(MouseButton::Left) => {
                let Some((row, col)) = crate::ui::hit_test_buffer_cell(area, self, m.column, m.row)
                else {
                    return;
                };
                let line_count = self.backend.line_count();
                if row < line_count {
                    let byte_col = if self.backend.get_line(row).is_some() {
                        self.backend.active().display_col_to_byte(row, col, self.config.tab_width)
                    } else {
                        0
                    };
                    let _ = self.backend.send_edit(
                        "gesture",
                        json!({
                            "line": row as u64,
                            "col": byte_col as u64,
                            "ty": "drag"
                        }),
                    );
                }
            }
            _ => {}
        }
    }
}
