//! Unified (single-column) diff renderer for narrow widths or `v` toggling.

use ee_diff::{AlignedRow, InlineSpan, InlineSpanKind};

use super::diff_common::{
    TextStyle, UNIFIED_GUTTER_WIDTH, full_width_line, line_text_from_buffer, styled_text_spans,
    syntax_spans_for,
};
use super::diff_view::{DiffWorkspace, Side, notes_suffix, row_marker};
use super::*;

pub(super) fn render_unified(
    frame: &mut ratatui::Frame<'_>,
    area: Rect,
    app: &App,
    workspace: &DiffWorkspace,
) -> Option<(u16, u16)> {
    let mut lines = Vec::with_capacity(area.height as usize);
    lines.push(full_width_line(
        vec![Span::styled(
            format!(
                " UNIFIED  {}  {}{}",
                workspace.title,
                workspace.target.label(),
                notes_suffix(&workspace.notes)
            ),
            Style::default().fg(theme::FG_TEXT).bg(theme::BG_DIFF_MOD),
        )],
        area.width as usize,
        theme::BG_DIFF_MOD,
    ));
    let data_height = area.height.saturating_sub(1) as usize;
    let content_width = (area.width as usize).saturating_sub(UNIFIED_GUTTER_WIDTH);
    let visual_rows = workspace.visual_rows();
    let mut cursor = None;
    let mut row_index = workspace.vscroll;
    while lines.len() - 1 < data_height && row_index < workspace.diff.rows().len() {
        let row = workspace.diff.rows()[row_index];
        let marker = row_marker(row_index, workspace.cursor_row, visual_rows.as_ref());
        let inline =
            if workspace.show_inline { workspace.diff.inline_diff_row(row_index) } else { None };
        match row {
            AlignedRow::ContextFold { hidden_lines, .. } => {
                lines.push(full_width_line(
                    vec![Span::styled(
                        format!("{marker}~     ⋯ {hidden_lines} unchanged lines"),
                        Style::default().fg(theme::FG_FOLD).bg(theme::BG_DIFF_FOLD),
                    )],
                    area.width as usize,
                    theme::BG_DIFF_FOLD,
                ));
            }
            AlignedRow::Pair { left_line: _, right_line, modified: false } => {
                let spans = unified_line(
                    app,
                    workspace,
                    UnifiedLineSpec {
                        side: Side::Right,
                        marker,
                        sign: ' ',
                        line_index: Some(right_line),
                        base_bg: theme::BG_APP,
                        inline_spans: None,
                        inline_kind: None,
                    },
                    content_width,
                );
                lines.push(Line::from(clip_spans(spans, area.width as usize, theme::BG_APP)));
                if app.mode == Mode::Insert
                    && workspace.right_editable
                    && let Some((x, y)) = unified_cursor_position(
                        app,
                        workspace,
                        area,
                        lines.len() as u16,
                        right_line,
                    )
                {
                    cursor = Some((x, y));
                }
            }
            AlignedRow::Pair { left_line, right_line, modified: true } => {
                let left_spans = unified_line(
                    app,
                    workspace,
                    UnifiedLineSpec {
                        side: Side::Left,
                        marker,
                        sign: '-',
                        line_index: Some(left_line),
                        base_bg: theme::BG_DIFF_DEL,
                        inline_spans: inline.as_ref().map(|diff| diff.left.as_slice()),
                        inline_kind: Some(InlineSpanKind::Removed),
                    },
                    content_width,
                );
                lines.push(Line::from(clip_spans(
                    left_spans,
                    area.width as usize,
                    theme::BG_DIFF_DEL,
                )));
                if lines.len() - 1 < data_height {
                    let right_spans = unified_line(
                        app,
                        workspace,
                        UnifiedLineSpec {
                            side: Side::Right,
                            marker,
                            sign: '+',
                            line_index: Some(right_line),
                            base_bg: theme::BG_DIFF_ADD,
                            inline_spans: inline.as_ref().map(|diff| diff.right.as_slice()),
                            inline_kind: Some(InlineSpanKind::Added),
                        },
                        content_width,
                    );
                    lines.push(Line::from(clip_spans(
                        right_spans,
                        area.width as usize,
                        theme::BG_DIFF_ADD,
                    )));
                }
                if app.mode == Mode::Insert
                    && workspace.right_editable
                    && let Some((x, y)) = unified_cursor_position(
                        app,
                        workspace,
                        area,
                        lines.len() as u16,
                        right_line,
                    )
                {
                    cursor = Some((x, y));
                }
            }
            AlignedRow::LeftOnly { left_line, .. } => {
                let spans = unified_line(
                    app,
                    workspace,
                    UnifiedLineSpec {
                        side: Side::Left,
                        marker,
                        sign: '-',
                        line_index: Some(left_line),
                        base_bg: theme::BG_DIFF_DEL,
                        inline_spans: inline.as_ref().map(|diff| diff.left.as_slice()),
                        inline_kind: Some(InlineSpanKind::Removed),
                    },
                    content_width,
                );
                lines.push(Line::from(clip_spans(spans, area.width as usize, theme::BG_DIFF_DEL)));
            }
            AlignedRow::RightOnly { right_line, .. } => {
                let spans = unified_line(
                    app,
                    workspace,
                    UnifiedLineSpec {
                        side: Side::Right,
                        marker,
                        sign: '+',
                        line_index: Some(right_line),
                        base_bg: theme::BG_DIFF_ADD,
                        inline_spans: inline.as_ref().map(|diff| diff.right.as_slice()),
                        inline_kind: Some(InlineSpanKind::Added),
                    },
                    content_width,
                );
                lines.push(Line::from(clip_spans(spans, area.width as usize, theme::BG_DIFF_ADD)));
                if app.mode == Mode::Insert
                    && workspace.right_editable
                    && let Some((x, y)) = unified_cursor_position(
                        app,
                        workspace,
                        area,
                        lines.len() as u16,
                        right_line,
                    )
                {
                    cursor = Some((x, y));
                }
            }
        }
        row_index += 1;
    }
    while lines.len() < area.height as usize {
        lines.push(Line::from(Span::styled(
            "~",
            Style::default().fg(theme::FG_TILDE).bg(theme::BG_APP),
        )));
    }
    frame.render_widget(Paragraph::new(lines).style(Style::default().bg(theme::BG_APP)), area);
    cursor
}

struct UnifiedLineSpec<'a> {
    side: Side,
    marker: char,
    sign: char,
    line_index: Option<usize>,
    base_bg: Color,
    inline_spans: Option<&'a [InlineSpan]>,
    inline_kind: Option<InlineSpanKind>,
}

fn unified_line(
    app: &App,
    workspace: &DiffWorkspace,
    spec: UnifiedLineSpec<'_>,
    content_width: usize,
) -> Vec<Span<'static>> {
    let is_cursor = spec.marker == '>';
    let number = spec.line_index.map(|index| format!("{:>4}", index + 1)).unwrap_or_default();
    let gutter_style = Style::default()
        .fg(if is_cursor { theme::FG_KEY } else { theme::FG_GUTTER_DIM })
        .bg(spec.base_bg);
    let mut spans =
        vec![Span::styled(format!("{}{} {number} │ ", spec.marker, spec.sign), gutter_style)];
    let engine_line = spec
        .line_index
        .and_then(|index| match spec.side {
            Side::Left => workspace.diff.left_lines().get(index),
            Side::Right => workspace.diff.right_lines().get(index),
        })
        .map(String::as_str);
    let buffer_id = match spec.side {
        Side::Left => workspace.left_buffer_id,
        Side::Right => workspace.right_buffer_id,
    };
    let text = spec
        .line_index
        .and_then(|index| line_text_from_buffer(app, buffer_id, index, engine_line))
        .unwrap_or("");
    let syntax = spec.line_index.and_then(|index| syntax_spans_for(app, buffer_id, index));
    let word_bg = match spec.side {
        Side::Left => theme::BG_DIFF_DEL_WORD,
        Side::Right => theme::BG_DIFF_ADD_WORD,
    };
    let inline_spans = if spec.side == Side::Right && engine_line != Some(text) {
        None
    } else {
        spec.inline_spans
    };
    spans.extend(styled_text_spans(
        text,
        syntax,
        inline_spans,
        spec.inline_kind.unwrap_or(InlineSpanKind::Equal),
        TextStyle {
            base_bg: spec.base_bg,
            word_bg,
            hscroll: workspace.hscroll,
            content_width,
            tab_width: app.config.tab_width,
        },
    ));
    spans
}

fn unified_cursor_position(
    app: &App,
    workspace: &DiffWorkspace,
    area: Rect,
    line_number_within: u16,
    right_line: usize,
) -> Option<(u16, u16)> {
    if app.backend.active().id != workspace.right_buffer_id || app.backend.cursor_line != right_line
    {
        return None;
    }
    let line = line_text_from_buffer(app, workspace.right_buffer_id, right_line, None)?;
    let display_col = byte_col_to_display_col(line, app.backend.cursor_col, app.config.tab_width);
    let content_col = display_col.saturating_sub(workspace.hscroll);
    let max_col = (area.width as usize).saturating_sub(UNIFIED_GUTTER_WIDTH).saturating_sub(1);
    let x = area.x
        + UNIFIED_GUTTER_WIDTH.min(area.width as usize) as u16
        + content_col.min(max_col) as u16;
    let y = area.y + line_number_within.saturating_sub(1);
    Some((x.min(area.right().saturating_sub(1)), y.min(area.bottom().saturating_sub(1))))
}

fn clip_spans(spans: Vec<Span<'static>>, width: usize, bg: Color) -> Vec<Span<'static>> {
    let clipped = super::clip_spans_to_width(spans, width);
    super::pad_spans_to_width(clipped, width, Style::default().bg(bg))
}
