//! Range-selection overlay for the agent transcript.
//!
//! The agent transcript has no horizontal scroll (`left = 0`) and no backend
//! document; a selection is presentation state owned by
//! `crate::app::TranscriptSelection`. This module only paints it.

use ratatui::text::Line;

use crate::app::Cell;

/// Paints the display-cell range `anchor..=cursor` with the visual selection
/// colours. Covered cells only: text outside the range keeps its style, and
/// rows between the endpoints are painted to the right edge of the transcript.
pub(crate) fn apply_range_highlight(
    lines: &mut [Line<'static>],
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
        let (col_start, col_end) = if start.line == end.line {
            (usize::from(start.col).min(max_col), usize::from(end.col).min(max_col))
        } else if index == start.line {
            (usize::from(start.col).min(max_col), max_col)
        } else if index == end.line {
            (0, usize::from(end.col).min(max_col))
        } else {
            (0, max_col)
        };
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
