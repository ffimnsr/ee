//! Shared span, cursor, and syntax helpers for the diff and merge panes.

use ee_diff::{InlineSpan, InlineSpanKind};

use super::*;
use crate::buffer::BufferId;
use crate::highlight::Highlighter;

pub(super) const SIDE_GUTTER_WIDTH: usize = 8;
pub(super) const UNIFIED_GUTTER_WIDTH: usize = 10;

#[derive(Clone, Copy)]
pub(super) struct TextStyle {
    pub(super) base_bg: Color,
    pub(super) word_bg: Color,
    pub(super) hscroll: usize,
    pub(super) content_width: usize,
    pub(super) tab_width: usize,
}

pub(super) fn styled_text_spans(
    line: &str,
    syntax_spans: Option<&[crate::backend::CoreSyntaxSpan]>,
    inline_spans: Option<&[InlineSpan]>,
    inline_kind: InlineSpanKind,
    style_spec: TextStyle,
) -> Vec<Span<'static>> {
    let TextStyle { base_bg, word_bg, hscroll, content_width, tab_width } = style_spec;
    if content_width == 0 {
        return Vec::new();
    }
    let byte_start = display_col_to_byte(line, hscroll, tab_width).min(line.len());
    let byte_end =
        display_col_to_byte(line, hscroll.saturating_add(content_width), tab_width).min(line.len());
    let syntax = syntax_spans.unwrap_or(&[]);
    let basic_spans = Highlighter::scope_spans_in_range(line, syntax, byte_start, byte_end);
    let mut cursor = byte_start;
    let mut out: Vec<Span<'static>> = Vec::new();
    for span in basic_spans {
        let start = cursor.min(line.len());
        let end = (cursor + span.content.len()).min(line.len());
        cursor = end;
        if start >= end {
            continue;
        }
        let fg = span.style.fg;
        if let Some(inline_spans) = inline_spans {
            let mut points = vec![start, end];
            for inline in inline_spans.iter().filter(|inline| inline.kind == inline_kind) {
                if inline.end <= start || inline.start >= end {
                    continue;
                }
                for boundary in [inline.start.clamp(start, end), inline.end.clamp(start, end)] {
                    if line.is_char_boundary(boundary) {
                        points.push(boundary);
                    }
                }
            }
            points.sort_unstable();
            points.dedup();
            for pair in points.windows(2) {
                let seg_start = pair[0];
                let seg_end = pair[1];
                if seg_start >= seg_end {
                    continue;
                }
                let changed = inline_spans.iter().any(|inline| {
                    inline.kind == inline_kind
                        && seg_start >= inline.start
                        && seg_start < inline.end
                });
                let bg = if changed { word_bg } else { base_bg };
                let mut style = Style::default().bg(bg);
                if let Some(fg) = fg {
                    style = style.fg(fg);
                }
                out.push(Span::styled(line[seg_start..seg_end].to_owned(), style));
            }
        } else {
            let mut style = Style::default().bg(base_bg);
            if let Some(fg) = fg {
                style = style.fg(fg);
            }
            out.push(Span::styled(line[start..end].to_owned(), style));
        }
    }
    if out.is_empty() && byte_start < byte_end {
        out.push(Span::styled(line[byte_start..byte_end].to_owned(), Style::default().bg(base_bg)));
    }
    let spans = super::expand_tabs_in_spans(out, tab_width, hscroll);
    let spans = super::sanitize_control_chars(spans);
    let spans = super::clip_spans_to_width(spans, content_width);
    super::pad_spans_to_width(spans, content_width, Style::default().bg(base_bg))
}

pub(super) fn syntax_spans_for(
    app: &App,
    buffer_id: BufferId,
    line_index: usize,
) -> Option<&[crate::backend::CoreSyntaxSpan]> {
    let buf = app.backend.all_bufs().iter().find(|buf| buf.id == buffer_id)?;
    match buf.line_slot(line_index)? {
        LineSlot::Known(cached) if !cached.syntax_spans.is_empty() => {
            Some(cached.syntax_spans.as_slice())
        }
        _ => None,
    }
}

/// Prefers the live backend line for `buffer_id`, falling back to engine lines.
pub(super) fn line_text_from_buffer<'a>(
    app: &'a App,
    buffer_id: BufferId,
    line_index: usize,
    fallback: Option<&'a str>,
) -> Option<&'a str> {
    if let Some(buf) = app.backend.all_bufs().iter().find(|buf| buf.id == buffer_id)
        && let Some(LineSlot::Known(line)) = buf.line_slot(line_index)
    {
        return Some(line.text.as_str());
    }
    fallback
}

pub(super) fn full_width_line(spans: Vec<Span<'static>>, width: usize, bg: Color) -> Line<'static> {
    let clipped = super::clip_spans_to_width(spans, width);
    let spans = super::pad_spans_to_width(clipped, width, Style::default().bg(bg));
    Line::from(spans)
}

pub(super) fn clip_and_pad(
    spans: Vec<Span<'static>>,
    width: usize,
    bg: Color,
) -> Vec<Span<'static>> {
    let clipped = super::clip_spans_to_width(spans, width);
    super::pad_spans_to_width(clipped, width, Style::default().bg(bg))
}

/// Display column offset of the cursor inside the right pane for `row`.
pub(super) fn right_cursor_col(
    app: &App,
    right_buffer_id: BufferId,
    right_line: usize,
    hscroll: usize,
) -> Option<usize> {
    if app.backend.active().id != right_buffer_id {
        return None;
    }
    if right_line != app.backend.cursor_line {
        return None;
    }
    let line = line_text_from_buffer(app, right_buffer_id, right_line, None)?;
    let display_col = byte_col_to_display_col(line, app.backend.cursor_col, app.config.tab_width);
    Some(display_col.saturating_sub(hscroll))
}
