//! Interactive two-way diff workspace state and side-by-side rendering.
//!
//! The workspace is hosted by a `TabKind::Diff` tab. Left/right panes render
//! from real `xi-core-lib` view buffers; left is read-only by frontend policy,
//! right stays live and editable for working-tree targets.

use std::ops::Range;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use ee_diff::{
    AlignedDiff, AlignedRow, DiffOptions, InlineDiff, InlineSpanKind, WhitespaceMode,
    right_span_for_rows,
};

use crate::buffer::BufferId;
use crate::diff_target::DiffTarget;
use crate::diff_worker::DiffFileSnapshot;

use super::diff_common::{
    SIDE_GUTTER_WIDTH, TextStyle, clip_and_pad, full_width_line, line_text_from_buffer,
    right_cursor_col, styled_text_spans, syntax_spans_for,
};
use super::diff_sidebar::{
    DiffSidebar, SIDEBAR_MIN_AREA_WIDTH, SIDEBAR_WIDTH, render_sidebar, render_summary_card,
    summary_card_height,
};
use super::diff_unified::render_unified;
use super::*;

pub(crate) const DIFF_SIDE_BY_SIDE_MIN_WIDTH: u16 = 110;
/// Idle time after the last right-pane edit before re-aligning.
pub(crate) const DIFF_RE_DIFF_DEBOUNCE: Duration = Duration::from_millis(80);

/// Coalesced half-open line ranges requested for one diff pane.
pub(crate) type LineRangeList = Vec<(usize, usize)>;

/// Live two-way diff state hosted inside a `TabKind::Diff` tab.
#[derive(Debug)]
pub(crate) struct DiffWorkspace {
    pub(crate) title: String,
    pub(crate) target: DiffTarget,
    /// Absolute worktree path (or the right file for `TwoFiles` targets).
    pub(crate) path: PathBuf,
    pub(crate) relative: Option<PathBuf>,
    pub(crate) repo_root: Option<PathBuf>,
    pub(crate) left_buffer_id: BufferId,
    pub(crate) right_buffer_id: BufferId,
    /// Temporary directory holding reference files for read-only views.
    reference_dir: Option<PathBuf>,
    pub(crate) diff: AlignedDiff,
    pub(crate) options: DiffOptions,
    pub(crate) cursor_row: usize,
    pub(crate) visual_anchor: Option<usize>,
    pub(crate) vscroll: usize,
    pub(crate) hscroll: usize,
    pub(crate) side_by_side: bool,
    pub(crate) sync_horizontal_scroll: bool,
    pub(crate) sidebar_width: u16,
    pub(crate) sidebar_drag: bool,
    pub(crate) show_inline: bool,
    pub(crate) search_query: Option<String>,
    pub(crate) right_fingerprint: u64,
    pub(crate) dirty_since: Option<Instant>,
    pub(crate) pending_key: Option<char>,
    pub(crate) loading: bool,
    /// Whether a snapshot was ever installed in this workspace.
    pub(crate) has_content: bool,
    pub(crate) load_generation: u64,
    pub(crate) align_generation: u64,
    pub(crate) align_in_flight: bool,
    pub(crate) pending_align_fingerprint: u64,
    pub(crate) summary: Option<String>,
    pub(crate) notes: Vec<String>,
    pub(crate) staging_enabled: bool,
    pub(crate) right_editable: bool,
    pub(crate) left_label: String,
    pub(crate) right_label: String,
    pub(crate) sidebar: DiffSidebar,
    pub(crate) status_generation: u64,
    pub(crate) status_in_flight: bool,
}

impl Drop for DiffWorkspace {
    fn drop(&mut self) {
        if let Some(dir) = &self.reference_dir {
            let _ = std::fs::remove_dir_all(dir);
        }
    }
}

impl DiffWorkspace {
    /// Creates a workspace placeholder that renders a loading card until the
    /// worker delivers the first file snapshot.
    pub(crate) fn new_loading(init: DiffWorkspaceInit) -> Self {
        let DiffWorkspaceInit {
            target,
            path,
            relative,
            repo_root,
            right_buffer_id,
            options,
            sidebar_open,
            side_by_side,
            sync_horizontal_scroll,
        } = init;
        let title = relative
            .as_deref()
            .and_then(|path| path.file_name())
            .or_else(|| path.file_name())
            .and_then(|name| name.to_str())
            .unwrap_or("diff")
            .to_owned();
        Self {
            left_label: target.left_label(),
            right_label: target.right_label(),
            title,
            target,
            path,
            relative,
            repo_root,
            left_buffer_id: right_buffer_id,
            right_buffer_id,
            reference_dir: None,
            diff: AlignedDiff::new(&[], &[], options),
            options,
            cursor_row: 0,
            visual_anchor: None,
            vscroll: 0,
            hscroll: 0,
            side_by_side,
            sync_horizontal_scroll,
            sidebar_width: SIDEBAR_WIDTH,
            sidebar_drag: false,
            show_inline: options.inline_diff,
            search_query: None,
            right_fingerprint: 0,
            dirty_since: None,
            pending_key: None,
            loading: true,
            has_content: false,
            load_generation: 0,
            align_generation: 0,
            align_in_flight: false,
            pending_align_fingerprint: 0,
            summary: None,
            notes: Vec::new(),
            staging_enabled: false,
            right_editable: false,
            sidebar: DiffSidebar::new(sidebar_open),
            status_generation: 0,
            status_in_flight: false,
        }
    }

    /// Installs a loaded worker snapshot after reference buffers were opened.
    pub(crate) fn install_snapshot(
        &mut self,
        snapshot: DiffFileSnapshot,
        left_buffer_id: BufferId,
        right_buffer_id: BufferId,
        reference_dir: Option<PathBuf>,
        right_fingerprint: u64,
    ) {
        if let Some(old_dir) = self.reference_dir.take() {
            let _ = std::fs::remove_dir_all(old_dir);
        }
        self.reference_dir = reference_dir;
        self.title = snapshot.title;
        self.left_label = snapshot.left.label;
        self.right_label = snapshot.right.label;
        self.diff = snapshot.diff;
        self.right_editable = snapshot.right_live;
        self.staging_enabled = snapshot.staging_enabled;
        self.summary = snapshot.summary;
        self.notes = snapshot.notes;
        self.left_buffer_id = left_buffer_id;
        self.right_buffer_id = right_buffer_id;
        self.loading = false;
        self.has_content = true;
        self.align_in_flight = false;
        self.cursor_row = 0;
        self.visual_anchor = None;
        self.vscroll = 0;
        self.hscroll = 0;
        self.search_query = None;
        self.right_fingerprint = right_fingerprint;
        self.dirty_since = None;
    }

    /// Failure path: replace the loading state with a summary card.
    pub(crate) fn install_error(&mut self, message: String) {
        self.loading = false;
        self.has_content = true;
        self.summary = Some(message);
        self.diff = AlignedDiff::new(&[], &[], self.options);
        self.staging_enabled = false;
        self.right_editable = false;
        self.notes.clear();
    }

    /// Installs an asynchronously re-aligned diff for the live right lines.
    pub(crate) fn install_aligned(&mut self, diff: AlignedDiff, right_fingerprint: u64) {
        self.diff = diff;
        self.right_fingerprint = right_fingerprint;
        self.dirty_since = None;
        self.align_in_flight = false;
        let row_count = self.diff.rows().len();
        self.cursor_row = self.cursor_row.min(row_count.saturating_sub(1));
        self.vscroll = self.vscroll.min(self.cursor_row);
        self.visual_anchor =
            self.visual_anchor.map(|anchor| anchor.min(row_count.saturating_sub(1)));
    }

    /// Whether the side-by-side renderer should be used at full editor `width`.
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

    /// Visible left/right line runs (half-open ranges) for the current
    /// scroll position, so reference views can fetch only displayed rows.
    pub(crate) fn visible_line_ranges(
        &self,
        visible_rows: usize,
    ) -> (LineRangeList, LineRangeList) {
        let mut left = Vec::new();
        let mut right = Vec::new();
        for row in self.diff.rows().iter().skip(self.vscroll).take(visible_rows.max(1)) {
            match *row {
                AlignedRow::Pair { left_line, right_line, .. } => {
                    left.push(left_line);
                    right.push(right_line);
                }
                AlignedRow::LeftOnly { left_line, .. } => left.push(left_line),
                AlignedRow::RightOnly { right_line, .. } => right.push(right_line),
                AlignedRow::ContextFold { .. } => {}
            }
        }
        (coalesce_line_runs(left), coalesce_line_runs(right))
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

    /// Toggles visual row selection at the cursor.
    pub(crate) fn toggle_visual_selection(&mut self) {
        if self.visual_anchor.is_some() {
            self.visual_anchor = None;
        } else if !self.diff.rows().is_empty() {
            self.visual_anchor = Some(self.cursor_row);
        }
    }

    /// Inclusive row range of the active visual selection.
    pub(crate) fn visual_rows(&self) -> Option<Range<usize>> {
        let anchor = self.visual_anchor?;
        let (start, end) = if anchor <= self.cursor_row {
            (anchor, self.cursor_row)
        } else {
            (self.cursor_row, anchor)
        };
        Some(start..end + 1)
    }

    /// Rows acted on by `s`/`u`/`X`: the visual selection, else the hunk under
    /// the cursor.
    pub(crate) fn action_row_range(&self) -> Option<Range<usize>> {
        if let Some(rows) = self.visual_rows() {
            return Some(rows);
        }
        let row = self.cursor_row;
        self.diff
            .hunks()
            .iter()
            .find(|hunk| hunk.contains_row(row))
            .map(|hunk| hunk.row_start..hunk.row_end)
    }

    /// Right-side line span selected by `action_row_range`.
    pub(crate) fn action_right_span(&self) -> Option<Range<usize>> {
        let rows = self.action_row_range()?;
        right_span_for_rows(&self.diff, rows)
    }

    /// Hunk reverts for `X`, ordered bottom-up so line indices stay valid.
    pub(crate) fn hunk_revert_edits(&self) -> Vec<HunkRevert> {
        let Some(rows) = self.action_row_range() else {
            return Vec::new();
        };
        let mut edits: Vec<HunkRevert> = self
            .diff
            .hunks()
            .iter()
            .filter(|hunk| hunk.row_start < rows.end && hunk.row_end > rows.start)
            .map(|hunk| {
                let old = &self.diff.left_lines()[hunk.old_start
                    ..(hunk.old_start + hunk.old_len).min(self.diff.left_lines().len())];
                HunkRevert {
                    new_range: hunk.new_start..hunk.new_start + hunk.new_len,
                    lines: old.to_vec(),
                }
            })
            .collect();
        edits.sort_by_key(|edit| std::cmp::Reverse(edit.new_range.start));
        edits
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

    /// Default sidebar open state for a freshly opened workspace.
    pub(crate) fn default_sidebar_open(target: &DiffTarget) -> bool {
        !matches!(target, DiffTarget::Files { .. } | DiffTarget::TextPair { .. })
    }
}

fn coalesce_line_runs(mut lines: Vec<usize>) -> LineRangeList {
    lines.sort_unstable();
    let mut ranges: Vec<(usize, usize)> = Vec::new();
    for line in lines {
        match ranges.last_mut() {
            Some((_, end)) if line <= *end => *end = (*end).max(line + 1),
            _ => ranges.push((line, line + 1)),
        }
    }
    ranges
}

/// Inputs for creating a loading `DiffWorkspace`.
pub(crate) struct DiffWorkspaceInit {
    pub(crate) target: DiffTarget,
    pub(crate) path: PathBuf,
    pub(crate) relative: Option<PathBuf>,
    pub(crate) repo_root: Option<PathBuf>,
    pub(crate) right_buffer_id: BufferId,
    pub(crate) options: DiffOptions,
    pub(crate) sidebar_open: bool,
    pub(crate) side_by_side: bool,
    pub(crate) sync_horizontal_scroll: bool,
}

/// One hunk revert to apply to the live right buffer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct HunkRevert {
    pub(crate) new_range: Range<usize>,
    pub(crate) lines: Vec<String>,
}

/// Rects computed for diff workspace rendering and mouse hit-testing.
pub(crate) struct DiffLayoutAreas {
    pub(crate) sidebar: Option<Rect>,
    pub(crate) content: Rect,
    pub(crate) body: Rect,
}

/// Computes sidebar/content/body rects for `area` exactly as [`render`] does.
pub(crate) fn layout_areas(area: Rect, workspace: &DiffWorkspace) -> DiffLayoutAreas {
    let (sidebar, content) = if workspace.sidebar.open && area.width >= SIDEBAR_MIN_AREA_WIDTH {
        let width = workspace.sidebar_width.min(area.width.saturating_sub(1));
        let sidebar_rect = Rect { x: area.x, y: area.y, width, height: area.height };
        let content_rect =
            Rect { x: area.x + width, y: area.y, width: area.width - width, height: area.height };
        (Some(sidebar_rect), content_rect)
    } else {
        (None, area)
    };
    let summary_height = workspace
        .summary
        .as_ref()
        .map(|summary| summary_card_height(content.width, summary).min(content.height))
        .unwrap_or(0);
    let body = Rect {
        x: content.x,
        y: content.y + summary_height,
        width: content.width,
        height: content.height.saturating_sub(summary_height),
    };
    DiffLayoutAreas { sidebar, content, body }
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
    let areas = layout_areas(area, workspace);
    if let Some(sidebar_area) = areas.sidebar {
        render_sidebar(frame, sidebar_area, &workspace.sidebar);
    }
    if workspace.loading && !workspace.has_content {
        render_loading(frame, areas.body, workspace);
        return None;
    }
    if let Some(summary) = &workspace.summary {
        let card_height = render_summary_card(frame, areas.content, summary);
        if card_height >= areas.content.height {
            return None;
        }
    }
    if workspace.uses_side_by_side(area.width) {
        render_side_by_side(frame, areas.body, app, workspace)
    } else {
        render_unified(frame, areas.body, app, workspace)
    }
}

fn render_loading(frame: &mut ratatui::Frame<'_>, area: Rect, workspace: &DiffWorkspace) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let mut lines = Vec::with_capacity(area.height as usize);
    if workspace.uses_side_by_side(area.width) {
        let left_width = area.width.saturating_sub(1) / 2;
        let right_width = area.width.saturating_sub(left_width + 1);
        lines.push(side_by_side_header(
            left_width as usize,
            right_width as usize,
            &workspace.title,
            workspace,
        ));
        for row in 1..area.height as usize {
            let left = if row == 1 {
                clip_and_pad(
                    vec![Span::styled(
                        " Loading diff…",
                        Style::default().fg(theme::FG_DIM).bg(theme::BG_APP),
                    )],
                    left_width as usize,
                    theme::BG_APP,
                )
            } else {
                clip_and_pad(Vec::new(), left_width as usize, theme::BG_APP)
            };
            let right = clip_and_pad(Vec::new(), right_width as usize, theme::BG_APP);
            let mut spans = left;
            spans.push(Span::styled(
                "│",
                Style::default().fg(theme::BORDER_MUTED).bg(theme::BG_APP),
            ));
            spans.extend(right);
            lines.push(Line::from(spans));
        }
    } else {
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
        if area.height > 1 {
            lines.push(full_width_line(
                vec![Span::styled(
                    " Loading diff…",
                    Style::default().fg(theme::FG_DIM).bg(theme::BG_APP),
                )],
                area.width as usize,
                theme::BG_APP,
            ));
        }
    }
    frame.render_widget(Paragraph::new(lines).style(Style::default().bg(theme::BG_APP)), area);
}

fn render_side_by_side(
    frame: &mut ratatui::Frame<'_>,
    area: Rect,
    app: &App,
    workspace: &DiffWorkspace,
) -> Option<(u16, u16)> {
    if area.width == 0 || area.height == 0 {
        return None;
    }
    let left_width = area.width.saturating_sub(1) / 2;
    let right_width = area.width.saturating_sub(left_width + 1);
    let left_width_usize = left_width as usize;
    let right_width_usize = right_width as usize;
    let mut lines = Vec::with_capacity(area.height as usize);
    lines.push(side_by_side_header(
        left_width_usize,
        right_width_usize,
        &workspace.title,
        workspace,
    ));

    let visual_rows = workspace.visual_rows();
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
        let marker = row_marker(row_index, workspace.cursor_row, visual_rows.as_ref());
        let inline =
            if workspace.show_inline { workspace.diff.inline_diff_row(row_index) } else { None };
        let left_cell =
            side_cell(app, workspace, row, Side::Left, marker, left_width_usize, inline.as_ref());
        let right_cell =
            side_cell(app, workspace, row, Side::Right, marker, right_width_usize, inline.as_ref());
        if app.mode == Mode::Insert
            && workspace.right_editable
            && let Some(col) = row_right_cursor_col(app, workspace, row)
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

pub(super) fn row_marker(
    row_index: usize,
    cursor_row: usize,
    visual_rows: Option<&Range<usize>>,
) -> char {
    if row_index == cursor_row {
        '>'
    } else if visual_rows.is_some_and(|rows| rows.contains(&row_index)) {
        'V'
    } else {
        ' '
    }
}

fn side_by_side_header(
    left_width: usize,
    right_width: usize,
    title: &str,
    workspace: &DiffWorkspace,
) -> Line<'static> {
    let style = Style::default().fg(theme::FG_TEXT).bg(theme::BG_DIFF_MOD);
    let left = clip_and_pad(
        vec![Span::styled(format!(" {}  {title}", workspace.left_label), style)],
        left_width,
        theme::BG_DIFF_MOD,
    );
    let right = clip_and_pad(
        vec![Span::styled(
            format!(" {}  {title}{}", workspace.right_label, notes_suffix(&workspace.notes)),
            style,
        )],
        right_width,
        theme::BG_DIFF_MOD,
    );
    let mut spans = left;
    spans.push(Span::styled("│", Style::default().fg(theme::BORDER_MUTED).bg(theme::BG_APP)));
    spans.extend(right);
    Line::from(spans)
}

pub(super) fn notes_suffix(notes: &[String]) -> String {
    if notes.is_empty() { String::new() } else { format!("  [{}]", notes.join(" · ")) }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Side {
    Left,
    Right,
}

fn side_cell(
    app: &App,
    workspace: &DiffWorkspace,
    row: AlignedRow,
    side: Side,
    marker: char,
    width: usize,
    inline: Option<&InlineDiff>,
) -> Vec<Span<'static>> {
    if let AlignedRow::ContextFold { hidden_lines, .. } = row {
        let gutter = format!("{marker}~      ");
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
        let text = format!("{marker}│      ");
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
    let is_cursor = marker == '>';
    let gutter_style = Style::default()
        .fg(if is_cursor { theme::FG_KEY } else { theme::FG_GUTTER_DIM })
        .bg(base_bg);
    let mut spans = vec![Span::styled(format!("{marker}{sign} {number} "), gutter_style)];
    let engine_line = line_index
        .and_then(|index| match side {
            Side::Left => workspace.diff.left_lines().get(index),
            Side::Right => workspace.diff.right_lines().get(index),
        })
        .map(String::as_str);
    let buffer_id = match side {
        Side::Left => workspace.left_buffer_id,
        Side::Right => workspace.right_buffer_id,
    };
    let text = line_index
        .and_then(|index| line_text_from_buffer(app, buffer_id, index, engine_line))
        .unwrap_or("");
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
    let hscroll =
        if side == Side::Left && !workspace.sync_horizontal_scroll { 0 } else { workspace.hscroll };
    let content = styled_text_spans(
        text,
        syntax,
        inline_spans,
        inline_kind,
        TextStyle { base_bg, word_bg, hscroll, content_width, tab_width: app.config.tab_width },
    );
    spans.extend(content);
    clip_and_pad(spans, width, base_bg)
}

fn row_right_cursor_col(app: &App, workspace: &DiffWorkspace, row: AlignedRow) -> Option<usize> {
    let line_index = match row {
        AlignedRow::Pair { right_line, .. } => right_line,
        AlignedRow::RightOnly { right_line, .. } => right_line,
        _ => return None,
    };
    right_cursor_col(app, workspace.right_buffer_id, line_index, workspace.hscroll)
}
