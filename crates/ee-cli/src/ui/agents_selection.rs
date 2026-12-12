//! Range-selection overlay for the agent transcript.
//!
//! Only agent message bodies (Assistant/Thought rows) are selectable. Layout
//! chrome — timestamps, nick columns, continuation indents, group headers,
//! tool rows, system notices — never paints and never copies. The agent
//! transcript has no horizontal scroll (`left = 0`) and no backend document;
//! a selection is presentation state owned by `crate::app::TranscriptSelection`.

use ratatui::text::Line;

use super::agents_pane::TranscriptRowInfo;
use crate::app::Cell;

/// Paints the body-cell range `anchor..=cursor` with the visual selection
/// colours. Rows without body metadata are skipped entirely.
pub(crate) fn apply_range_highlight(
    lines: &mut [Line<'static>],
    row_info: &[TranscriptRowInfo],
    anchor: Cell,
    cursor: Cell,
    width: usize,
    tab_width: usize,
) {
    if lines.is_empty() || width == 0 {
        return;
    }
    let (start, end) = Cell::ordered(anchor, cursor);
    let last = lines.len() - 1;
    let end_line = end.line.min(last);
    if start.line > end_line {
        return;
    }
    let max_col = width - 1;
    for (index, line) in lines.iter_mut().enumerate().take(end_line + 1).skip(start.line) {
        let Some(TranscriptRowInfo::Body { body_start, .. }) = row_info.get(index) else {
            continue;
        };
        let body_end = line.width().saturating_sub(1).min(max_col);
        let body_start = (*body_start).min(body_end);
        let raw_start = if index == start.line { usize::from(start.col) } else { body_start };
        let raw_end = if index == end.line { usize::from(end.col) } else { body_end };
        if raw_end < body_start || raw_start > body_end {
            continue;
        }
        let col_start = raw_start.clamp(body_start, body_end);
        let col_end = raw_end.clamp(body_start, body_end);
        if col_start > col_end {
            continue;
        }
        let spans = std::mem::take(&mut line.spans);
        line.spans = super::spans::apply_visual_highlight(
            spans,
            Some(col_start),
            Some(col_end),
            0,
            tab_width,
        );
    }
}
