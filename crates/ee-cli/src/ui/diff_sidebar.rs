//! Collapsible changed-files sidebar and summary card for diff workspaces.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crate::diff_worker::DiffStatusSnapshot;

use super::diff_common::full_width_line;
use super::*;

/// Sidebar column width when open.
pub(crate) const SIDEBAR_WIDTH: u16 = 30;
/// Smallest resized sidebar width.
pub(crate) const SIDEBAR_MIN_WIDTH: u16 = 16;
/// Largest resized sidebar width (also capped to half the editor width).
pub(crate) const SIDEBAR_MAX_WIDTH: u16 = 60;
/// Minimum content width required to show the sidebar next to diff panes.
pub(crate) const SIDEBAR_MIN_AREA_WIDTH: u16 = 76;
/// Idle interval before the sidebar requests a fresh status snapshot.
pub(crate) const STATUS_REFRESH_INTERVAL: Duration = Duration::from_secs(2);

/// Section a changed file belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum SidebarGroup {
    Conflicts,
    Changed,
    Staged,
    Unstaged,
    Untracked,
}

impl SidebarGroup {
    pub(crate) const fn label(self) -> &'static str {
        match self {
            SidebarGroup::Conflicts => "Conflicts",
            SidebarGroup::Changed => "Changed",
            SidebarGroup::Staged => "Staged",
            SidebarGroup::Unstaged => "Unstaged",
            SidebarGroup::Untracked => "Untracked",
        }
    }
}

/// One rendered changed-file row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SidebarEntry {
    pub(crate) group: SidebarGroup,
    pub(crate) path: PathBuf,
    pub(crate) status: char,
    pub(crate) additions: usize,
    pub(crate) deletions: usize,
    pub(crate) binary: bool,
}

/// Changed-files sidebar state hosted by a diff workspace.
#[derive(Debug, Default)]
pub(crate) struct DiffSidebar {
    pub(crate) open: bool,
    pub(crate) entries: Vec<SidebarEntry>,
    pub(crate) selected: usize,
    pub(crate) branch: Option<String>,
    pub(crate) detached: bool,
    pub(crate) truncated: bool,
    pub(crate) loading: bool,
    pub(crate) loaded_at: Option<Instant>,
}

impl DiffSidebar {
    pub(crate) fn new(open: bool) -> Self {
        Self { open, ..Self::default() }
    }

    /// Rebuilds entries from a worker status snapshot, keeping the selection
    /// anchored to the same `(group, path)` when it still exists.
    pub(crate) fn apply_snapshot(&mut self, snapshot: &DiffStatusSnapshot, revision_diff: bool) {
        let previous = self.selected_entry().map(|entry| (entry.group, entry.path.clone()));
        let mut entries = Vec::new();
        if revision_diff {
            for entry in &snapshot.entries {
                entries.push(SidebarEntry {
                    group: SidebarGroup::Changed,
                    path: entry.path.clone(),
                    status: entry.primary_kind().badge(),
                    additions: entry.total_additions(),
                    deletions: entry.total_deletions(),
                    binary: entry.binary,
                });
            }
        } else {
            for entry in &snapshot.entries {
                if entry.conflicted {
                    entries.push(SidebarEntry {
                        group: SidebarGroup::Conflicts,
                        path: entry.path.clone(),
                        status: 'U',
                        additions: 0,
                        deletions: 0,
                        binary: entry.binary,
                    });
                }
                if let Some(kind) = entry.staged {
                    entries.push(SidebarEntry {
                        group: SidebarGroup::Staged,
                        path: entry.path.clone(),
                        status: kind.badge(),
                        additions: entry.staged_additions,
                        deletions: entry.staged_deletions,
                        binary: entry.binary,
                    });
                }
                if let Some(kind) = entry.unstaged {
                    entries.push(SidebarEntry {
                        group: SidebarGroup::Unstaged,
                        path: entry.path.clone(),
                        status: kind.badge(),
                        additions: entry.unstaged_additions,
                        deletions: entry.unstaged_deletions,
                        binary: entry.binary,
                    });
                }
                if entry.untracked {
                    entries.push(SidebarEntry {
                        group: SidebarGroup::Untracked,
                        path: entry.path.clone(),
                        status: '?',
                        additions: entry.unstaged_additions,
                        deletions: 0,
                        binary: entry.binary,
                    });
                }
            }
        }
        entries.sort_by(|a, b| a.group.cmp(&b.group).then_with(|| a.path.cmp(&b.path)));
        self.entries = entries;
        self.branch = snapshot.branch.clone();
        self.detached = snapshot.detached;
        self.truncated = snapshot.truncated;
        self.loading = false;
        self.loaded_at = Some(Instant::now());
        self.selected = previous
            .and_then(|(group, path)| {
                self.entries.iter().position(|entry| entry.group == group && entry.path == path)
            })
            .unwrap_or_else(|| self.selected.min(self.entries.len().saturating_sub(1)));
    }

    pub(crate) fn selected_entry(&self) -> Option<&SidebarEntry> {
        self.entries.get(self.selected)
    }

    pub(crate) fn select_path(&mut self, path: &Path) {
        if let Some(index) = self.entries.iter().position(|entry| entry.path == path) {
            self.selected = index;
        }
    }

    /// Moves selection to the next/previous entry, returning the new selection.
    pub(crate) fn step(&mut self, forward: bool) -> Option<SidebarEntry> {
        if self.entries.is_empty() {
            return None;
        }
        self.selected = if forward {
            (self.selected + 1) % self.entries.len()
        } else if self.selected == 0 {
            self.entries.len() - 1
        } else {
            self.selected - 1
        };
        self.entries.get(self.selected).cloned()
    }

    pub(crate) fn needs_refresh(&self, now: Instant) -> bool {
        self.loading
            || self
                .loaded_at
                .is_none_or(|loaded| now.duration_since(loaded) >= STATUS_REFRESH_INTERVAL)
    }
}

enum SidebarRow {
    Group(SidebarGroup, usize),
    Entry(usize),
}

fn sidebar_rows(sidebar: &DiffSidebar) -> Vec<SidebarRow> {
    let mut rows = Vec::new();
    let mut index = 0;
    while index < sidebar.entries.len() {
        let group = sidebar.entries[index].group;
        let mut end = index;
        while end < sidebar.entries.len() && sidebar.entries[end].group == group {
            end += 1;
        }
        rows.push(SidebarRow::Group(group, end - index));
        for entry_index in index..end {
            rows.push(SidebarRow::Entry(entry_index));
        }
        index = end;
    }
    rows
}

fn sidebar_top_row(rows: &[SidebarRow], sidebar: &DiffSidebar, visible: usize) -> usize {
    if rows.is_empty() || visible == 0 {
        return 0;
    }
    let selected_row = rows
        .iter()
        .position(|row| matches!(row, SidebarRow::Entry(i) if *i == sidebar.selected))
        .unwrap_or(0);
    let max_top = rows.len().saturating_sub(visible);
    selected_row.saturating_add(1).saturating_sub(visible).min(max_top)
}

/// Maps a terminal cell to a sidebar entry index, matching the rendered row
/// layout (header row, group rows, scrolled visible window).
pub(crate) fn sidebar_entry_at(
    area: Rect,
    sidebar: &DiffSidebar,
    column: u16,
    row: u16,
) -> Option<usize> {
    if area.width == 0 || area.height <= 1 {
        return None;
    }
    if column < area.x || column >= area.right() || row < area.y || row >= area.bottom() {
        return None;
    }
    if row == area.y {
        return None;
    }
    let visible = area.height.saturating_sub(1) as usize;
    let rows = sidebar_rows(sidebar);
    if rows.is_empty() {
        return None;
    }
    let top = sidebar_top_row(&rows, sidebar, visible);
    let offset = (row - area.y - 1) as usize;
    match rows.get(top + offset)? {
        SidebarRow::Entry(index) => Some(*index),
        SidebarRow::Group(_, _) => None,
    }
}

/// Renders the sidebar into `area`.
pub(crate) fn render_sidebar(frame: &mut ratatui::Frame<'_>, area: Rect, sidebar: &DiffSidebar) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let width = area.width as usize;
    let mut lines = Vec::with_capacity(area.height as usize);
    let header = match (&sidebar.branch, sidebar.detached) {
        (Some(branch), false) => branch.clone(),
        (Some(_), true) => String::from("detached"),
        (None, _) => String::from("no branch"),
    };
    lines.push(full_width_line(
        vec![Span::styled(
            format!(" CHANGES  {header}"),
            Style::default().fg(theme::FG_TEXT).bg(theme::BG_DIFF_MOD),
        )],
        width,
        theme::BG_DIFF_MOD,
    ));

    let rows = sidebar_rows(sidebar);
    let visible = area.height.saturating_sub(1) as usize;
    if rows.is_empty() {
        let message = if sidebar.loading { " loading status..." } else { " no changes" };
        lines.push(full_width_line(
            vec![Span::styled(
                message.to_owned(),
                Style::default().fg(theme::FG_DIM).bg(theme::BG_APP),
            )],
            width,
            theme::BG_APP,
        ));
    } else if visible > 0 {
        let top = sidebar_top_row(&rows, sidebar, visible);
        for row in rows.iter().skip(top).take(visible) {
            match row {
                SidebarRow::Group(group, count) => {
                    lines.push(full_width_line(
                        vec![Span::styled(
                            format!(" ▾ {} ({count})", group.label()),
                            Style::default().fg(theme::FG_DIM).bg(theme::BG_CHROME),
                        )],
                        width,
                        theme::BG_CHROME,
                    ));
                }
                SidebarRow::Entry(entry_index) => {
                    let entry = &sidebar.entries[*entry_index];
                    let selected = *entry_index == sidebar.selected;
                    let bg = if selected { theme::BG_SELECTION } else { theme::BG_APP };
                    let base = Style::default()
                        .fg(if selected { theme::FG_TEXT } else { theme::FG_BUFFER })
                        .bg(bg);
                    let marker = if selected { '>' } else { ' ' };
                    let stats = if entry.binary {
                        String::from("bin")
                    } else {
                        format!("+{} -{}", entry.additions, entry.deletions)
                    };
                    let path_text = entry.path.display().to_string();
                    let used = 4 + stats.width() + 1;
                    let max_path = width.saturating_sub(used).max(1);
                    let path_display = truncate_display(&path_text, max_path);
                    let pad = width
                        .saturating_sub(4)
                        .saturating_sub(path_display.width())
                        .saturating_sub(stats.width());
                    let badge_fg = match entry.status {
                        'A' | '?' => theme::FG_SUCCESS,
                        'D' | 'U' => theme::FG_ERROR,
                        'R' | 'T' => theme::FG_INFO,
                        _ => theme::FG_WARNING,
                    };
                    let stats_style = Style::default().fg(theme::FG_DIM).bg(bg);
                    let spans = vec![
                        Span::styled(format!("{marker} "), base),
                        Span::styled(
                            format!("{} ", entry.status),
                            Style::default().fg(badge_fg).bg(bg),
                        ),
                        Span::styled(format!("{path_display}{:pad$}", "", pad = pad), base),
                        Span::styled(stats, stats_style),
                    ];
                    lines.push(full_width_line(spans, width, bg));
                }
            }
        }
        if sidebar.truncated && lines.len() < area.height as usize {
            lines.push(full_width_line(
                vec![Span::styled(
                    String::from(" … status truncated"),
                    Style::default().fg(theme::FG_WARNING).bg(theme::BG_APP),
                )],
                width,
                theme::BG_APP,
            ));
        }
    }
    frame.render_widget(Paragraph::new(lines).style(Style::default().bg(theme::BG_APP)), area);
}

/// Card height required to show `summary` at `width` columns.
pub(crate) fn summary_card_height(width: u16, summary: &str) -> u16 {
    if width == 0 {
        return 0;
    }
    let inner = (width as usize).saturating_sub(4).max(10);
    crate::text::wrap_text(summary, inner).len() as u16
}

/// Draws the summary card at the top of `area`; returns the card height.
pub(crate) fn render_summary_card(
    frame: &mut ratatui::Frame<'_>,
    area: Rect,
    summary: &str,
) -> u16 {
    if area.width == 0 || area.height == 0 {
        return 0;
    }
    let width = area.width as usize;
    let inner = width.saturating_sub(4).max(10);
    let wrapped = crate::text::wrap_text(summary, inner);
    let rows = (wrapped.len() as u16).min(area.height);
    let mut lines: Vec<Line<'static>> = Vec::with_capacity(rows as usize);
    for (index, line) in wrapped.iter().take(rows as usize).enumerate() {
        let prefix = if index == 0 { " ! " } else { "   " };
        let fg = if index == 0 { theme::FG_WARNING } else { theme::FG_TEXT };
        lines.push(full_width_line(
            vec![Span::styled(
                format!("{prefix}{line}"),
                Style::default().fg(fg).bg(theme::BG_DIFF_MOD),
            )],
            width,
            theme::BG_DIFF_MOD,
        ));
    }
    frame.render_widget(
        Paragraph::new(lines).style(Style::default().bg(theme::BG_DIFF_MOD)),
        Rect { x: area.x, y: area.y, width: area.width, height: rows },
    );
    rows
}

fn truncate_display(text: &str, max_width: usize) -> String {
    if text.width() <= max_width {
        return text.to_owned();
    }
    if max_width <= 1 {
        return String::from("…");
    }
    let mut out = String::new();
    let mut width = 0;
    for ch in text.chars() {
        let ch_width = ch.width().unwrap_or(0);
        if width + ch_width + 1 > max_width {
            break;
        }
        out.push(ch);
        width += ch_width;
    }
    out.push('…');
    out
}
