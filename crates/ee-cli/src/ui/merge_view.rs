//! Three-way merge workspace state and layout renderers.
//!
//! Reference panes (`OURS`, `BASE`, `THEIRS`) render from read-only
//! `xi-core-lib` views; the `RESULT` pane renders the live editable buffer.

use std::path::PathBuf;

use ee_diff::{ConflictResolution, MergeSession};

use super::diff_common::{
    TextStyle, clip_and_pad, full_width_line, line_text_from_buffer, styled_text_spans,
    syntax_spans_for,
};
use super::*;
use crate::buffer::BufferId;

pub(crate) const MERGE_DRAWER_WIDTH: u16 = 28;
/// Largest resized conflict drawer width (also capped to half the editor).
pub(crate) const MERGE_DRAWER_MAX_WIDTH: u16 = 60;
pub(crate) const MERGE_DRAWER_MIN_WIDTH: u16 = 78;
const MERGE_LINE_GUTTER: usize = 8;

/// Top-pane arrangement for a merge workspace.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum MergeLayout {
    /// OURS | BASE | THEIRS over RESULT.
    #[default]
    ThreePlusOne,
    /// OURS | THEIRS (or OURS | BASE with `b`) over RESULT.
    TwoPlusOne,
    /// Single RESULT pane with inline conflict lens banners.
    Inline,
}

impl MergeLayout {
    pub(crate) fn next(self) -> Self {
        match self {
            MergeLayout::ThreePlusOne => MergeLayout::TwoPlusOne,
            MergeLayout::TwoPlusOne => MergeLayout::Inline,
            MergeLayout::Inline => MergeLayout::ThreePlusOne,
        }
    }

    pub(crate) const fn label(self) -> &'static str {
        match self {
            MergeLayout::ThreePlusOne => "3+1",
            MergeLayout::TwoPlusOne => "2+1",
            MergeLayout::Inline => "Inline",
        }
    }
}

/// Live three-way merge state hosted inside a `TabKind::Merge` tab.
#[derive(Debug)]
pub(crate) struct MergeWorkspace {
    pub(crate) title: String,
    pub(crate) relative: String,
    pub(crate) session: MergeSession,
    pub(crate) result_buffer_id: BufferId,
    pub(crate) ours_buffer_id: Option<BufferId>,
    pub(crate) base_buffer_id: Option<BufferId>,
    pub(crate) theirs_buffer_id: Option<BufferId>,
    reference_dir: Option<PathBuf>,
    pub(crate) layout: MergeLayout,
    pub(crate) show_base: bool,
    pub(crate) drawer_open: bool,
    pub(crate) drawer_width: u16,
    pub(crate) drawer_drag: bool,
    pub(crate) conflict_files: Vec<PathBuf>,
    pub(crate) cursor_row: usize,
    pub(crate) vscroll: usize,
    pub(crate) hscroll: usize,
    pub(crate) pending_key: Option<char>,
    pub(crate) result_fingerprint: u64,
    pub(crate) selected_conflict: Option<usize>,
    /// Whether the result buffer was saved since the last result edit.
    pub(crate) saved: bool,
}

impl Drop for MergeWorkspace {
    fn drop(&mut self) {
        if let Some(dir) = &self.reference_dir {
            let _ = std::fs::remove_dir_all(dir);
        }
    }
}

/// Inputs for constructing a `MergeWorkspace`.
pub(crate) struct MergeWorkspaceInit {
    pub(crate) title: String,
    pub(crate) relative: String,
    pub(crate) session: MergeSession,
    pub(crate) result_buffer_id: BufferId,
    pub(crate) ours_buffer_id: Option<BufferId>,
    pub(crate) base_buffer_id: Option<BufferId>,
    pub(crate) theirs_buffer_id: Option<BufferId>,
    pub(crate) reference_dir: Option<PathBuf>,
    pub(crate) conflict_files: Vec<PathBuf>,
}

impl MergeWorkspace {
    pub(crate) fn new(init: MergeWorkspaceInit) -> Self {
        let MergeWorkspaceInit {
            title,
            relative,
            session,
            result_buffer_id,
            ours_buffer_id,
            base_buffer_id,
            theirs_buffer_id,
            reference_dir,
            conflict_files,
        } = init;
        let fingerprint = crate::git::buffer_fingerprint(None, &session.result_lines);
        let selected_conflict = session
            .conflicts
            .iter()
            .position(|hunk| !hunk.is_resolved())
            .or_else(|| (!session.conflicts.is_empty()).then_some(0));
        let cursor_row = selected_conflict
            .and_then(|index| session.conflicts.get(index))
            .map(|hunk| hunk.result_range.start)
            .unwrap_or(0);
        let has_base = session.stages.base.is_some();
        Self {
            title,
            relative,
            session,
            result_buffer_id,
            ours_buffer_id,
            base_buffer_id,
            theirs_buffer_id,
            reference_dir,
            layout: MergeLayout::ThreePlusOne,
            show_base: has_base,
            drawer_open: false,
            drawer_width: MERGE_DRAWER_WIDTH,
            drawer_drag: false,
            conflict_files,
            cursor_row,
            vscroll: 0,
            hscroll: 0,
            pending_key: None,
            result_fingerprint: fingerprint,
            selected_conflict,
            saved: false,
        }
    }

    /// Applies resolved `[merge]` startup preferences.
    pub(crate) fn apply_settings(
        &mut self,
        layout: crate::config::MergeLayoutSetting,
        show_base: bool,
    ) {
        self.layout = match layout {
            crate::config::MergeLayoutSetting::ThreePlusOne => MergeLayout::ThreePlusOne,
            crate::config::MergeLayoutSetting::TwoPlusOne => MergeLayout::TwoPlusOne,
            crate::config::MergeLayoutSetting::Inline => MergeLayout::Inline,
        };
        self.show_base = show_base && self.session.stages.base.is_some();
    }

    pub(crate) fn move_cursor(&mut self, delta: isize) {
        let line_count = self.session.result_lines.len();
        if line_count == 0 {
            self.cursor_row = 0;
            return;
        }
        self.cursor_row = self.cursor_row.saturating_add_signed(delta).min(line_count - 1);
        self.selected_conflict =
            self.session.conflict_at_line(self.cursor_row).or(self.selected_conflict);
    }

    pub(crate) fn ensure_cursor_visible(&mut self, visible_rows: usize) {
        let visible = visible_rows.max(1);
        if self.cursor_row < self.vscroll {
            self.vscroll = self.cursor_row;
        } else if self.cursor_row >= self.vscroll.saturating_add(visible) {
            self.vscroll = self.cursor_row + 1 - visible;
        }
        let max_top = self.session.result_lines.len().saturating_sub(visible);
        self.vscroll = self.vscroll.min(max_top);
    }

    /// Moves the cursor to the next/previous conflict hunk, wrapping.
    pub(crate) fn goto_conflict(&mut self, forward: bool) -> bool {
        if self.session.conflicts.is_empty() {
            return false;
        }
        let current = self
            .session
            .conflict_at_line(self.cursor_row)
            .or(self.selected_conflict)
            .unwrap_or(if forward { self.session.conflicts.len() - 1 } else { 0 });
        let total = self.session.conflicts.len();
        let next = if forward { (current + 1) % total } else { (current + total - 1) % total };
        let target = self.session.conflicts[next].result_range.start;
        self.selected_conflict = Some(next);
        self.cursor_row = target;
        self.pending_key = None;
        true
    }

    /// Conflict index for the current cursor row, if any.
    pub(crate) fn current_conflict(&self) -> Option<usize> {
        self.session.conflict_at_line(self.cursor_row).or(self.selected_conflict)
    }

    /// Syncs session anchors against live result buffer lines. Returns whether
    /// the result changed since the last sync.
    pub(crate) fn sync_from_buffer(&mut self, lines: &[String]) -> bool {
        let fingerprint = crate::git::buffer_fingerprint(None, lines);
        if fingerprint == self.result_fingerprint {
            return false;
        }
        self.result_fingerprint = fingerprint;
        self.session.sync_result_lines(lines);
        let line_count = self.session.result_lines.len();
        self.cursor_row = self.cursor_row.min(line_count.saturating_sub(1));
        self.vscroll = self.vscroll.min(self.cursor_row);
        self.selected_conflict = self.session.conflict_at_line(self.cursor_row);
        true
    }

    /// Summary label for the current conflict lens banner.
    pub(crate) fn conflict_banner_text(&self, index: usize) -> String {
        let Some(hunk) = self.session.conflicts.get(index) else {
            return String::from("No conflicts");
        };
        let status = if hunk.is_resolved() { "RESOLVED" } else { "CONFLICT" };
        format!(
            "Conflict {}/{}  [{status}]  {}  (ours {}L · theirs {}L)",
            index + 1,
            self.session.conflicts.len(),
            hunk.resolution.label(),
            hunk.ours.len(),
            hunk.theirs.len()
        )
    }
}

/// Drawer and content rects for `area`, shared by render and mouse hit tests.
pub(crate) fn drawer_and_content(area: Rect, workspace: &MergeWorkspace) -> (Option<Rect>, Rect) {
    if workspace.drawer_open && area.width >= MERGE_DRAWER_MIN_WIDTH {
        let width = workspace.drawer_width.min(area.width.saturating_sub(1));
        let drawer = Rect { x: area.x, y: area.y, width, height: area.height };
        let content =
            Rect { x: area.x + width, y: area.y, width: area.width - width, height: area.height };
        (Some(drawer), content)
    } else {
        (None, area)
    }
}

/// Result header row for a content area (the conflict banner / lens header).
pub(crate) fn result_header_row(content: Rect, workspace: &MergeWorkspace) -> Rect {
    let y = match workspace.layout {
        MergeLayout::Inline => content.y,
        MergeLayout::ThreePlusOne | MergeLayout::TwoPlusOne => {
            if content.height < 3 {
                content.y
            } else {
                let bottom_height = ((content.height as u32 * 45 / 100) as u16)
                    .max(4)
                    .min(content.height.saturating_sub(3));
                content.y + content.height.saturating_sub(bottom_height)
            }
        }
    };
    Rect { x: content.x, y, width: content.width, height: 1 }
}

const CONFLICT_CHIPS: [(&str, ConflictResolution); 4] = [
    (" [1 Ours]", ConflictResolution::Ours),
    (" [2 Theirs]", ConflictResolution::Theirs),
    (" [3 Both]", ConflictResolution::BothOursFirst),
    (" [0 Base]", ConflictResolution::Base),
];

fn conflict_chip_suffix() -> String {
    CONFLICT_CHIPS.iter().map(|(label, _)| *label).collect()
}

fn header_lead(workspace: &MergeWorkspace) -> String {
    match workspace.layout {
        MergeLayout::Inline => format!(" CONFLICT LENS  {}  ", workspace.relative),
        MergeLayout::ThreePlusOne | MergeLayout::TwoPlusOne => {
            format!(" RESULT  {}  ", workspace.relative)
        }
    }
}

fn header_tail(workspace: &MergeWorkspace) -> String {
    match workspace.layout {
        MergeLayout::Inline => {
            format!("  ·  layout {} (V cycles)  ·  ]x/[x next conflict", workspace.layout.label())
        }
        MergeLayout::ThreePlusOne | MergeLayout::TwoPlusOne => {
            let conflict_part = match workspace.current_conflict() {
                Some(index) => workspace.conflict_banner_text(index),
                None => String::from("no conflicts"),
            };
            format!("  ·  {conflict_part}  ·  layout {} (V)", workspace.layout.label())
        }
    }
}

fn content_header_text(workspace: &MergeWorkspace) -> String {
    format!("{}{}{}", header_lead(workspace), conflict_chip_suffix(), header_tail(workspace))
}

/// Clickable conflict banner chip rectangles in the header row.
pub(crate) fn header_chip_rects(
    content: Rect,
    workspace: &MergeWorkspace,
) -> Vec<(ConflictResolution, Rect)> {
    let header = result_header_row(content, workspace);
    if header.width == 0 {
        return Vec::new();
    }
    let mut offset = UnicodeWidthStr::width(header_lead(workspace).as_str());
    CONFLICT_CHIPS
        .iter()
        .map(|(label, resolution)| {
            let width = UnicodeWidthStr::width(*label);
            let start = header.x.saturating_add(offset.min(u16::MAX as usize) as u16);
            let rect = Rect {
                x: start,
                y: header.y,
                width: width.min(u16::MAX as usize) as u16,
                height: 1,
            };
            offset += width;
            (*resolution, rect)
        })
        .collect()
}

/// Maps a click on the header conflict banner chips to a resolution pick.
pub(crate) fn header_chip_at(
    content: Rect,
    workspace: &MergeWorkspace,
    column: u16,
    row: u16,
) -> Option<ConflictResolution> {
    header_chip_rects(content, workspace).into_iter().find_map(|(resolution, rect)| {
        rect.contains(ratatui::layout::Position { x: column, y: row }).then_some(resolution)
    })
}

/// Render the merge workspace into `area`, returning the cursor position when
/// the result buffer is in Insert mode.
pub(crate) fn render(
    frame: &mut ratatui::Frame<'_>,
    area: Rect,
    app: &App,
    workspace: &MergeWorkspace,
) -> Option<(u16, u16)> {
    if area.width == 0 || area.height == 0 {
        return None;
    }
    frame.render_widget(Block::default().style(Style::default().bg(theme::BG_APP)), area);
    let (drawer_area, content_area) = drawer_and_content(area, workspace);
    if let Some(drawer) = drawer_area {
        render_conflict_drawer(frame, drawer, workspace);
    }
    match workspace.layout {
        MergeLayout::Inline => render_conflict_lens(frame, content_area, app, workspace),
        MergeLayout::ThreePlusOne | MergeLayout::TwoPlusOne => {
            render_stacked(frame, content_area, app, workspace)
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum MergePane {
    Ours,
    Base,
    Theirs,
}

impl MergePane {
    const fn label(self) -> &'static str {
        match self {
            MergePane::Ours => "OURS",
            MergePane::Base => "BASE",
            MergePane::Theirs => "THEIRS",
        }
    }

    const fn header_bg(self) -> Color {
        match self {
            MergePane::Ours => theme::BG_MERGE_OURS,
            MergePane::Base => theme::BG_MERGE_BASE,
            MergePane::Theirs => theme::BG_MERGE_THEIRS,
        }
    }
}

fn render_conflict_drawer(frame: &mut ratatui::Frame<'_>, area: Rect, workspace: &MergeWorkspace) {
    let width = area.width as usize;
    let mut lines = Vec::with_capacity(area.height as usize);
    lines.push(full_width_line(
        vec![Span::styled(
            format!(" CONFLICTS ({})", workspace.conflict_files.len()),
            Style::default().fg(theme::FG_TEXT).bg(theme::BG_MERGE_CONFLICT),
        )],
        width,
        theme::BG_MERGE_CONFLICT,
    ));
    if workspace.conflict_files.is_empty() {
        lines.push(full_width_line(
            vec![Span::styled(
                String::from(" no conflicted files"),
                Style::default().fg(theme::FG_DIM).bg(theme::BG_APP),
            )],
            width,
            theme::BG_APP,
        ));
    }
    for path in &workspace.conflict_files {
        let display = path.display().to_string();
        let selected = display == workspace.relative;
        let bg = if selected { theme::BG_SELECTION } else { theme::BG_APP };
        let marker = if selected { '>' } else { ' ' };
        let text = format!("{marker} U {display}");
        lines.push(full_width_line(
            vec![Span::styled(text, Style::default().fg(theme::FG_TEXT).bg(bg))],
            width,
            bg,
        ));
    }
    frame.render_widget(Paragraph::new(lines).style(Style::default().bg(theme::BG_APP)), area);
}

fn render_stacked(
    frame: &mut ratatui::Frame<'_>,
    area: Rect,
    app: &App,
    workspace: &MergeWorkspace,
) -> Option<(u16, u16)> {
    if area.height < 3 {
        return render_result_pane(frame, area, app, workspace, false, false);
    }
    let bottom_height =
        ((area.height as u32 * 45 / 100) as u16).max(4).min(area.height.saturating_sub(3));
    let top_height = area.height - bottom_height;
    let top_area = Rect { x: area.x, y: area.y, width: area.width, height: top_height };
    let bottom_area =
        Rect { x: area.x, y: area.y + top_height, width: area.width, height: bottom_height };
    let panes: Vec<MergePane> = match workspace.layout {
        MergeLayout::ThreePlusOne => vec![MergePane::Ours, MergePane::Base, MergePane::Theirs],
        MergeLayout::TwoPlusOne if workspace.show_base => vec![MergePane::Ours, MergePane::Base],
        MergeLayout::TwoPlusOne => vec![MergePane::Ours, MergePane::Theirs],
        MergeLayout::Inline => vec![MergePane::Theirs],
    };
    render_pane_row(frame, top_area, app, workspace, &panes);
    render_result_pane(frame, bottom_area, app, workspace, false, false)
}

fn render_pane_row(
    frame: &mut ratatui::Frame<'_>,
    area: Rect,
    app: &App,
    workspace: &MergeWorkspace,
    panes: &[MergePane],
) {
    let count = panes.len() as u16;
    if count == 0 {
        return;
    }
    let separators = count.saturating_sub(1);
    let available = area.width.saturating_sub(separators);
    let base_width = available / count;
    let extra = available % count;
    let mut x = area.x;
    for (index, pane) in panes.iter().enumerate() {
        let width = base_width + u16::from((index as u16) < extra);
        let rect = Rect { x, y: area.y, width, height: area.height };
        render_reference_pane(frame, rect, app, workspace, *pane);
        x += width;
        if index + 1 < panes.len() {
            let separator = Rect { x, y: area.y, width: 1, height: area.height };
            let lines: Vec<Line<'static>> = (0..area.height)
                .map(|_| {
                    Line::from(Span::styled(
                        "│",
                        Style::default().fg(theme::BORDER_MUTED).bg(theme::BG_APP),
                    ))
                })
                .collect();
            frame.render_widget(
                Paragraph::new(lines).style(Style::default().bg(theme::BG_APP)),
                separator,
            );
            x += 1;
        }
    }
}

fn pane_lines(workspace: &MergeWorkspace, pane: MergePane) -> &[String] {
    let side = match pane {
        MergePane::Ours => workspace.session.stages.ours.as_ref(),
        MergePane::Base => workspace.session.stages.base.as_ref(),
        MergePane::Theirs => workspace.session.stages.theirs.as_ref(),
    };
    side.map(|side| side.lines.as_slice()).unwrap_or(&[])
}

fn pane_buffer_id(workspace: &MergeWorkspace, pane: MergePane) -> Option<BufferId> {
    match pane {
        MergePane::Ours => workspace.ours_buffer_id,
        MergePane::Base => workspace.base_buffer_id,
        MergePane::Theirs => workspace.theirs_buffer_id,
    }
}

fn render_reference_pane(
    frame: &mut ratatui::Frame<'_>,
    rect: Rect,
    app: &App,
    workspace: &MergeWorkspace,
    pane: MergePane,
) {
    if rect.width == 0 || rect.height == 0 {
        return;
    }
    let width = rect.width as usize;
    let header_bg = pane.header_bg();
    let fallback = pane_lines(workspace, pane);
    let header_label = if fallback.is_empty() && pane_buffer_id(workspace, pane).is_none() {
        format!(" {}  (missing — no stage)", pane.label())
    } else {
        format!(" {}  {}", pane.label(), workspace.title)
    };
    let mut lines = vec![full_width_line(
        vec![Span::styled(header_label, Style::default().fg(theme::FG_TEXT).bg(header_bg))],
        width,
        header_bg,
    )];
    let body_height = rect.height.saturating_sub(1) as usize;
    if body_height == 0 {
        frame.render_widget(Paragraph::new(lines).style(Style::default().bg(theme::BG_APP)), rect);
        return;
    }
    let buffer_id = pane_buffer_id(workspace, pane);
    let line_count = buffer_id
        .and_then(|id| app.backend.all_bufs().iter().find(|buf| buf.id == id))
        .map(|buf| buf.lines.len().max(fallback.len()))
        .unwrap_or(fallback.len());
    let max_top = line_count.saturating_sub(body_height);
    let top = workspace.vscroll.min(max_top);
    let content_width = width.saturating_sub(MERGE_LINE_GUTTER);
    for offset in 0..body_height {
        let line_index = top + offset;
        if line_index >= line_count {
            lines.push(full_width_line(
                vec![Span::styled("~", Style::default().fg(theme::FG_TILDE).bg(theme::BG_APP))],
                width,
                theme::BG_APP,
            ));
            continue;
        }
        let fallback_line = fallback.get(line_index).map(String::as_str);
        let text = match buffer_id {
            Some(id) => line_text_from_buffer(app, id, line_index, fallback_line).unwrap_or(""),
            None => fallback_line.unwrap_or(""),
        };
        let syntax = buffer_id.and_then(|id| syntax_spans_for(app, id, line_index));
        let mut spans = vec![Span::styled(
            format!("{:>4} │ ", line_index + 1),
            Style::default().fg(theme::FG_GUTTER_DIM).bg(theme::BG_APP),
        )];
        spans.extend(styled_text_spans(
            text,
            syntax,
            None,
            ee_diff::InlineSpanKind::Equal,
            TextStyle {
                base_bg: theme::BG_APP,
                word_bg: theme::BG_APP,
                hscroll: workspace.hscroll,
                content_width,
                tab_width: app.config.tab_width,
            },
        ));
        lines.push(Line::from(clip_and_pad(spans, width, theme::BG_APP)));
    }
    frame.render_widget(Paragraph::new(lines).style(Style::default().bg(theme::BG_APP)), rect);
}

fn render_conflict_lens(
    frame: &mut ratatui::Frame<'_>,
    area: Rect,
    app: &App,
    workspace: &MergeWorkspace,
) -> Option<(u16, u16)> {
    let width = area.width as usize;
    let header = content_header_text(workspace);
    let header_line = full_width_line(
        vec![Span::styled(header, Style::default().fg(theme::FG_TEXT).bg(theme::BG_MERGE_RESULT))],
        width,
        theme::BG_MERGE_RESULT,
    );
    if area.height <= 1 {
        frame.render_widget(
            Paragraph::new(vec![header_line]).style(Style::default().bg(theme::BG_APP)),
            area,
        );
        return None;
    }
    let body = Rect { x: area.x, y: area.y + 1, width: area.width, height: area.height - 1 };
    let cursor = render_result_body(frame, body, app, workspace, true);
    // Render header separately last so it stays crisp above the body.
    frame.render_widget(
        Paragraph::new(vec![header_line]).style(Style::default().bg(theme::BG_APP)),
        Rect { x: area.x, y: area.y, width: area.width, height: 1 },
    );
    cursor
}

fn render_result_pane(
    frame: &mut ratatui::Frame<'_>,
    area: Rect,
    app: &App,
    workspace: &MergeWorkspace,
    inline_banners: bool,
    _header_done: bool,
) -> Option<(u16, u16)> {
    if area.width == 0 || area.height == 0 {
        return None;
    }
    let width = area.width as usize;
    let header_bg = match workspace.current_conflict() {
        Some(index) => {
            if workspace.session.conflicts.get(index).is_some_and(|hunk| hunk.is_resolved()) {
                theme::BG_MERGE_RESOLVED
            } else {
                theme::BG_MERGE_CONFLICT
            }
        }
        None => theme::BG_MERGE_RESULT,
    };
    let header = full_width_line(
        vec![Span::styled(
            content_header_text(workspace),
            Style::default().fg(theme::FG_TEXT).bg(header_bg),
        )],
        width,
        header_bg,
    );
    if area.height <= 1 {
        frame.render_widget(
            Paragraph::new(vec![header]).style(Style::default().bg(theme::BG_APP)),
            area,
        );
        return None;
    }
    let body = Rect { x: area.x, y: area.y + 1, width: area.width, height: area.height - 1 };
    let cursor = render_result_body(frame, body, app, workspace, inline_banners);
    frame.render_widget(
        Paragraph::new(vec![header]).style(Style::default().bg(theme::BG_APP)),
        Rect { x: area.x, y: area.y, width: area.width, height: 1 },
    );
    cursor
}

fn render_result_body(
    frame: &mut ratatui::Frame<'_>,
    rect: Rect,
    app: &App,
    workspace: &MergeWorkspace,
    inline_banners: bool,
) -> Option<(u16, u16)> {
    if rect.width == 0 || rect.height == 0 {
        return None;
    }
    let width = rect.width as usize;
    let body_height = rect.height as usize;
    let result_buffer_id = workspace.result_buffer_id;
    let buffer = app.backend.all_bufs().iter().find(|buf| buf.id == result_buffer_id);
    let buffer_lines = buffer.map(|buf| buf.lines.as_slice());
    let fallback = workspace.session.result_lines.as_slice();
    let line_count = buffer_lines.map(|lines| lines.len()).unwrap_or(fallback.len());
    if line_count == 0 {
        let lines = vec![full_width_line(
            vec![Span::styled(
                format!(" (empty result)  {}", workspace.relative),
                Style::default().fg(theme::FG_DIM).bg(theme::BG_MERGE_RESULT),
            )],
            width,
            theme::BG_MERGE_RESULT,
        )];
        frame.render_widget(Paragraph::new(lines).style(Style::default().bg(theme::BG_APP)), rect);
        return None;
    }
    let content_width = width.saturating_sub(MERGE_LINE_GUTTER);
    let insert_cursor_row = (app.mode == Mode::Insert
        && app.backend.active().id == result_buffer_id)
        .then_some(app.backend.cursor_line);
    let mut lines: Vec<Line<'static>> = Vec::with_capacity(body_height);
    let mut cursor = None;
    let mut line_index = workspace.vscroll;
    let mut row_offset = 0usize;
    while row_offset < body_height && line_index < line_count {
        if inline_banners
            && let Some(index) = workspace
                .session
                .conflicts
                .iter()
                .position(|hunk| hunk.result_range.start == line_index)
        {
            let resolved =
                workspace.session.conflicts.get(index).is_some_and(|hunk| hunk.is_resolved());
            let banner_bg =
                if resolved { theme::BG_MERGE_RESOLVED } else { theme::BG_MERGE_CONFLICT };
            lines.push(full_width_line(
                vec![Span::styled(
                    format!("── {} ──", workspace.conflict_banner_text(index)),
                    Style::default().fg(theme::FG_TEXT).bg(banner_bg),
                )],
                width,
                banner_bg,
            ));
            row_offset += 1;
            if row_offset >= body_height {
                break;
            }
        }
        let text_line = buffer_lines
            .and_then(|lines| lines.get(line_index))
            .or_else(|| fallback.get(line_index))
            .map(String::as_str)
            .unwrap_or("");
        let conflict_index = workspace.session.conflict_at_line(line_index);
        let base_bg = match conflict_index {
            Some(index) => {
                if workspace.session.conflicts[index].is_resolved() {
                    theme::BG_MERGE_RESOLVED
                } else {
                    theme::BG_MERGE_CONFLICT
                }
            }
            None => theme::BG_MERGE_RESULT,
        };
        let is_cursor = line_index == workspace.cursor_row;
        let bg =
            if is_cursor && conflict_index.is_none() { theme::BG_CURSOR_LINE } else { base_bg };
        let syntax = syntax_spans_for(app, result_buffer_id, line_index);
        let marker = if is_cursor { '>' } else { ' ' };
        let mut spans = vec![Span::styled(
            format!("{marker}{:>4} │ ", line_index + 1),
            Style::default()
                .fg(if is_cursor { theme::FG_KEY } else { theme::FG_GUTTER_DIM })
                .bg(bg),
        )];
        spans.extend(styled_text_spans(
            text_line,
            syntax,
            None,
            ee_diff::InlineSpanKind::Equal,
            TextStyle {
                base_bg: bg,
                word_bg: bg,
                hscroll: workspace.hscroll,
                content_width,
                tab_width: app.config.tab_width,
            },
        ));
        lines.push(Line::from(clip_and_pad(spans, width, bg)));
        if let Some(cursor_line) = insert_cursor_row
            && cursor_line == line_index
        {
            let display_col =
                byte_col_to_display_col(text_line, app.backend.cursor_col, app.config.tab_width);
            let content_col = display_col.saturating_sub(workspace.hscroll);
            let max_col = width.saturating_sub(MERGE_LINE_GUTTER).saturating_sub(1);
            let x = rect.x + MERGE_LINE_GUTTER.min(width) as u16 + content_col.min(max_col) as u16;
            let y = rect.y + row_offset as u16;
            cursor = Some((
                x.min(rect.right().saturating_sub(1)),
                y.min(rect.bottom().saturating_sub(1)),
            ));
        }
        row_offset += 1;
        line_index += 1;
    }
    while row_offset < body_height {
        lines.push(full_width_line(
            vec![Span::styled("~", Style::default().fg(theme::FG_TILDE).bg(theme::BG_APP))],
            width,
            theme::BG_APP,
        ));
        row_offset += 1;
    }
    frame.render_widget(Paragraph::new(lines).style(Style::default().bg(theme::BG_APP)), rect);
    cursor
}
