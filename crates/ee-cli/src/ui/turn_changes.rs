//! Floating `/changes` dialog and read-only colored per-file diff overlay.

use super::*;
use crate::app::agent_pane::{TurnChangesDialog, TurnDiffLine, TurnDiffLineKind, TurnDiffOverlay};

pub(super) fn render_turn_changes_overlay(frame: &mut ratatui::Frame<'_>, area: Rect, app: &App) {
    if let Some(diff) = app.agents.turn_changes.diff.as_ref() {
        render_diff_overlay(frame, area, diff);
        return;
    }
    if let Some(dialog) = app.agents.turn_changes.dialog.as_ref() {
        render_changes_dialog(frame, area, dialog);
    }
}

fn popup_rect(area: Rect) -> Option<Rect> {
    if area.width < 24 || area.height < 8 {
        return None;
    }
    let width = ((area.width as f32 * 0.84) as u16).max(36).min(area.width);
    let height = ((area.height as f32 * 0.76) as u16).max(12).min(area.height);
    let x = area.x + area.width.saturating_sub(width) / 2;
    let y = area.y + area.height.saturating_sub(height) / 2;
    Some(Rect::new(x, y, width, height))
}

fn truncate_to_width(text: &str, max_width: usize) -> String {
    if max_width == 0 {
        return String::new();
    }
    if text.width() <= max_width {
        return text.to_string();
    }
    let ellipsis = if max_width >= 3 { "..." } else { "." };
    let limit = max_width.saturating_sub(ellipsis.width());
    let mut out = String::new();
    let mut used = 0usize;
    for ch in text.chars() {
        let width = ch.width().unwrap_or(0);
        if used + width > limit {
            break;
        }
        out.push(ch);
        used += width;
    }
    out.push_str(ellipsis);
    out
}

fn change_color(change: ee_agent_protocol::SessionTurnDiffChange) -> Color {
    use ee_agent_protocol::SessionTurnDiffChange;
    match change {
        SessionTurnDiffChange::Added => theme::FG_SUCCESS,
        SessionTurnDiffChange::Modified => theme::FG_INFO,
        SessionTurnDiffChange::Deleted => theme::FG_ERROR,
    }
}

fn render_changes_dialog(frame: &mut ratatui::Frame<'_>, area: Rect, dialog: &TurnChangesDialog) {
    let Some(rect) = popup_rect(area) else { return };
    frame.render_widget(Clear, rect);
    let block = Block::default()
        .borders(Borders::ALL)
        .title(format!(" turn {} changes — Esc close ", dialog.cache.turn))
        .border_style(Style::default().fg(theme::BORDER_PICKER))
        .style(Style::default().bg(theme::BG_PICKER));
    let inner = block.inner(rect);
    frame.render_widget(block, rect);
    if inner.height < 5 || inner.width < 12 {
        return;
    }
    let rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(1), Constraint::Min(3), Constraint::Length(1)])
        .split(inner);

    let files = &dialog.cache.response.files;
    let position = if files.is_empty() {
        String::from("0/0")
    } else {
        format!("{}/{}", dialog.selected.min(files.len() - 1) + 1, files.len())
    };
    let mut summary = format!(
        " {} files  +{} -{}",
        dialog.cache.file_count, dialog.cache.additions, dialog.cache.deletions
    );
    if dialog.cache.truncated {
        summary.push_str("  (truncated)");
    }
    let header = Line::from(vec![
        Span::styled(
            summary,
            Style::default().fg(theme::FG_TEXT).bg(theme::BG_PICKER).add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            format!("  {position}"),
            Style::default().fg(theme::FG_PICKER_COUNT).bg(theme::BG_PICKER),
        ),
    ]);
    frame.render_widget(Paragraph::new(header), rows[0]);

    let list_block = Block::default()
        .borders(Borders::ALL)
        .title(format!(" Changed files {} ", files.len()))
        .border_style(Style::default().fg(theme::BORDER_PICKER_RESULTS))
        .style(Style::default().bg(theme::BG_PICKER_RESULTS));
    let list_inner = list_block.inner(rows[1]);
    frame.render_widget(list_block, rows[1]);
    if list_inner.width == 0 || list_inner.height == 0 {
        return;
    }
    if files.is_empty() {
        frame.render_widget(
            Paragraph::new("no files changed in this turn")
                .style(Style::default().fg(theme::FG_PICKER_EMPTY).bg(theme::BG_PICKER_RESULTS))
                .alignment(Alignment::Center),
            list_inner,
        );
    } else {
        let height = list_inner.height as usize;
        let selected = dialog.selected.min(files.len() - 1);
        let scroll_off = if selected >= height { selected + 1 - height } else { 0 };
        let row_width = list_inner.width as usize;
        let mut lines = Vec::with_capacity(height);
        for (index, file) in files.iter().enumerate().skip(scroll_off).take(height) {
            let is_selected = index == selected;
            let row_bg = if is_selected {
                theme::BORDER_PICKER
            } else if index % 2 == 0 {
                theme::BG_PICKER_RESULTS
            } else {
                theme::BG_PICKER_ROW_ALT
            };
            let base_style = if is_selected {
                Style::default().fg(theme::FG_INVERTED).bg(row_bg).add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(theme::FG_BUFFER).bg(row_bg)
            };
            let change_style = if is_selected {
                base_style
            } else {
                Style::default()
                    .fg(change_color(file.change))
                    .bg(row_bg)
                    .add_modifier(Modifier::BOLD)
            };
            let stats = if file.binary {
                String::from("binary")
            } else {
                format!("+{} -{}", file.additions, file.deletions)
            };
            let fixed = 3 + 4 + 2 + stats.width() + 1;
            let path_width = row_width.saturating_sub(fixed);
            let path = truncate_to_width(&file.path, path_width);
            let line = Line::from(vec![
                Span::styled(
                    if is_selected { " > " } else { "   " },
                    if is_selected {
                        base_style
                    } else {
                        Style::default().fg(theme::FG_PICKER_INDEX).bg(row_bg)
                    },
                ),
                Span::styled(
                    format!("{index:>3} "),
                    if is_selected {
                        base_style
                    } else {
                        Style::default().fg(theme::FG_PICKER_INDEX).bg(row_bg)
                    },
                ),
                Span::styled(format!("{} ", file.change.marker()), change_style),
                Span::styled(path, base_style),
                Span::styled(format!(" {stats}"), base_style),
            ]);
            lines.push(line);
        }
        frame.render_widget(Paragraph::new(lines), list_inner);
    }

    let footer = if let Some(path) = dialog.loading_patch.as_deref() {
        format!("loading diff: {path}")
    } else if files.is_empty() {
        String::from("Esc close")
    } else {
        String::from("Enter view diff · ↑/↓ select/scroll · Esc close")
    };
    frame.render_widget(
        Paragraph::new(truncate_to_width(&footer, rows[2].width as usize))
            .style(Style::default().fg(theme::FG_PICKER_FOOTER).bg(theme::BG_PICKER)),
        rows[2],
    );
}

fn render_diff_overlay(frame: &mut ratatui::Frame<'_>, area: Rect, diff: &TurnDiffOverlay) {
    let Some(rect) = popup_rect(area) else { return };
    frame.render_widget(Clear, rect);
    let title = format!(
        " diff {} [{}] +{} -{} — read-only · Esc back ",
        truncate_to_width(&diff.path, 48),
        diff.change.marker(),
        diff.additions,
        diff.deletions
    );
    let block = Block::default()
        .borders(Borders::ALL)
        .title(title)
        .border_style(Style::default().fg(theme::BORDER_PICKER))
        .style(Style::default().bg(theme::BG_PICKER));
    let inner = block.inner(rect);
    frame.render_widget(block, rect);
    if inner.height < 4 || inner.width < 12 {
        return;
    }
    let rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(1), Constraint::Min(2), Constraint::Length(1)])
        .split(inner);

    let mut meta = Vec::new();
    meta.push(Span::styled(
        format!(" {} ", diff.change.marker()),
        Style::default()
            .fg(change_color(diff.change))
            .bg(theme::BG_PICKER)
            .add_modifier(Modifier::BOLD),
    ));
    meta.push(Span::styled(
        format!("{} ", diff.change.label()),
        Style::default().fg(theme::FG_PICKER_TITLE).bg(theme::BG_PICKER),
    ));
    meta.push(Span::styled(
        truncate_to_width(&diff.path, rows[0].width.saturating_sub(32) as usize),
        Style::default().fg(theme::FG_TEXT).bg(theme::BG_PICKER),
    ));
    if diff.binary {
        meta.push(Span::styled(
            "  binary",
            Style::default().fg(theme::FG_WARNING).bg(theme::BG_PICKER),
        ));
    }
    if diff.patch_truncated {
        meta.push(Span::styled(
            "  patch truncated",
            Style::default().fg(theme::FG_WARNING).bg(theme::BG_PICKER),
        ));
    }
    frame.render_widget(Paragraph::new(Line::from(meta)), rows[0]);

    let body_block = Block::default()
        .borders(Borders::ALL)
        .title(" diff ")
        .border_style(Style::default().fg(theme::BORDER_PICKER_RESULTS))
        .style(Style::default().bg(theme::BG_PICKER_RESULTS));
    let body_inner = body_block.inner(rows[1]);
    frame.render_widget(body_block, rows[1]);
    let height = body_inner.height as usize;
    if height == 0 || body_inner.width == 0 {
        return;
    }
    let total = diff.lines.len();
    let max_scroll = total.saturating_sub(height);
    let scroll = diff.scroll.min(max_scroll);
    let mut lines = Vec::with_capacity(height);
    for line in diff.lines.iter().skip(scroll).take(height) {
        lines.push(Line::from(Span::styled(line.text.clone(), diff_line_style(line))));
    }
    if lines.is_empty() {
        lines.push(Line::from(Span::styled(
            "no diff content",
            Style::default().fg(theme::FG_PICKER_EMPTY).bg(theme::BG_PICKER_RESULTS),
        )));
    }
    frame.render_widget(Paragraph::new(lines), body_inner);

    let first = if total == 0 { 0 } else { scroll + 1 };
    let last = (scroll + height).min(total);
    let footer = format!("lines {first}-{last} of {total} · ↑/↓ PgUp/PgDn scroll · Esc back");
    frame.render_widget(
        Paragraph::new(truncate_to_width(&footer, rows[2].width as usize))
            .style(Style::default().fg(theme::FG_PICKER_FOOTER).bg(theme::BG_PICKER)),
        rows[2],
    );
}

fn diff_line_style(line: &TurnDiffLine) -> Style {
    let fg = match line.kind {
        TurnDiffLineKind::Header => theme::FG_KEY,
        TurnDiffLineKind::Hunk => theme::FG_INFO,
        TurnDiffLineKind::Add => theme::FG_SUCCESS,
        TurnDiffLineKind::Del => theme::FG_ERROR,
        TurnDiffLineKind::Context => theme::FG_TEXT,
        TurnDiffLineKind::Meta => theme::FG_WARNING,
    };
    Style::default().fg(fg).bg(theme::BG_PICKER_RESULTS)
}
