//! Floating live screen view for one attached PTY terminal.

use super::*;

fn terminal_popup_rect(area: Rect) -> Option<Rect> {
    if area.width < 24 || area.height < 8 {
        return None;
    }
    let width = ((area.width as f32 * 0.92) as u16).max(48).min(area.width);
    let height = ((area.height as f32 * 0.88) as u16).max(12).min(area.height);
    let x = area.x + area.width.saturating_sub(width) / 2;
    let y = area.y + area.height.saturating_sub(height) / 2;
    Some(Rect::new(x, y, width, height))
}

/// PTY content dimensions available inside the attach popup for `area`.
#[cfg(feature = "agents")]
pub(crate) fn terminal_attach_content_size(area: Rect) -> Option<(u16, u16)> {
    let popup = terminal_popup_rect(area)?;
    Some((popup.width.saturating_sub(4), popup.height.saturating_sub(6)))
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

pub(super) fn render_terminal_attach_overlay(
    frame: &mut ratatui::Frame<'_>,
    area: Rect,
    app: &App,
) {
    let Some(view) = app.agents.terminal_attach.view.as_ref() else {
        return;
    };
    let Some(rect) = terminal_popup_rect(area) else {
        return;
    };
    frame.render_widget(Clear, rect);
    let editing = view.editable && !view.unavailable && view.running;
    let title = if editing {
        format!(
            " terminal {} [{}] — editable attach · Ctrl+] read-only ",
            truncate_to_width(&view.terminal_id, 32),
            truncate_to_width(&view.display_name(), 24)
        )
    } else {
        format!(
            " terminal {} [{}] — read-only attach · Esc detach ",
            truncate_to_width(&view.terminal_id, 32),
            truncate_to_width(&view.display_name(), 24)
        )
    };
    let block = Block::default()
        .borders(Borders::ALL)
        .title(title)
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

    let mut status = format!(
        " {} · {} · cursor {},{} · {}x{} · rev {}",
        view.kind,
        view.status_label(),
        view.cursor_row,
        view.cursor_col,
        view.cols,
        view.rows,
        view.revision
    );
    if view.alternate_screen {
        status.push_str(" · alt-screen");
    }
    if editing {
        status.push_str(" · input->PTY (shared with agent)");
    }
    if let Some(note) = view.note.as_deref() {
        status.push_str(" · ");
        status.push_str(note);
    }
    let status_color = if view.unavailable {
        theme::FG_WARNING
    } else if view.running {
        theme::FG_SUCCESS
    } else {
        theme::FG_DIM
    };
    frame.render_widget(
        Paragraph::new(truncate_to_width(&status, rows[0].width as usize))
            .style(Style::default().fg(status_color).bg(theme::BG_PICKER)),
        rows[0],
    );

    let body_block = Block::default()
        .borders(Borders::ALL)
        .title(format!(" screen {}x{} ", view.cols, view.rows))
        .border_style(Style::default().fg(theme::BORDER_PICKER_RESULTS))
        .style(Style::default().bg(theme::BG_PICKER_RESULTS));
    let body_inner = body_block.inner(rows[1]);
    frame.render_widget(body_block, rows[1]);
    if body_inner.width == 0 || body_inner.height == 0 {
        return;
    }
    let lines = view.screen_lines();
    let max_row = lines.len().saturating_sub(body_inner.height as usize);
    let scroll_row = view.scroll_row.min(max_row).min(u16::MAX as usize) as u16;
    let max_col = usize::from(view.cols.saturating_sub(body_inner.width));
    let scroll_col = view.scroll_col.min(max_col).min(u16::MAX as usize) as u16;
    let base_style = Style::default().fg(theme::FG_TEXT).bg(theme::BG_PICKER_RESULTS);
    let screen_lines: Vec<Line<'static>> = lines
        .into_iter()
        .map(|line| Line::from(Span::styled(line.to_owned(), base_style)))
        .collect();
    if screen_lines.is_empty() {
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(
                "no screen output yet",
                Style::default().fg(theme::FG_PICKER_EMPTY).bg(theme::BG_PICKER_RESULTS),
            ))),
            body_inner,
        );
    } else {
        frame.render_widget(
            Paragraph::new(screen_lines).scroll((scroll_row, scroll_col)),
            body_inner,
        );
    }

    let footer = if view.unavailable {
        String::from("read-only · last snapshot · Esc/q detach · ↑/↓ scroll")
    } else if editing {
        String::from(
            "editable · keys/paste → PTY · Ctrl+] lock read-only · Esc/q detach after lock",
        )
    } else if !view.running {
        String::from("read-only · exited · Esc/q detach · ↑/↓ ←/→ scroll")
    } else {
        String::from("read-only · Ctrl+] edit · Esc/q detach · ↑/↓ ←/→ scroll")
    };
    frame.render_widget(
        Paragraph::new(truncate_to_width(&footer, rows[2].width as usize))
            .style(Style::default().fg(theme::FG_PICKER_FOOTER).bg(theme::BG_PICKER)),
        rows[2],
    );
}
