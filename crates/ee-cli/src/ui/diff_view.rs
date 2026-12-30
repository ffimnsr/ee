//! Interactive two-way diff workspace state and rendering.
//!
//! The workspace is hosted by a `TabKind::Diff` tab. Left/right panes render
//! from real `xi-core-lib` view buffers; left is read-only by frontend policy,
//! right stays live and editable through the normal editor pipeline.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use ee_diff::{
    AlignedDiff, AlignedRow, DiffOptions, InlineDiff, InlineSpan, InlineSpanKind, WhitespaceMode,
};

use crate::buffer::BufferId;
use crate::highlight::Highlighter;

use super::*;

pub(crate) const DIFF_SIDE_BY_SIDE_MIN_WIDTH: u16 = 110;
/// Idle time after the last right-pane edit before re-aligning.
pub(crate) const DIFF_RE_DIFF_DEBOUNCE: Duration = Duration::from_millis(80);
const SIDE_GUTTER_WIDTH: usize = 8;
const UNIFIED_GUTTER_WIDTH: usize = 10;

/// Live two-way diff state hosted inside a `TabKind::Diff` tab.
#[derive(Debug)]
pub(crate) struct DiffWorkspace {
    pub(crate) title: String,
    pub(crate) left_buffer_id: BufferId,
    pub(crate) right_buffer_id: BufferId,
    /// Temporary directory holding the reference file for the left xi view.
    reference_dir: Option<PathBuf>,
    pub(crate) diff: AlignedDiff,
    pub(crate) options: DiffOptions,
    pub(crate) cursor_row: usize,
    pub(crate) vscroll: usize,
    pub(crate) hscroll: usize,
    pub(crate) side_by_side: bool,
    pub(crate) show_inline: bool,
    pub(crate) search_query: Option<String>,
    pub(crate) right_fingerprint: u64,
    pub(crate) dirty_since: Option<Instant>,
    pub(crate) pending_key: Option<char>,
}

impl Drop for DiffWorkspace {
    fn drop(&mut self) {
        if let Some(dir) = &self.reference_dir {
            let _ = std::fs::remove_dir_all(dir);
        }
    }
}

impl DiffWorkspace {
    pub(crate) fn new(
        title: String,
        left_buffer_id: BufferId,
        right_buffer_id: BufferId,
        reference_dir: Option<PathBuf>,
        diff: AlignedDiff,
        right_lines: &[String],
    ) -> Self {
        let options = diff.options();
        Self {
            title,
            left_buffer_id,
            right_buffer_id,
            reference_dir,
            diff,
            options,
            cursor_row: 0,
            vscroll: 0,
            hscroll: 0,
            side_by_side: true,
            show_inline: true,
            search_query: None,
            right_fingerprint: crate::git::buffer_fingerprint(None, right_lines),
            dirty_since: None,
            pending_key: None,
        }
    }

    /// Re-aligns the workspace against updated right-side lines.
    pub(crate) fn rebuild_with_right(&mut self, right_lines: &[String]) {
        let left_lines = self.diff.left_lines().to_vec();
        self.diff = AlignedDiff::new(&left_lines, right_lines, self.options);
        self.right_fingerprint = crate::git::buffer_fingerprint(None, right_lines);
        let row_count = self.diff.rows().len();
        self.cursor_row = self.cursor_row.min(row_count.saturating_sub(1));
        self.vscroll = self.vscroll.min(row_count.saturating_sub(1));
    }

    /// Whether the side-by-side renderer should be used at `width`.
    pub(crate) fn uses_side_by_side(&self, width: u16) -> bool {
        self.side_by_side && width >= DIFF_SIDE_BY_SIDE_MIN_WIDTH
    }

    pub(crate) fn move_cursor(&mut self, delta: isize) {
        let row_count = self.diff.rows().len();
        if row_count == 0 {
            self.cursor_row = 0;
            return;
        }
        self.cursor_row = self.cursor_row.saturating_add_signed(delta).min(row_count - 1);
    }

    pub(crate) fn ensure_cursor_visible(&mut self, visible_rows: usize) {
        let visible = visible_rows.max(1);
        if self.cursor_row < self.vscroll {
            self.vscroll = self.cursor_row;
        } else if self.cursor_row >= self.vscroll.saturating_add(visible) {
            self.vscroll = self.cursor_row + 1 - visible;
        }
        let max_top = self.diff.rows().len().saturating_sub(visible);
        self.vscroll = self.vscroll.min(max_top);
    }

    pub(crate) fn goto_hunk(&mut self, forward: bool) -> bool {
        let target = if forward {
            self.diff.next_hunk_row(self.cursor_row)
        } else {
            self.diff.prev_hunk_row(self.cursor_row)
        };
        let Some(target) = target else { return false };
        self.cursor_row = target;
        self.pending_key = None;
        true
    }

    pub(crate) fn toggle_fold_at_cursor(&mut self) -> bool {
        self.pending_key = None;
        if !self.diff.toggle_fold(self.cursor_row) {
            return false;
        }
        let row_count = self.diff.rows().len();
        self.cursor_row = self.cursor_row.min(row_count.saturating_sub(1));
        true
    }

    pub(crate) fn expand_all_folds(&mut self) -> bool {
        self.pending_key = None;
        let changed = self.diff.expand_all_folds();
        self.cursor_row = self.cursor_row.min(self.diff.rows().len().saturating_sub(1));
        changed
    }

    pub(crate) fn collapse_all_folds(&mut self) -> bool {
        self.pending_key = None;
        let changed = self.diff.collapse_all_folds();
        self.cursor_row = self.cursor_row.min(self.diff.rows().len().saturating_sub(1));
        self.vscroll = self.vscroll.min(self.cursor_row);
        changed
    }

    pub(crate) fn cycle_whitespace(&mut self) -> WhitespaceMode {
        self.pending_key = None;
        self.options.whitespace = match self.options.whitespace {
            WhitespaceMode::Exact => WhitespaceMode::IgnoreChanges,
            WhitespaceMode::IgnoreChanges => WhitespaceMode::IgnoreAll,
            WhitespaceMode::IgnoreAll => WhitespaceMode::Exact,
        };
        self.options.whitespace
    }

    /// Right-side logical line for the selected aligned row, when present.
    pub(crate) fn selected_right_line(&self) -> Option<usize> {
        let row = *self.diff.rows().get(self.cursor_row)?;
        match row {
            AlignedRow::Pair { right_line, .. } => Some(right_line),
            AlignedRow::RightOnly { right_line, .. } => Some(right_line),
            AlignedRow::LeftOnly { right_line, .. } => Some(right_line),
            AlignedRow::ContextFold { right_start, .. } => Some(right_start),
        }
    }

    /// Finds the next row containing `query` after `cursor_row`, wrapping.
    pub(crate) fn search_next(&mut self, query: &str) -> Option<usize> {
        let query = query.trim();
        if query.is_empty() {
            self.search_query = None;
            return None;
        }
        let query_lower = query.to_lowercase();
        self.search_query = Some(query.to_owned());
        let rows = self.diff.rows();
        if rows.is_empty() {
            return None;
        }
        let start = (self.cursor_row + 1) % rows.len();
        for offset in 0..rows.len() {
            let index = (start + offset) % rows.len();
            if self.row_matches(index, &query_lower) {
                self.cursor_row = index;
                return Some(index);
            }
        }
        None
    }

    fn row_matches(&self, row_index: usize, query_lower: &str) -> bool {
        let Some(row) = self.diff.rows().get(row_index) else {
            return false;
        };
        match *row {
            AlignedRow::Pair { left_line, right_line, .. } => {
                self.line_contains(self.diff.left_lines().get(left_line), query_lower)
                    || self.line_contains(self.diff.right_lines().get(right_line), query_lower)
            }
            AlignedRow::LeftOnly { left_line, .. } => {
                self.line_contains(self.diff.left_lines().get(left_line), query_lower)
            }
            AlignedRow::RightOnly { right_line, .. } => {
                self.line_contains(self.diff.right_lines().get(right_line), query_lower)
            }
            AlignedRow::ContextFold { hidden_lines, .. } => {
                format!("{hidden_lines} unchanged lines").contains(query_lower)
            }
        }
    }

    fn line_contains(&self, line: Option<&String>, query_lower: &str) -> bool {
        line.is_some_and(|line| line.to_lowercase().contains(query_lower))
    }
}

/// Render the diff workspace into `area`, returning the cursor position when
/// the right buffer is in Insert mode.
pub(crate) fn render(
    frame: &mut ratatui::Frame<'_>,
    area: Rect,
    app: &App,
    workspace: &DiffWorkspace,
) -> Option<(u16, u16)> {
    if area.width == 0 || area.height == 0 {
        return None;
    }
    frame.render_widget(Block::default().style(Style::default().bg(theme::BG_APP)), area);
    if workspace.uses_side_by_side(area.width) {
        render_side_by_side(frame, area, app, workspace)
    } else {
        render_unified(frame, area, app, workspace)
    }
}

fn render_side_by_side(
    frame: &mut ratatui::Frame<'_>,
    area: Rect,
    app: &App,
    workspace: &DiffWorkspace,
) -> Option<(u16, u16)> {
    let left_width = area.width.saturating_sub(1) / 2;
    let right_width = area.width.saturating_sub(left_width + 1);
    let left_width_usize = left_width as usize;
    let right_width_usize = right_width as usize;
    let mut lines = Vec::with_capacity(area.height as usize);
    lines.push(side_by_side_header(left_width_usize, right_width_usize, &workspace.title));

    let mut cursor = None;
    let data_height = area.height.saturating_sub(1) as usize;
    for offset in 0..data_height {
        let row_index = workspace.vscroll + offset;
        let Some(row) = workspace.diff.rows().get(row_index).copied() else {
            lines.push(full_width_line(
                vec![Span::styled("~", Style::default().fg(theme::FG_TILDE).bg(theme::BG_APP))],
                area.width as usize,
                theme::BG_APP,
            ));
            continue;
        };
        let is_cursor = row_index == workspace.cursor_row;
        let inline =
            if workspace.show_inline { workspace.diff.inline_diff_row(row_index) } else { None };
        let left_cell = side_cell(
            app,
            workspace,
            row,
            Side::Left,
            is_cursor,
            left_width_usize,
            inline.as_ref(),
        );
        let right_cell = side_cell(
            app,
            workspace,
            row,
            Side::Right,
            is_cursor,
            right_width_usize,
            inline.as_ref(),
        );
        if app.mode == Mode::Insert
            && let Some(col) = right_cursor_col(app, workspace, row)
        {
            let x = area.x
                + left_width
                + 1
                + SIDE_GUTTER_WIDTH.min(right_width_usize) as u16
                + col.min(right_width_usize.saturating_sub(SIDE_GUTTER_WIDTH)) as u16;
            cursor = Some((x.min(area.right().saturating_sub(1)), area.y + 1 + offset as u16));
        }
        let mut spans = left_cell;
        spans.push(Span::styled("│", Style::default().fg(theme::BORDER_MUTED).bg(theme::BG_APP)));
        spans.extend(right_cell);
        lines.push(Line::from(spans));
    }

    frame.render_widget(Paragraph::new(lines).style(Style::default().bg(theme::BG_APP)), area);
    cursor
}

fn side_by_side_header(left_width: usize, right_width: usize, title: &str) -> Line<'static> {
    let style = Style::default().fg(theme::FG_TEXT).bg(theme::BG_DIFF_MOD);
    let left = clip_and_pad(
        vec![Span::styled(format!(" HEAD  {title}"), style)],
        left_width,
        theme::BG_DIFF_MOD,
    );
    let right = clip_and_pad(
        vec![Span::styled(format!(" WORKTREE  {title}"), style)],
        right_width,
        theme::BG_DIFF_MOD,
    );
    let mut spans = left;
    spans.push(Span::styled("│", Style::default().fg(theme::BORDER_MUTED).bg(theme::BG_APP)));
    spans.extend(right);
    Line::from(spans)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Side {
    Left,
    Right,
}

fn side_cell(
    app: &App,
    workspace: &DiffWorkspace,
    row: AlignedRow,
    side: Side,
    is_cursor: bool,
    width: usize,
    inline: Option<&InlineDiff>,
) -> Vec<Span<'static>> {
    let cursor_char = if is_cursor { '>' } else { ' ' };
    if let AlignedRow::ContextFold { hidden_lines, .. } = row {
        let sign = '~';
        let gutter = format!("{cursor_char}{sign}      ");
        let label = if side == Side::Left {
            format!(" ⋯ {hidden_lines} unchanged lines")
        } else {
            String::new()
        };
        let spans = vec![Span::styled(
            format!("{gutter}{label}"),
            Style::default().fg(theme::FG_FOLD).bg(theme::BG_DIFF_FOLD),
        )];
        return clip_and_pad(spans, width, theme::BG_DIFF_FOLD);
    }
    let (line_index, is_filler, changed_side, base_bg, word_bg, inline_kind) = match (side, row) {
        (Side::Left, AlignedRow::Pair { left_line, modified, .. }) => {
            let bg = if modified { theme::BG_DIFF_DEL } else { theme::BG_APP };
            (Some(left_line), false, modified, bg, theme::BG_DIFF_DEL_WORD, InlineSpanKind::Removed)
        }
        (Side::Right, AlignedRow::Pair { right_line, modified, .. }) => {
            let bg = if modified { theme::BG_DIFF_ADD } else { theme::BG_APP };
            (Some(right_line), false, modified, bg, theme::BG_DIFF_ADD_WORD, InlineSpanKind::Added)
        }
        (Side::Left, AlignedRow::LeftOnly { left_line, .. }) => (
            Some(left_line),
            false,
            true,
            theme::BG_DIFF_DEL,
            theme::BG_DIFF_DEL_WORD,
            InlineSpanKind::Removed,
        ),
        (Side::Right, AlignedRow::LeftOnly { .. }) => {
            (None, true, false, theme::BG_DIFF_FILLER, theme::BG_DIFF_FILLER, InlineSpanKind::Added)
        }
        (Side::Right, AlignedRow::RightOnly { right_line, .. }) => (
            Some(right_line),
            false,
            true,
            theme::BG_DIFF_ADD,
            theme::BG_DIFF_ADD_WORD,
            InlineSpanKind::Added,
        ),
        (Side::Left, AlignedRow::RightOnly { .. }) => (
            None,
            true,
            false,
            theme::BG_DIFF_FILLER,
            theme::BG_DIFF_FILLER,
            InlineSpanKind::Removed,
        ),
        _ => {
            (None, true, false, theme::BG_DIFF_FILLER, theme::BG_DIFF_FILLER, InlineSpanKind::Added)
        }
    };

    if is_filler {
        let text = format!("{cursor_char}│      ");
        return clip_and_pad(
            vec![Span::styled(
                text,
                Style::default().fg(theme::FG_SUBTLE).bg(theme::BG_DIFF_FILLER),
            )],
            width,
            theme::BG_DIFF_FILLER,
        );
    }
    let sign = match (side, changed_side) {
        (Side::Left, true) => '-',
        (Side::Right, true) => '+',
        _ => ' ',
    };
    let number = line_index.map(|index| format!("{:>4}", index + 1)).unwrap_or_default();
    let gutter_style = Style::default()
        .fg(if is_cursor { theme::FG_KEY } else { theme::FG_GUTTER_DIM })
        .bg(base_bg);
    let mut spans = vec![Span::styled(format!("{cursor_char}{sign} {number} "), gutter_style)];
    let engine_line = line_index
        .and_then(|index| match side {
            Side::Left => workspace.diff.left_lines().get(index),
            Side::Right => workspace.diff.right_lines().get(index),
        })
        .map(String::as_str);
    let text =
        line_index.and_then(|index| line_text_for_side(app, workspace, side, index)).unwrap_or("");
    let buffer_id = match side {
        Side::Left => workspace.left_buffer_id,
        Side::Right => workspace.right_buffer_id,
    };
    let syntax = line_index.and_then(|index| syntax_spans_for(app, buffer_id, index));
    let inline_spans = if side == Side::Right && engine_line != Some(text) {
        None
    } else {
        inline.map(|diff| match side {
            Side::Left => diff.left.as_slice(),
            Side::Right => diff.right.as_slice(),
        })
    };
    let content_width = width.saturating_sub(SIDE_GUTTER_WIDTH);
    let content = styled_text_spans(
        text,
        syntax,
        inline_spans,
        inline_kind,
        TextStyle {
            base_bg,
            word_bg,
            hscroll: workspace.hscroll,
            content_width,
            tab_width: app.config.tab_width,
        },
    );
    spans.extend(content);
    clip_and_pad(spans, width, base_bg)
}

fn render_unified(
    frame: &mut ratatui::Frame<'_>,
    area: Rect,
    app: &App,
    workspace: &DiffWorkspace,
) -> Option<(u16, u16)> {
    let mut lines = Vec::with_capacity(area.height as usize);
    lines.push(full_width_line(
        vec![Span::styled(
            format!(" UNIFIED  {}", workspace.title),
            Style::default().fg(theme::FG_TEXT).bg(theme::BG_DIFF_MOD),
        )],
        area.width as usize,
        theme::BG_DIFF_MOD,
    ));
    let data_height = area.height.saturating_sub(1) as usize;
    let content_width = (area.width as usize).saturating_sub(UNIFIED_GUTTER_WIDTH);
    let mut cursor = None;
    let mut row_index = workspace.vscroll;
    while lines.len() - 1 < data_height && row_index < workspace.diff.rows().len() {
        let row = workspace.diff.rows()[row_index];
        let is_cursor = row_index == workspace.cursor_row;
        let inline =
            if workspace.show_inline { workspace.diff.inline_diff_row(row_index) } else { None };
        match row {
            AlignedRow::ContextFold { hidden_lines, .. } => {
                let cursor_char = if is_cursor { '>' } else { ' ' };
                lines.push(full_width_line(
                    vec![Span::styled(
                        format!("{cursor_char}~     ⋯ {hidden_lines} unchanged lines"),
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
                        sign: ' ',
                        line_index: Some(right_line),
                        is_cursor,
                        base_bg: theme::BG_APP,
                        inline_spans: None,
                        inline_kind: None,
                    },
                    content_width,
                );
                lines.push(Line::from(clip_and_pad(spans, area.width as usize, theme::BG_APP)));
                if app.mode == Mode::Insert
                    && let Some((x, y)) = unified_cursor_position(
                        app,
                        workspace,
                        area,
                        lines.len() as u16,
                        right_line,
                        Side::Right,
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
                        sign: '-',
                        line_index: Some(left_line),
                        is_cursor,
                        base_bg: theme::BG_DIFF_DEL,
                        inline_spans: inline.as_ref().map(|diff| diff.left.as_slice()),
                        inline_kind: Some(InlineSpanKind::Removed),
                    },
                    content_width,
                );
                lines.push(Line::from(clip_and_pad(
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
                            sign: '+',
                            line_index: Some(right_line),
                            is_cursor,
                            base_bg: theme::BG_DIFF_ADD,
                            inline_spans: inline.as_ref().map(|diff| diff.right.as_slice()),
                            inline_kind: Some(InlineSpanKind::Added),
                        },
                        content_width,
                    );
                    lines.push(Line::from(clip_and_pad(
                        right_spans,
                        area.width as usize,
                        theme::BG_DIFF_ADD,
                    )));
                }
                if app.mode == Mode::Insert
                    && let Some((x, y)) = unified_cursor_position(
                        app,
                        workspace,
                        area,
                        lines.len() as u16,
                        right_line,
                        Side::Right,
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
                        sign: '-',
                        line_index: Some(left_line),
                        is_cursor,
                        base_bg: theme::BG_DIFF_DEL,
                        inline_spans: inline.as_ref().map(|diff| diff.left.as_slice()),
                        inline_kind: Some(InlineSpanKind::Removed),
                    },
                    content_width,
                );
                lines.push(Line::from(clip_and_pad(
                    spans,
                    area.width as usize,
                    theme::BG_DIFF_DEL,
                )));
            }
            AlignedRow::RightOnly { right_line, .. } => {
                let spans = unified_line(
                    app,
                    workspace,
                    UnifiedLineSpec {
                        side: Side::Right,
                        sign: '+',
                        line_index: Some(right_line),
                        is_cursor,
                        base_bg: theme::BG_DIFF_ADD,
                        inline_spans: inline.as_ref().map(|diff| diff.right.as_slice()),
                        inline_kind: Some(InlineSpanKind::Added),
                    },
                    content_width,
                );
                lines.push(Line::from(clip_and_pad(
                    spans,
                    area.width as usize,
                    theme::BG_DIFF_ADD,
                )));
                if app.mode == Mode::Insert
                    && let Some((x, y)) = unified_cursor_position(
                        app,
                        workspace,
                        area,
                        lines.len() as u16,
                        right_line,
                        Side::Right,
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
    sign: char,
    line_index: Option<usize>,
    is_cursor: bool,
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
    let cursor_char = if spec.is_cursor { '>' } else { ' ' };
    let number = spec.line_index.map(|index| format!("{:>4}", index + 1)).unwrap_or_default();
    let gutter_style = Style::default()
        .fg(if spec.is_cursor { theme::FG_KEY } else { theme::FG_GUTTER_DIM })
        .bg(spec.base_bg);
    let mut spans =
        vec![Span::styled(format!("{cursor_char}{} {number} │ ", spec.sign), gutter_style)];
    let engine_line = spec
        .line_index
        .and_then(|index| match spec.side {
            Side::Left => workspace.diff.left_lines().get(index),
            Side::Right => workspace.diff.right_lines().get(index),
        })
        .map(String::as_str);
    let text = spec
        .line_index
        .and_then(|index| line_text_for_side(app, workspace, spec.side, index))
        .unwrap_or("");
    let buffer_id = match spec.side {
        Side::Left => workspace.left_buffer_id,
        Side::Right => workspace.right_buffer_id,
    };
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

fn line_text_for_side<'a>(
    app: &'a App,
    workspace: &'a DiffWorkspace,
    side: Side,
    index: usize,
) -> Option<&'a str> {
    if side == Side::Right
        && let Some(buf) =
            app.backend.all_bufs().iter().find(|buf| buf.id == workspace.right_buffer_id)
        && let Some(line) = buf.get_line(index)
    {
        return Some(line);
    }
    match side {
        Side::Left => workspace.diff.left_lines().get(index).map(String::as_str),
        Side::Right => workspace.diff.right_lines().get(index).map(String::as_str),
    }
}

fn right_cursor_col(app: &App, workspace: &DiffWorkspace, row: AlignedRow) -> Option<usize> {
    if app.backend.active().id != workspace.right_buffer_id {
        return None;
    }
    let line_index = match row {
        AlignedRow::Pair { right_line, .. } => right_line,
        AlignedRow::RightOnly { right_line, .. } => right_line,
        _ => return None,
    };
    if line_index != app.backend.cursor_line {
        return None;
    }
    let line = line_text_for_side(app, workspace, Side::Right, line_index)?;
    let display_col = byte_col_to_display_col(line, app.backend.cursor_col, app.config.tab_width);
    Some(display_col.saturating_sub(workspace.hscroll))
}

fn unified_cursor_position(
    app: &App,
    workspace: &DiffWorkspace,
    area: Rect,
    line_number_within: u16,
    right_line: usize,
    _side: Side,
) -> Option<(u16, u16)> {
    if app.backend.active().id != workspace.right_buffer_id || app.backend.cursor_line != right_line
    {
        return None;
    }
    let line = line_text_for_side(app, workspace, Side::Right, right_line)?;
    let display_col = byte_col_to_display_col(line, app.backend.cursor_col, app.config.tab_width);
    let content_col = display_col.saturating_sub(workspace.hscroll);
    let max_col = (area.width as usize).saturating_sub(UNIFIED_GUTTER_WIDTH).saturating_sub(1);
    let x = area.x
        + UNIFIED_GUTTER_WIDTH.min(area.width as usize) as u16
        + content_col.min(max_col) as u16;
    let y = area.y + line_number_within.saturating_sub(1);
    Some((x.min(area.right().saturating_sub(1)), y.min(area.bottom().saturating_sub(1))))
}

fn syntax_spans_for(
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

#[derive(Clone, Copy)]
struct TextStyle {
    base_bg: Color,
    word_bg: Color,
    hscroll: usize,
    content_width: usize,
    tab_width: usize,
}

fn styled_text_spans(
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

/// Minimal Phase 1 placeholder surface for an empty Merge tab; Phase 3
/// replaces this with `MergeWorkspace`, reusing the same merge color tokens.
pub(crate) fn render_merge_placeholder(frame: &mut ratatui::Frame<'_>, area: Rect) {
    let chips = [
        (" OURS ", theme::BG_MERGE_OURS),
        (" BASE ", theme::BG_MERGE_BASE),
        (" THEIRS ", theme::BG_MERGE_THEIRS),
        (" RESULT ", theme::BG_MERGE_RESULT),
        (" CONFLICT ", theme::BG_MERGE_CONFLICT),
        (" RESOLVED ", theme::BG_MERGE_RESOLVED),
    ];
    let spans: Vec<Span<'static>> = chips
        .into_iter()
        .map(|(label, bg)| Span::styled(label, Style::default().fg(theme::FG_TEXT).bg(bg)))
        .collect();
    let lines = vec![Line::from(" Merge workspace"), Line::from(""), Line::from(spans)];
    frame.render_widget(
        Paragraph::new(lines).style(Style::default().fg(theme::FG_TEXT).bg(theme::BG_APP)),
        area,
    );
}

fn full_width_line(spans: Vec<Span<'static>>, width: usize, bg: Color) -> Line<'static> {
    let clipped = super::clip_spans_to_width(spans, width);
    let spans = super::pad_spans_to_width(clipped, width, Style::default().bg(bg));
    Line::from(spans)
}

fn clip_and_pad(spans: Vec<Span<'static>>, width: usize, bg: Color) -> Vec<Span<'static>> {
    let clipped = super::clip_spans_to_width(spans, width);
    super::pad_spans_to_width(clipped, width, Style::default().bg(bg))
}
