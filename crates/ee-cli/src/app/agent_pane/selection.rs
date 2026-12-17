//! Transcript selection: mouse drag ranges, hit testing, clipboard extraction,
//! and the keyboard response-navigation moves.
//!
//! `TranscriptSelection` is the single selection slot on `AgentThreadUi`:
//! keyboard navigation stores `Block`, mouse gestures store `Range`. Render and
//! copy both read this one field, so the highlight and the copied text can never
//! disagree.
//!
//! Range cells are anchored to the *rendered* transcript (visual line index and
//! display column), not to `TranscriptItem` indices: the renderer skips empty
//! messages, drops collapsed groups, and hides thoughts, so item-indexed ranges
//! would drift. Streaming only appends rows at the end, so a live range stays
//! valid while a turn runs; any view change that rewraps the transcript clears
//! it (see `clear_range_selection` call sites).

use ratatui::layout::Rect;

use super::super::*;
use crate::clipboard::ClipboardSelection;
use crate::ui::agents_pane::{
    TranscriptRowAction, TranscriptRowInfo, agent_transcript_render_for_hit, agents_pane_rows,
};

/// One display cell in the rendered transcript.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct Cell {
    /// Visual line index in the rendered transcript.
    pub(crate) line: usize,
    /// Display column within that line.
    pub(crate) col: u16,
}

impl Cell {
    /// Orders two cells top-left to bottom-right for range rendering/copying.
    pub(crate) fn ordered(a: Self, b: Self) -> (Self, Self) {
        if (a.line, a.col) <= (b.line, b.col) { (a, b) } else { (b, a) }
    }
}

/// Active transcript selection. One variant at a time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TranscriptSelection {
    /// Keyboard selection of one completed final response (Ctrl-Up/Ctrl-Down).
    Block(ResponseGroupId),
    /// Mouse drag range over the rendered transcript.
    Range { anchor: Cell, cursor: Cell },
}

impl AgentThreadUi {
    /// Keyboard-selected final response, if any.
    pub(crate) fn selected_final_response(&self) -> Option<ResponseGroupId> {
        match self.selection {
            Some(TranscriptSelection::Block(group)) => Some(group),
            _ => None,
        }
    }

    pub(crate) fn set_selected_final_response(&mut self, group: ResponseGroupId) {
        self.selection = Some(TranscriptSelection::Block(group));
    }

    /// Clears a keyboard block selection without disturbing a live mouse range.
    pub(crate) fn clear_block_selection(&mut self) {
        if matches!(self.selection, Some(TranscriptSelection::Block(_))) {
            self.selection = None;
        }
    }

    pub(crate) fn selection_range(&self) -> Option<(Cell, Cell)> {
        match self.selection {
            Some(TranscriptSelection::Range { anchor, cursor }) => Some((anchor, cursor)),
            _ => None,
        }
    }

    /// Clears a mouse range. Call on every view change that rewraps the
    /// transcript (thoughts toggle, collapse toggle, raw/detail toggle, thread
    /// switch) so stale visual-line anchors never paint or copy wrong rows.
    pub(crate) fn clear_range_selection(&mut self) {
        if matches!(self.selection, Some(TranscriptSelection::Range { .. })) {
            self.selection = None;
        }
    }
}

/// Result of resolving a terminal cell inside the transcript viewport.
struct TranscriptHit {
    cell: Cell,
    action: Option<TranscriptRowAction>,
    /// Render width used for the hit-test geometry; copy reuses it so wrapped
    /// row text and columns stay consistent with what the user dragged over.
    width: usize,
}

/// Maps a terminal cell to a rendered transcript cell plus its row action.
///
/// Geometry mirrors the renderer exactly: scroll offset, bottom-aligned
/// padding, then row -> visual line index.
fn transcript_hit(
    app: &App,
    thread: &AgentThreadUi,
    pane: Rect,
    column: u16,
    row: u16,
) -> Option<TranscriptHit> {
    let transcript_area = agents_pane_rows(app, pane)[0];
    if row < transcript_area.y || row >= transcript_area.bottom() {
        return None;
    }
    let width = usize::from(transcript_area.width.saturating_sub(1));
    let render = crate::ui::agents_pane::agent_transcript_render_for_hit(app, thread, width);
    let thinking_visible = thread.state == crate::app::ThreadUiState::Running;
    let total_lines = render.line_count() + usize::from(thinking_visible);
    let visible_height = usize::from(transcript_area.height);
    let max_scroll = total_lines.saturating_sub(visible_height);
    let top = if thread.stick_to_bottom { max_scroll } else { thread.scroll.min(max_scroll) };
    let padding = visible_height.saturating_sub(total_lines.saturating_sub(top));
    let content_row = usize::from(row - transcript_area.y);
    if content_row < padding {
        return None;
    }
    let line_index = content_row - padding + top;
    if line_index >= total_lines {
        return None;
    }
    let col = usize::from(column.saturating_sub(transcript_area.x)).min(width.saturating_sub(1));
    let col = match render.row_info_at(line_index).unwrap_or(TranscriptRowInfo::Chrome) {
        TranscriptRowInfo::Body { body_start, .. } => {
            // Only message text is selectable: clamp chrome columns
            // (timestamp/nick/indent) to the body range.
            let line_width = render.line_width(line_index).unwrap_or_default();
            let body_end = line_width.saturating_sub(1).min(width.saturating_sub(1));
            let body_start = body_start.min(body_end);
            col.clamp(body_start, body_end)
        }
        TranscriptRowInfo::Chrome => col,
    };
    Some(TranscriptHit {
        cell: Cell { line: line_index, col: u16::try_from(col).unwrap_or(u16::MAX) },
        action: render.row_action_at(line_index),
        width,
    })
}

impl App {
    /// Mouse down inside the transcript: start (or restart) a range at the hit cell.
    pub(crate) fn agents_selection_begin(&mut self, pane: Rect, column: u16, row: u16) {
        let Some(active) = self.agents.active_thread_index() else {
            return;
        };
        let hit = {
            let thread = &self.agents.threads[active];
            transcript_hit(self, thread, pane, column, row)
        };
        let Some(hit) = hit else {
            // Down outside the rendered rows (bottom padding): treat as a
            // click on empty space and drop any stale range.
            self.agents.threads[active].clear_range_selection();
            return;
        };
        let thread = &mut self.agents.threads[active];
        thread.selection = Some(TranscriptSelection::Range { anchor: hit.cell, cursor: hit.cell });
        thread.selection_width = hit.width;
    }

    /// Mouse drag: extend the live range, scrolling one row when the pointer
    /// leaves the transcript viewport so long ranges can be dragged past edges.
    pub(crate) fn agents_selection_drag(&mut self, pane: Rect, column: u16, row: u16) {
        let Some(active) = self.agents.active_thread_index() else {
            return;
        };
        if !matches!(self.agents.threads[active].selection, Some(TranscriptSelection::Range { .. }))
        {
            return;
        }
        let transcript_area = agents_pane_rows(self, pane)[0];
        if row < transcript_area.y {
            self.agents_scroll(-1);
        } else if row >= transcript_area.bottom() {
            self.agents_scroll(1);
        }
        let row = row.clamp(transcript_area.y, transcript_area.bottom().saturating_sub(1));
        let hit = {
            let thread = &self.agents.threads[active];
            transcript_hit(self, thread, pane, column, row)
        };
        let Some(hit) = hit else {
            return;
        };
        if let Some(TranscriptSelection::Range { cursor, .. }) =
            &mut self.agents.threads[active].selection
        {
            *cursor = hit.cell;
        }
    }

    /// Mouse up: a drag keeps the range; a click (no movement) fires the row
    /// action that used to run on mouse-down, preserving click-to-collapse.
    pub(crate) fn agents_selection_finish(&mut self, pane: Rect, column: u16, row: u16) {
        let Some(active) = self.agents.active_thread_index() else {
            return;
        };
        let Some((anchor, cursor)) = self.agents.threads[active].selection_range() else {
            return;
        };
        let hit = {
            let thread = &self.agents.threads[active];
            transcript_hit(self, thread, pane, column, row)
        };
        // A release on a different cell is a drag even when no intermediate
        // Drag events arrived; extend instead of firing a click action.
        let release_moved = hit.as_ref().is_some_and(|hit| hit.cell != anchor);
        if cursor != anchor || release_moved {
            if let Some(hit) = hit
                && let Some(TranscriptSelection::Range { cursor, .. }) =
                    &mut self.agents.threads[active].selection
            {
                *cursor = hit.cell;
            }
            return;
        }
        self.agents.threads[active].selection = None;
        let Some(hit) = hit else {
            return;
        };
        let Some(action) = hit.action else {
            return;
        };
        self.fire_transcript_row_action(active, action);
    }

    fn fire_transcript_row_action(&mut self, active: usize, action: TranscriptRowAction) {
        match action {
            TranscriptRowAction::ToggleCollapse(group) => {
                self.agents.threads[active].selected_response_group = Some(group);
                self.agents.threads[active].clear_block_selection();
                self.agents_toggle_selected_response_group();
            }
            TranscriptRowAction::ToggleToolDetail { group, tool_call_id } => {
                let thread = &self.agents.threads[active];
                if thread.transcript_raw || thread.transcript_detail {
                    // Detail is always shown in these modes; nothing to toggle.
                    return;
                }
                self.agents.threads[active].selected_response_group = Some(group);
                self.agents.threads[active].clear_block_selection();
                self.agents.threads[active].toggle_tool_call_detail(group, &tool_call_id);
            }
        }
    }

    /// Copies the live mouse range (Ctrl-Y). Text is exactly what the renderer
    /// shows for the covered rows, sliced by display columns, then redacted
    /// before it reaches the system clipboard.
    pub(crate) fn agents_copy_selection(&mut self) {
        let Some(active) = self.agents.active_thread_index() else {
            self.backend.status_message = Some(String::from("no active agent session"));
            return;
        };
        let (anchor, cursor, width) = {
            let thread = &self.agents.threads[active];
            let Some((anchor, cursor)) = thread.selection_range() else {
                self.backend.status_message =
                    Some(String::from("no transcript text selected; drag over the transcript"));
                return;
            };
            (anchor, cursor, thread.selection_width.max(8))
        };
        let text = selection_text(self, &self.agents.threads[active], width, anchor, cursor);
        let Some(text) = text else {
            self.backend.status_message =
                Some(String::from("selection covers no agent message text"));
            return;
        };
        let text = ee_agent_host::redact::redact_secret_values(&text, &self.agents_secret_values());
        let line_count = text.lines().count().max(1);
        let char_count = text.chars().count();
        if self.registers.clipboard().write_text(ClipboardSelection::Clipboard, text) {
            self.backend.status_message =
                Some(format!("copied {line_count} lines, {char_count} chars"));
        } else {
            self.backend.status_message = Some(String::from("system clipboard unavailable"));
        }
    }

    /// Esc: drop a mouse range but leave keyboard block selection untouched.
    pub(crate) fn agents_clear_range_selection(&mut self) {
        if let Some(active) = self.agents.active_thread_index() {
            self.agents.threads[active].clear_range_selection();
        }
    }

    /// Selects a response group containing reasoning or tool calls.
    pub(crate) fn agents_select_response_group(&mut self, delta: isize) {
        let Some(active) = self.agents.active_thread_index() else {
            return;
        };
        let groups = self.agents.threads[active].selectable_response_group_ids();
        if groups.is_empty() {
            self.backend.status_message = Some(String::from("no response groups to select"));
            return;
        }
        let selected = {
            let thread = &mut self.agents.threads[active];
            let selected = match thread
                .selected_response_group
                .and_then(|group| groups.iter().position(|candidate| *candidate == group))
            {
                Some(index) => {
                    groups[(index as isize + delta).rem_euclid(groups.len() as isize) as usize]
                }
                None => groups[groups.len() - 1],
            };
            thread.selected_response_group = Some(selected);
            thread.clear_block_selection();
            selected
        };
        self.agents_scroll_to_response_anchor(active, selected, false);
    }

    /// Selects one completed final agent response for copy/fork navigation.
    pub(crate) fn agents_select_final_response(&mut self, delta: isize) {
        let Some(active) = self.agents.active_thread_index() else {
            return;
        };
        if !self.agents_thread_is_idle(active) {
            self.agents.threads[active].clear_block_selection();
            self.backend.status_message =
                Some(String::from("agent is active; final-response selection resumes when idle"));
            return;
        }
        let groups = self.agents.threads[active].completed_assistant_response_groups();
        if groups.is_empty() {
            self.backend.status_message =
                Some(String::from("no completed agent responses to select"));
            return;
        }
        let (selected, position, total) = {
            let thread = &mut self.agents.threads[active];
            let index = match thread
                .selected_final_response()
                .and_then(|group| groups.iter().position(|candidate| *candidate == group))
            {
                Some(index) => (index as isize + delta).rem_euclid(groups.len() as isize) as usize,
                None => groups.len() - 1,
            };
            let selected = groups[index];
            thread.set_selected_final_response(selected);
            thread.selected_response_group = None;
            (selected, index + 1, groups.len())
        };
        self.agents_scroll_to_response_anchor(active, selected, true);
        self.backend.status_message = Some(format!(
            "agent response {position}/{total} selected; /copy copies it and /fork captures it from the selected response"
        ));
    }
}

/// Extracts the text covered by `anchor..=cursor` from the rendered transcript.
///
/// Only agent message bodies contribute. Word-wrap continuations are reflowed
/// with a single space; source line breaks are preserved as newlines; hard
/// splits inside one token (long code/URL) rejoin without a separator.
fn selection_text(
    app: &App,
    thread: &AgentThreadUi,
    width: usize,
    anchor: Cell,
    cursor: Cell,
) -> Option<String> {
    let base = agent_transcript_render_for_hit(app, thread, width);
    let line_count = base.line_count();
    if line_count == 0 {
        return None;
    }
    let (start, end) = Cell::ordered(anchor, cursor);
    let last = line_count - 1;
    if start.line > last {
        return None;
    }
    let end_line = end.line.min(last);
    let tab_width = app.config.tab_width;
    let mut logical: Vec<String> = Vec::new();
    let mut current = String::new();
    let mut started = false;
    let mut last_group: Option<usize> = None;
    for index in start.line..=end_line {
        let Some(line) = base.line_at(index) else {
            continue;
        };
        let Some(TranscriptRowInfo::Body { body_start, join, group }) = base.row_info_at(index)
        else {
            continue;
        };
        let body_end = line.width().saturating_sub(1);
        if body_start > body_end {
            continue;
        }
        let raw_start = if index == start.line { usize::from(start.col) } else { body_start };
        let raw_end = if index == end.line { usize::from(end.col) } else { body_end };
        if raw_end < body_start || raw_start > body_end {
            continue;
        }
        let from = raw_start.clamp(body_start, body_end);
        let to = raw_end.clamp(body_start, body_end);
        if from > to {
            continue;
        }
        let row: String = line.spans.iter().map(|span| span.content.as_ref()).collect();
        let byte_start = crate::text::display_col_to_byte(&row, from, tab_width).min(row.len());
        let byte_end = crate::text::display_col_to_byte(&row, to.saturating_add(1), tab_width)
            .min(row.len())
            .max(byte_start);
        let piece = row[byte_start..byte_end].trim_end();
        let same_message = last_group == Some(group);
        let new_logical_line = !same_message
            || matches!(
                join,
                crate::ui::markdown::RowWrap::Newline | crate::ui::markdown::RowWrap::Paragraph
            );
        if new_logical_line {
            if started {
                logical.push(std::mem::take(&mut current).trim_end().to_string());
                if same_message && join == crate::ui::markdown::RowWrap::Paragraph {
                    logical.push(String::new());
                }
            }
        } else if join == crate::ui::markdown::RowWrap::Space && !current.is_empty() {
            // The wrapper may leave a trailing space on the previous row.
            let trimmed = current.trim_end();
            current.truncate(trimmed.len());
            if !current.is_empty() {
                current.push(' ');
            }
        }
        current.push_str(piece);
        started = true;
        last_group = Some(group);
    }
    if started {
        logical.push(current.trim_end().to_string());
    }
    if logical.is_empty() {
        return None;
    }
    Some(logical.join("\n"))
}
