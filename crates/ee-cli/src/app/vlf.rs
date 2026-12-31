//! `impl App` methods: vlf domain.
use super::*;

impl App {
    pub(super) fn handle_vlf_navigation(&mut self, method: &str, count: u64) -> bool {
        if !self.backend.is_vlf {
            return false;
        }

        let count = usize::try_from(count).unwrap_or(usize::MAX);
        let line_count = self.backend.line_count().max(1);
        let line = self.backend.cursor_line;
        let col = self.backend.cursor_col;
        let move_to_end = matches!(
            method,
            "move_to_end_of_document" | "move_to_end_of_document_and_modify_selection"
        );
        let target = match method {
            "move_up" | "move_up_and_modify_selection" => Some((line.saturating_sub(count), col)),
            "move_down" | "move_down_and_modify_selection" => {
                Some((line.saturating_add(count).min(line_count.saturating_sub(1)), col))
            }
            "move_left" | "move_left_and_modify_selection" => {
                let target_col = self.backend.get_line(line).map_or_else(
                    || col.saturating_sub(count),
                    |text| {
                        let cur = previous_char_boundary(text, col);
                        if count == 0 {
                            cur
                        } else {
                            text[..cur]
                                .char_indices()
                                .rev()
                                .nth(count - 1)
                                .map_or(0, |(idx, _)| idx)
                        }
                    },
                );
                Some((line, target_col))
            }
            "move_right" | "move_right_and_modify_selection" => {
                let target_col = self.backend.get_line(line).map_or(col, |text| {
                    let cur = previous_char_boundary(text, col);
                    if count == 0 {
                        cur
                    } else {
                        text[cur..]
                            .char_indices()
                            .nth(count)
                            .map_or(text.len(), |(rel, _)| cur + rel)
                    }
                });
                Some((line, target_col))
            }
            "move_word_right" | "move_word_right_and_modify_selection" => {
                self.backend.cancel_vlf_tail_jump();
                for _ in 0..count.max(1) {
                    self.vlf_move_word_start(true, false);
                }
                return true;
            }
            "move_word_left" | "move_word_left_and_modify_selection" => {
                self.backend.cancel_vlf_tail_jump();
                for _ in 0..count.max(1) {
                    self.vlf_move_word_start(false, false);
                }
                return true;
            }
            "move_to_left_end_of_line" => Some((line, 0)),
            "move_to_right_end_of_line" | "move_to_right_end_of_line_and_modify_selection" => {
                Some((line, self.backend.get_line(line).map(str::len).unwrap_or(0)))
            }
            "scroll_page_down" => Some((
                line.saturating_add((self.last_editor_height.max(1) / 2).max(1) * count)
                    .min(line_count.saturating_sub(1)),
                col,
            )),
            "scroll_page_up" => Some((
                line.saturating_sub((self.last_editor_height.max(1) / 2).max(1) * count),
                col,
            )),
            "move_to_beginning_of_document"
            | "move_to_beginning_of_document_and_modify_selection" => Some((0, 0)),
            "move_to_end_of_document" | "move_to_end_of_document_and_modify_selection" => {
                Some((line_count.saturating_sub(1), 0))
            }
            _ => None,
        };

        let Some((line, col)) = target else {
            self.backend.status_message = Some(format!("{method}: disabled in VLF"));
            return true;
        };

        if move_to_end && !self.backend.vlf_line_count_exact {
            let viewport_lines = self.last_editor_height.max(1);
            let _ = self.backend.request_vlf_tail_viewport(viewport_lines);
            self.backend.status_message = Some(String::from("VLF: jumping to file end"));
            return true;
        }

        if !move_to_end {
            self.backend.cancel_vlf_tail_jump();
        }

        self.backend.cursor_line = line.min(line_count.saturating_sub(1));
        let max_col = self.backend.get_line(self.backend.cursor_line).map(str::len).unwrap_or(0);
        self.backend.cursor_col = col.min(max_col);
        true
    }
    pub(super) fn block_active_vlf_source_control(&mut self, feature: &str) -> bool {
        let (is_vlf, buf_id) = {
            let buf = self.backend.active();
            (buf.is_vlf, buf.id)
        };
        if !is_vlf {
            return false;
        }

        self.source_control.remove(&buf_id);
        self.backend.status_message = Some(Self::source_control_disabled_message(feature));
        true
    }
    pub(super) fn block_vlf_editing(&mut self, feature: &str) -> bool {
        if !self.backend.is_vlf {
            return false;
        }

        self.backend.status_message =
            Some(format!("{feature} disabled in VLF: unsupported in sparse overlay mode"));
        true
    }
    pub(super) fn handle_vlf_direct_edit_action(&mut self, method: &str, count: usize) -> bool {
        if !self.backend.active().is_vlf {
            return false;
        }

        match method {
            "insert_newline" => {
                let text = "\n".repeat(count.max(1));
                let _ = self.send_vlf_replace_range_at_cursor(&text);
                true
            }
            "delete_forward" => self.try_vlf_delete_forward(count.max(1)),
            "delete_backward" => self.try_vlf_delete_backward(count.max(1)),
            _ => false,
        }
    }
    pub(super) fn try_vlf_insert_text(&mut self, text: &str) -> bool {
        if !self.backend.active().is_vlf {
            return false;
        }
        let _ = self.send_vlf_replace_range_at_cursor(text);
        true
    }
    pub(super) fn apply_vlf_replace_range(
        &mut self,
        start_line: usize,
        start_col: usize,
        end_line: usize,
        end_col: usize,
        text: &str,
    ) -> io::Result<()> {
        self.backend.vlf_replace_range(start_line, start_col, end_line, end_col, text)?;
        let _ = self
            .backend
            .apply_local_vlf_replace_range(start_line, start_col, end_line, end_col, text);
        Ok(())
    }
    pub(super) fn send_vlf_replace_range_at_cursor(&mut self, text: &str) -> io::Result<()> {
        let line = self.backend.cursor_line;
        let col = self.backend.cursor_col;
        self.apply_vlf_replace_range(line, col, line, col, text)?;
        self.advance_vlf_cursor_after_insert(text);
        self.refresh_vlf_viewport();
        Ok(())
    }
    pub(super) fn try_vlf_delete_backward(&mut self, count: usize) -> bool {
        if !self.backend.active().is_vlf {
            return false;
        }
        let end_line = self.backend.cursor_line;
        let end_col = self.backend.cursor_col;
        let mut start_line = end_line;
        let mut start_col = end_col;
        for _ in 0..count {
            if start_col > 0 {
                let Some(line_text) = self.backend.get_line(start_line) else { break };
                start_col = previous_char_boundary(line_text, start_col.saturating_sub(1));
            } else if start_line > 0 {
                let prev_line = start_line - 1;
                let Some(prev_text) = self.backend.get_line(prev_line) else { break };
                start_line = prev_line;
                start_col = prev_text.len();
            } else {
                break;
            }
        }
        if (start_line, start_col) != (end_line, end_col) {
            let _ = self.apply_vlf_replace_range(start_line, start_col, end_line, end_col, "");
            self.backend.cursor_line = start_line;
            self.backend.cursor_col = start_col;
            self.backend.clamp_cursor();
            self.refresh_vlf_viewport();
        }
        true
    }
    pub(super) fn try_vlf_delete_forward(&mut self, count: usize) -> bool {
        if !self.backend.active().is_vlf {
            return false;
        }
        let start_line = self.backend.cursor_line;
        let start_col = self.backend.cursor_col;
        let mut end_line = start_line;
        let mut end_col = start_col;
        let total_lines = self.backend.line_count();
        for _ in 0..count {
            let Some(line_text) = self.backend.get_line(end_line) else { break };
            if end_col < line_text.len() {
                let cur = previous_char_boundary(line_text, end_col);
                end_col = line_text[cur..].chars().next().map_or(cur, |ch| cur + ch.len_utf8());
            } else if end_line + 1 < total_lines && self.backend.get_line(end_line + 1).is_some() {
                end_line += 1;
                end_col = 0;
            } else {
                break;
            }
        }
        if (start_line, start_col) != (end_line, end_col) {
            let _ = self.apply_vlf_replace_range(start_line, start_col, end_line, end_col, "");
            self.refresh_vlf_viewport();
        }
        true
    }
    pub(super) fn advance_vlf_cursor_after_insert(&mut self, text: &str) {
        let mut line = self.backend.cursor_line;
        let mut col = self.backend.cursor_col;
        let parts: Vec<&str> = text.split('\n').collect();
        if parts.len() == 1 {
            col = col.saturating_add(text.len());
        } else {
            line = line.saturating_add(parts.len().saturating_sub(1));
            col = parts.last().map_or(0, |part| part.len());
        }
        self.backend.cursor_line = line;
        self.backend.cursor_col = col;
        self.backend.clamp_cursor();
    }
    pub(super) fn refresh_vlf_viewport(&mut self) {
        if !self.backend.active().is_vlf {
            return;
        }
        let top = self.viewport.top_line;
        let height = self.last_editor_height.max(1);
        let _ = self.backend.force_vlf_viewport_refresh(top, top.saturating_add(height));
    }
    pub(super) fn move_vlf_cursor_right(&mut self) {
        let line = self.backend.cursor_line;
        let col = self.backend.cursor_col;
        if let Some(text) = self.backend.get_line(line)
            && col < text.len()
        {
            let next = text[col..].chars().next().map(|ch| col + ch.len_utf8()).unwrap_or(col);
            self.backend.cursor_line = line;
            self.backend.cursor_col = next;
            self.backend.clamp_cursor();
        }
    }
    pub(super) fn move_vlf_cursor_to_line_end(&mut self) {
        let line = self.backend.cursor_line;
        let col = self.backend.get_line(line).map_or(self.backend.cursor_col, str::len);
        self.backend.cursor_line = line;
        self.backend.cursor_col = col;
        self.backend.clamp_cursor();
    }
    pub(super) fn vlf_jump_to_char(
        &mut self,
        target: char,
        forward: bool,
        inclusive: bool,
    ) -> bool {
        self.backend.cancel_vlf_tail_jump();
        let line = self.backend.cursor_line;
        let Some(text) = self.backend.get_line(line) else {
            return false;
        };
        let col = previous_char_boundary(text, self.backend.cursor_col);
        let found = if forward {
            crate::text::find_char_forward(text, col, target)
                .map(|pos| if inclusive { pos } else { crate::text::prev_char_start(text, pos) })
        } else {
            crate::text::find_char_backward(text, col, target)
                .map(|pos| if inclusive { pos } else { crate::text::next_char_start(text, pos) })
        };
        if let Some(new_col) = found {
            self.backend.cursor_col = new_col;
            self.backend.clamp_cursor();
            true
        } else {
            false
        }
    }
    pub(super) fn vlf_move_word_start(&mut self, forward: bool, long_word: bool) {
        self.backend.cancel_vlf_tail_jump();
        let line = self.backend.cursor_line;
        let col = self.backend.cursor_col;
        if forward {
            if let Some(text) = self.backend.get_line(line)
                && let Some(next_col) = crate::text::next_word_start(text, col, long_word)
            {
                self.backend.cursor_col = next_col;
                self.backend.clamp_cursor();
                return;
            }
            let next_line = line + 1;
            if next_line < self.backend.line_count()
                && let Some(next_text) = self.backend.get_line(next_line)
            {
                let first_non_ws = next_text
                    .char_indices()
                    .find_map(|(idx, ch)| (!ch.is_whitespace()).then_some(idx))
                    .unwrap_or(0);
                self.backend.cursor_line = next_line;
                self.backend.cursor_col = first_non_ws;
                self.backend.clamp_cursor();
            }
        } else {
            if let Some(text) = self.backend.get_line(line)
                && let Some(prev_col) = crate::text::prev_word_start(text, col, long_word)
            {
                self.backend.cursor_col = prev_col;
                self.backend.clamp_cursor();
                return;
            }
            if line > 0
                && let Some(prev_text) = self.backend.get_line(line - 1)
            {
                let target_col =
                    crate::text::prev_word_start(prev_text, prev_text.len(), long_word)
                        .unwrap_or(0);
                self.backend.cursor_line = line - 1;
                self.backend.cursor_col = target_col;
                self.backend.clamp_cursor();
            }
        }
    }
    pub(super) fn vlf_move_word_end(&mut self, long_word: bool) {
        self.backend.cancel_vlf_tail_jump();
        let line = self.backend.cursor_line;
        let col = self.backend.cursor_col;
        if let Some(text) = self.backend.get_line(line) {
            let start = crate::text::next_char_start(text, previous_char_boundary(text, col));
            if let Some(end_col) = crate::text::next_word_end(text, start, long_word) {
                self.backend.cursor_col = end_col;
                self.backend.clamp_cursor();
                return;
            }
        }
        let next_line = line + 1;
        if next_line < self.backend.line_count()
            && let Some(next_text) = self.backend.get_line(next_line)
        {
            let target_col = crate::text::next_word_end(next_text, 0, long_word).unwrap_or(0);
            self.backend.cursor_line = next_line;
            self.backend.cursor_col = target_col;
            self.backend.clamp_cursor();
        }
    }
    pub(super) fn vlf_move_word_end_backward(&mut self, long_word: bool) {
        self.backend.cancel_vlf_tail_jump();
        let line = self.backend.cursor_line;
        let col = self.backend.cursor_col;
        if let Some(text) = self.backend.get_line(line) {
            let cur = previous_char_boundary(text, col);
            let mut idx = cur;
            // Step left off the current word if inside one, then find the end
            // of the preceding word.
            if idx > 0 {
                let is_word = |ch: char| {
                    if long_word { !ch.is_whitespace() } else { ch.is_alphanumeric() || ch == '_' }
                };
                if text[idx..].chars().next().is_some_and(is_word) {
                    while idx > 0 {
                        let prev = crate::text::prev_char_start(text, idx);
                        if text[prev..].chars().next().is_some_and(is_word) {
                            idx = prev;
                        } else {
                            break;
                        }
                    }
                }
                while idx > 0 {
                    let prev = crate::text::prev_char_start(text, idx);
                    if text[prev..].chars().next().is_some_and(is_word) {
                        self.backend.cursor_col = prev;
                        self.backend.clamp_cursor();
                        return;
                    }
                    idx = prev;
                }
            }
        }
        if line > 0
            && let Some(prev_text) = self.backend.get_line(line - 1)
        {
            let is_word = |ch: char| {
                if long_word { !ch.is_whitespace() } else { ch.is_alphanumeric() || ch == '_' }
            };
            let target_col = prev_text
                .char_indices()
                .rev()
                .find_map(|(idx, ch)| is_word(ch).then_some(idx))
                .unwrap_or(0);
            self.backend.cursor_line = line - 1;
            self.backend.cursor_col = target_col;
            self.backend.clamp_cursor();
        }
    }
}
