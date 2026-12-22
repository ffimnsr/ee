//! Hover-activated floating panel for LSP, formatter, and language-server
//! progress status contributions.
//!
//! The LSP plugin reports status items keyed `lsp:...` once per view and
//! formatter diagnostics keyed `format:...`. Rendering them inline crowds the
//! status bar with duplicates (one per open view of the same language), so they
//! collapse into a compact right-edge badge. Hovering the badge reveals the
//! deduplicated status rows in a floating panel above the status bar.

use std::collections::BTreeSet;

use super::*;
use crate::plugin_ui::{PluginUiState, is_hover_status_key};

const LSP_BADGE_TEXT: &str = " lsp ";
const LSP_HOVER_TITLE: &str = " lsp ";
const LSP_HOVER_MAX_WIDTH: u16 = 72;
const LSP_HOVER_MAX_HEIGHT: u16 = 12;

/// Compact status-bar badge for active LSP status items.
pub(super) fn lsp_status_badge(state: &PluginUiState) -> Option<Span<'static>> {
    let entries = lsp_entries(state);
    if entries.is_empty() {
        return None;
    }
    let warning = entries.iter().any(|entry| lsp_text_is_warning(entry));
    let style = if warning {
        Style::default().fg(theme::FG_WARNING).bg(theme::BG_STATUS)
    } else {
        Style::default().fg(theme::FG_STATUS_FLAG).bg(theme::BG_STATUS)
    };
    Some(Span::styled(LSP_BADGE_TEXT.to_owned(), style))
}

/// Rectangle occupied by the right-edge LSP badge inside `status_area`.
pub(super) fn lsp_status_badge_rect(status_area: Rect, state: &PluginUiState) -> Option<Rect> {
    if status_area.width == 0 || status_area.height == 0 {
        return None;
    }
    lsp_status_badge(state)?;
    let width = u16::try_from(UnicodeWidthStr::width(LSP_BADGE_TEXT)).ok()?;
    if width == 0 || width > status_area.width {
        return None;
    }
    Some(Rect { x: status_area.right().saturating_sub(width), y: status_area.y, width, height: 1 })
}

/// Styled rows shown in the hover panel, deduplicated and sorted.
pub(super) fn lsp_status_hover_lines(state: &PluginUiState) -> Vec<Line<'static>> {
    lsp_entries(state).iter().map(|entry| lsp_status_line(entry)).collect()
}

fn lsp_status_line(entry: &str) -> Line<'static> {
    let key_style = Style::default().fg(theme::FG_DIM).bg(theme::BG_PICKER);
    let value_style = if lsp_text_is_warning(entry) {
        Style::default().fg(theme::FG_WARNING).bg(theme::BG_PICKER)
    } else {
        Style::default().fg(theme::FG_TEXT).bg(theme::BG_PICKER)
    };
    match entry.split_once(':') {
        Some((label, value)) if !label.is_empty() => {
            let mut spans = vec![Span::styled(format!("{label}:"), key_style)];
            let value = value.trim_start();
            if !value.is_empty() {
                spans.push(Span::styled(format!(" {value}"), value_style));
            }
            Line::from(spans)
        }
        _ => Line::from(Span::styled(entry.to_owned(), value_style)),
    }
}

fn lsp_entries(state: &PluginUiState) -> Vec<String> {
    let mut entries = Vec::new();
    let mut seen = BTreeSet::new();
    for (key, text, _, _) in state.status_items() {
        if !is_hover_status_key(&key) {
            continue;
        }
        let display = status_display_text(&key, &text);
        if display.is_empty() || !seen.insert(display.clone()) {
            continue;
        }
        entries.push(display);
    }
    entries.sort();
    entries
}

fn status_display_text(key: &str, text: &str) -> String {
    let trimmed = text.trim();
    if let Some(rest) = trimmed.strip_prefix("lsp:") {
        return rest.trim().to_owned();
    }
    if let Some(rest) = trimmed.strip_prefix("format:") {
        return format!("format {}", rest.trim_start());
    }
    if let Some(language) = format_key_language(key) {
        return format!("format {language}: {trimmed}");
    }
    if let Some(language) = lsp_key_language(key) {
        return format!("{language}: {trimmed}");
    }
    trimmed.to_owned()
}

fn format_key_language(key: &str) -> Option<&str> {
    let mut parts = key.split(':');
    if parts.next()? != "format" {
        return None;
    }
    let language = parts.next()?;
    (!language.is_empty()).then_some(language)
}

fn lsp_key_language(key: &str) -> Option<&str> {
    let mut parts = key.split(':');
    if parts.next()? != "lsp" {
        return None;
    }
    let language = parts.next()?;
    if language.is_empty() || language.chars().all(|ch| ch.is_ascii_digit()) {
        return None;
    }
    Some(language)
}

fn lsp_text_is_warning(text: &str) -> bool {
    let text = text.to_ascii_lowercase();
    ["failed", "error"].iter().any(|needle| text.contains(needle))
}

/// Compute the floating panel rectangle anchored above the status bar's right
/// edge.
fn lsp_status_hover_rect(screen_area: Rect, status_area: Rect, lines: &[Line<'_>]) -> Option<Rect> {
    if lines.is_empty() || status_area.width == 0 || status_area.height == 0 {
        return None;
    }
    let available_height = status_area.y.saturating_sub(screen_area.y);
    let max_height = available_height.min(LSP_HOVER_MAX_HEIGHT);
    if max_height < 3 {
        return None;
    }
    let max_width = status_area.width.min(screen_area.width).clamp(6, LSP_HOVER_MAX_WIDTH);
    let natural_width =
        lines.iter().map(|line| line.width()).max().unwrap_or(1).saturating_add(4).max(6);
    let width = u16::try_from(natural_width).unwrap_or(max_width).min(max_width);
    let inner_width = usize::from(width.saturating_sub(4)).max(1);
    let wrapped_rows: usize =
        lines.iter().map(|line| line.width().max(1).div_ceil(inner_width)).sum();
    let height =
        u16::try_from(wrapped_rows.saturating_add(2)).unwrap_or(max_height).min(max_height);
    if height < 3 {
        return None;
    }
    let x = status_area.right().saturating_sub(width).max(screen_area.x);
    let y = status_area.y.saturating_sub(height).max(screen_area.y);
    Some(Rect { x, y, width, height })
}

/// Draw the hover-activated LSP status panel when the badge is hovered.
pub(crate) fn render_lsp_status_hover(
    frame: &mut ratatui::Frame<'_>,
    screen_area: Rect,
    status_area: Rect,
    state: &PluginUiState,
) {
    let lines = lsp_status_hover_lines(state);
    let Some(rect) = lsp_status_hover_rect(screen_area, status_area, &lines) else {
        return;
    };
    frame.render_widget(Clear, rect);
    frame.render_widget(
        Paragraph::new(lines)
            .block(
                Block::default()
                    .title(Span::styled(
                        LSP_HOVER_TITLE,
                        Style::default().fg(theme::FG_KEY).bg(theme::BG_PICKER),
                    ))
                    .borders(Borders::ALL)
                    .padding(Padding::new(1, 1, 0, 0))
                    .border_style(Style::default().fg(theme::BORDER_PICKER))
                    .style(Style::default().bg(theme::BG_PICKER)),
            )
            .style(Style::default().fg(theme::FG_TEXT).bg(theme::BG_PICKER))
            .wrap(Wrap { trim: false }),
        rect,
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plugin_ui::PluginUiUpdate;
    use serde_json::json;

    fn state_with(updates: &[serde_json::Value]) -> PluginUiState {
        let mut state = PluginUiState::new();
        for update in updates {
            state
                .apply_ui_update(&PluginUiUpdate::parse(update).expect("update parses"))
                .expect("update applies");
        }
        state
    }

    #[test]
    fn lsp_entries_deduplicate_and_normalize_plugin_text() {
        let state = state_with(&[
            json!({"kind": "status", "key": "lsp:1:routes", "text": "lsp:rust: rust-analyzer"}),
            json!({"kind": "status", "key": "lsp:2:routes", "text": "lsp:rust: rust-analyzer"}),
            json!({"kind": "status", "key": "lsp:markdown:disabled", "text": "lsp:markdown:disabled"}),
            json!({"kind": "status", "key": "lsp:rust:status", "text": "failed to initialize"}),
            json!({"kind": "status", "key": "lsp:rust:progress:Indexing", "text": "Indexing 50 %"}),
            json!({"kind": "status", "key": "format:rust:status", "text": "format:rust: disabled by config"}),
            json!({"kind": "status", "key": "outline.status", "text": "outline: on"}),
        ]);
        let lines =
            lsp_status_hover_lines(&state).iter().map(|line| line.to_string()).collect::<Vec<_>>();
        assert_eq!(
            lines,
            vec![
                String::from("format rust: disabled by config"),
                String::from("markdown: disabled"),
                String::from("rust: Indexing 50 %"),
                String::from("rust: failed to initialize"),
                String::from("rust: rust-analyzer"),
            ]
        );
    }

    #[test]
    fn lsp_badge_rect_stays_on_right_edge_only_with_entries() {
        let status_area = Rect::new(0, 20, 80, 1);
        let empty = PluginUiState::new();
        assert!(lsp_status_badge(&empty).is_none());
        assert!(lsp_status_badge_rect(status_area, &empty).is_none());

        let state = state_with(&[json!({
            "kind": "status",
            "key": "lsp:1:routes",
            "text": "lsp:rust: rust-analyzer"
        })]);
        let rect = lsp_status_badge_rect(status_area, &state).expect("badge rect");
        assert_eq!(rect, Rect::new(75, 20, 5, 1));
    }
}
