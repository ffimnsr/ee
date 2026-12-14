//! UI: agents_pane rendering.
use super::*;

/// Selection metadata for one rendered transcript row.
#[cfg(feature = "agents")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TranscriptRowInfo {
    /// Non-selectable chrome: group header, tool row, system notice, spinner.
    Chrome,
    /// Agent message body (Assistant/Thought). `body_start` is the display
    /// column where the message text begins (after timestamp/nick/indent).
    Body { body_start: usize, join: crate::ui::markdown::RowWrap, group: usize },
}

#[cfg(feature = "agents")]
pub(super) fn transcript_lines_with_info(
    item: &crate::app::TranscriptItem,
    width: usize,
    show_tool_detail: bool,
    item_index: usize,
) -> (Vec<Line<'static>>, Vec<TranscriptRowInfo>) {
    use crate::app::{MessageRenderKind, TranscriptItem};
    let width = width.max(8);
    let nick_col = crate::app::AGENTS_NICK_COL_WIDTH;
    let indent = "[HH:MM] ".chars().count() + nick_col + 1;
    let text_width = width.saturating_sub(indent).max(4);
    let mut lines = Vec::new();
    // (rendered row index, body start col, wrap provenance, item index)
    let mut body_rows: Vec<(usize, usize, crate::ui::markdown::RowWrap, usize)> = Vec::new();
    let dim = Style::default().fg(theme::FG_DIM);
    match item {
        TranscriptItem::Message { nick, text, kind, at, .. } => {
            let style = match kind {
                MessageRenderKind::User => Style::default().fg(theme::FG_KEY),
                MessageRenderKind::Assistant => Style::default().fg(theme::FG_TEXT),
                MessageRenderKind::Thought => Style::default()
                    .fg(theme::FG_INFO)
                    .add_modifier(Modifier::ITALIC | Modifier::BOLD),
            };
            let time = fmt_hhmm(*at);
            let nick_display = pad_or_trim(nick, nick_col);
            let wrapped = crate::app::wrap_text(text, text_width);
            match kind {
                MessageRenderKind::Assistant | MessageRenderKind::Thought => {
                    // Assistant replies and agent reasoning are markdown: render
                    // styled, wrapped lines with the same first-line prefix
                    // layout. The accumulated text is re-parsed every frame, so
                    // streaming chunks restyle as soon as their markers close.
                    for (index, (line, join)) in
                        crate::ui::markdown::markdown_message_lines_with_wraps(
                            text, text_width, style,
                        )
                        .into_iter()
                        .enumerate()
                    {
                        let mut spans = Vec::with_capacity(line.spans.len() + 2);
                        if index == 0 {
                            spans.push(Span::styled(format!("[{time}]"), dim));
                            spans.push(Span::raw(" "));
                            spans.push(Span::styled(nick_display.clone(), style));
                            spans.push(Span::styled(" ", dim));
                        } else {
                            spans.push(Span::raw(" ".repeat(indent)));
                        }
                        spans.extend(line.spans);
                        lines.push(Line::from(spans));
                        body_rows.push((lines.len() - 1, indent, join, item_index));
                    }
                }
                MessageRenderKind::User => {
                    for (index, segment) in
                        wrapped.iter().filter(|segment| !segment.trim().is_empty()).enumerate()
                    {
                        if index == 0 {
                            lines.push(Line::from(vec![
                                Span::styled(format!("[{time}]"), dim),
                                Span::raw(" "),
                                Span::styled(nick_display.clone(), style),
                                Span::styled(" ", dim),
                                Span::styled(segment.clone(), style),
                            ]));
                        } else {
                            lines.push(Line::from(vec![
                                Span::raw(" ".repeat(indent)),
                                Span::styled(segment.clone(), style),
                            ]));
                        }
                    }
                }
            }
        }
        TranscriptItem::ToolCall { title, status, detail, at, .. } => {
            let time = fmt_hhmm(*at);
            lines.push(Line::from(vec![
                Span::styled(format!("[{time}]"), dim),
                Span::styled(" * ", Style::default().fg(theme::FG_WARNING)),
                Span::styled(format!("{title} [{status}]"), Style::default().fg(theme::FG_WARNING)),
            ]));
            if show_tool_detail {
                let mut section = ToolDetailSection::Meta;
                for segment in preformatted_rows(detail, text_width) {
                    let trimmed = segment.trim_end();
                    let style = if trimmed == "input:" {
                        section = ToolDetailSection::Input;
                        Style::default().fg(theme::FG_KEY).add_modifier(Modifier::BOLD)
                    } else if trimmed == "output:" {
                        section = ToolDetailSection::Output;
                        Style::default().fg(theme::FG_INFO).add_modifier(Modifier::BOLD)
                    } else {
                        section.style(dim)
                    };
                    lines.push(Line::from(vec![
                        Span::raw(" ".repeat(indent)),
                        Span::styled(segment, style),
                    ]));
                }
            }
        }

        TranscriptItem::Permission { title, preview, at, .. } => {
            // Only the question renders in the chat thread; the user picks a
            // choice in the composer (the bottom prompt section). The full
            // option list is preserved in the transcript export for audit.
            let time = fmt_hhmm(*at);
            lines.push(Line::from(vec![
                Span::styled(format!("[{time}]"), dim),
                Span::styled(" permission: ", Style::default().fg(theme::FG_WARNING)),
                Span::styled(title.clone(), Style::default().fg(theme::FG_TEXT)),
            ]));
            // ee-validated facts (or the alignment/verification note), so the
            // decision is informed by what ee checked, not only agent display
            // text.
            let preview_text = preview.transcript_text();
            let preview_style = match preview {
                crate::app::AgentPermissionPreview::Verified(_) => {
                    Style::default().fg(theme::FG_KEY)
                }
                crate::app::AgentPermissionPreview::Heuristic { .. } => {
                    Style::default().fg(theme::FG_INFO)
                }
                crate::app::AgentPermissionPreview::Unverifiable => dim,
            };
            for segment in crate::app::wrap_text(&preview_text, text_width) {
                lines.push(Line::from(vec![
                    Span::raw(" ".repeat(indent)),
                    Span::styled(segment, preview_style),
                ]));
            }
        }
        TranscriptItem::Elicitation { agent, message, url, url_host, at } => {
            let time = fmt_hhmm(*at);
            lines.push(Line::from(vec![
                Span::styled(format!("[{time}]"), dim),
                Span::styled(" elicitation: ", Style::default().fg(theme::FG_KEY)),
                Span::styled(agent.clone(), Style::default().fg(theme::FG_WARNING)),
                Span::raw(" "),
                Span::styled(message.clone(), Style::default().fg(theme::FG_TEXT)),
            ]));
            if let Some(host) = url_host {
                lines.push(Line::from(vec![
                    Span::raw(" ".repeat(indent)),
                    Span::styled("host: ", dim),
                    Span::styled(host.clone(), Style::default().fg(theme::FG_WARNING)),
                ]));
            }
            if let Some(url) = url {
                for (index, segment) in
                    crate::app::wrap_text(url, text_width).into_iter().enumerate()
                {
                    let mut spans = vec![Span::raw(" ".repeat(indent))];
                    if index == 0 {
                        spans.push(Span::styled("url: ", dim));
                    }
                    spans.push(Span::styled(segment, Style::default().fg(theme::FG_INFO)));
                    lines.push(Line::from(spans));
                }
            }
        }
        TranscriptItem::System { text, .. } => {
            let notice_width = width.saturating_sub(4).max(4);
            for (index, segment) in system_notice_rows(text, notice_width).into_iter().enumerate() {
                let prefix = if index == 0 { "-!- " } else { "    " };
                lines.push(Line::from(vec![Span::styled(prefix, dim), Span::styled(segment, dim)]));
            }
        }
        TranscriptItem::Stderr { text, .. } => {
            lines.push(Line::from(vec![
                Span::styled("-!- [stderr] ", Style::default().fg(theme::FG_WARNING)),
                Span::styled(text.clone(), dim),
            ]));
        }
    }
    let mut info = vec![TranscriptRowInfo::Chrome; lines.len()];
    for (index, body_start, join, group) in body_rows {
        info[index] = TranscriptRowInfo::Body { body_start, join, group };
    }
    (lines, info)
}

/// Splits one system notice into display rows.
///
/// Lines that already fit are kept verbatim so preformatted notices such as the
/// `/keys` table keep their column alignment; only overlong lines fall back to
/// whitespace-collapsing prose wrapping.
#[cfg(feature = "agents")]
fn system_notice_rows(text: &str, width: usize) -> Vec<String> {
    let mut rows = Vec::new();
    for line in text.split('\n') {
        if UnicodeWidthStr::width(line) <= width {
            rows.push(line.to_string());
        } else {
            rows.extend(crate::app::wrap_text(line, width));
        }
    }
    rows
}

/// Preformatted tool-detail rows: JSON indentation is preserved, and overlong
/// lines hard-wrap without collapsing internal spaces.
#[cfg(feature = "agents")]
fn preformatted_rows(text: &str, width: usize) -> Vec<String> {
    let mut rows = Vec::new();
    for line in text.split('\n') {
        if UnicodeWidthStr::width(line) <= width {
            rows.push(line.to_string());
        } else {
            rows.extend(crate::text::wrap_text_hard(line, width));
        }
    }
    rows
}

/// Which tool-detail section the current row belongs to.
#[cfg(feature = "agents")]
#[derive(Clone, Copy)]
enum ToolDetailSection {
    Meta,
    Input,
    Output,
}

#[cfg(feature = "agents")]
impl ToolDetailSection {
    fn style(self, dim: Style) -> Style {
        match self {
            Self::Meta => dim,
            Self::Input => Style::default().fg(theme::FG_KEY),
            Self::Output => Style::default().fg(theme::FG_TEXT),
        }
    }
}

/// Line-only wrapper for renderer unit tests.
#[cfg(test)]
pub(super) fn transcript_lines(
    item: &crate::app::TranscriptItem,
    width: usize,
    show_tool_detail: bool,
) -> Vec<Line<'static>> {
    transcript_lines_with_info(item, width, show_tool_detail, 0).0
}

#[cfg(feature = "agents")]
pub(super) fn agents_composer_height(app: &App, area: Rect) -> u16 {
    session_deletion_confirmation_composer_lines(app)
        .or_else(|| additional_directory_confirmation_composer_lines(app))
        .or_else(|| terminal_stop_confirmation_composer_lines(app))
        .or_else(|| approval_mode_confirmation_composer_lines(app))
        .or_else(|| approval_composer_lines(app, area.width as usize))
        .or_else(|| mode_selection_composer_lines(app, area.width as usize))
        .map(|(lines, _)| lines.len().min(area.height.saturating_sub(2) as usize) as u16)
        .unwrap_or(1)
        .max(1)
}

#[cfg(feature = "agents")]
pub(crate) fn agents_pane_rows(app: &App, area: Rect) -> std::rc::Rc<[Rect]> {
    Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Min(1),
            Constraint::Length(1),
            Constraint::Length(agents_composer_height(app, area)),
        ])
        .split(area)
}

#[cfg(feature = "agents")]
pub(crate) fn agent_transcript_lines(
    app: &App,
    thread: &crate::app::AgentThreadUi,
    width: usize,
) -> Vec<Line<'static>> {
    agent_transcript_lines_with_actions(app, thread, width).0
}

/// Mouse action a rendered transcript row maps to, if any.
#[cfg(feature = "agents")]
#[derive(Clone, PartialEq, Eq)]
pub(crate) enum TranscriptRowAction {
    /// Response-group header row: toggle reasoning and tool collapse (Ctrl-R).
    ToggleCollapse(crate::app::ResponseGroupId),
    /// Tool-call row: toggle this tool's input/output detail only.
    ToggleToolDetail { group: crate::app::ResponseGroupId, tool_call_id: String },
}

/// Rendered transcript plus, for every line, the mouse action it maps to
/// (plain content rows map to `None`). Emitted line-for-line identically to
/// `agent_transcript_lines` so mouse hit-testing shares the same geometry.
#[cfg(feature = "agents")]
pub(crate) fn agent_transcript_lines_with_actions(
    app: &App,
    thread: &crate::app::AgentThreadUi,
    width: usize,
) -> (Vec<Line<'static>>, Vec<Option<TranscriptRowAction>>, Vec<TranscriptRowInfo>) {
    let render = render_agent_transcript(app, thread, width);
    (render.lines, render.row_action_at, render.row_info)
}

/// Visual row where one response group's header or final assistant message starts.
#[cfg(feature = "agents")]
pub(crate) fn agent_transcript_group_header_line(
    app: &App,
    thread: &crate::app::AgentThreadUi,
    width: usize,
    group: crate::app::ResponseGroupId,
) -> Option<usize> {
    render_agent_transcript(app, thread, width).group_header_at.get(&group).copied()
}

/// Visual row where one response group's final assistant message starts.
#[cfg(feature = "agents")]
pub(crate) fn agent_transcript_final_response_line(
    app: &App,
    thread: &crate::app::AgentThreadUi,
    width: usize,
    group: crate::app::ResponseGroupId,
) -> Option<usize> {
    render_agent_transcript(app, thread, width).final_response_at.get(&group).copied()
}

#[cfg(feature = "agents")]
#[derive(Default)]
struct AgentTranscriptRender {
    lines: Vec<Line<'static>>,
    row_info: Vec<TranscriptRowInfo>,
    row_action_at: Vec<Option<TranscriptRowAction>>,
    group_header_at: std::collections::BTreeMap<crate::app::ResponseGroupId, usize>,
    final_response_at: std::collections::BTreeMap<crate::app::ResponseGroupId, usize>,
}

#[cfg(feature = "agents")]
fn render_agent_transcript(
    app: &App,
    thread: &crate::app::AgentThreadUi,
    width: usize,
) -> AgentTranscriptRender {
    let mut lines = Vec::new();
    let mut row_info = Vec::new();
    let mut row_action_at = Vec::new();
    let mut group_header_at = std::collections::BTreeMap::new();
    let mut final_response_at = std::collections::BTreeMap::new();
    let mut rendered_response_groups = std::collections::BTreeSet::new();
    for (item_index, item) in thread.transcript.iter().enumerate() {
        if matches!(item, crate::app::TranscriptItem::Message { text, .. } if text.trim().is_empty())
        {
            continue;
        }
        if !app.agents.show_thoughts
            && matches!(
                item,
                crate::app::TranscriptItem::Message {
                    kind: crate::app::MessageRenderKind::Thought,
                    ..
                }
            )
        {
            continue;
        }
        let response_group = thread.response_group_for_item(item).or_else(|| match item {
            crate::app::TranscriptItem::Message {
                nick,
                kind: crate::app::MessageRenderKind::Assistant,
                response_group: Some(group),
                ..
            } if nick == "rubber-duck" => Some(*group),
            _ => None,
        });
        let final_response_group = match item {
            crate::app::TranscriptItem::Message {
                kind: crate::app::MessageRenderKind::Assistant,
                response_group: Some(group),
                ..
            } => Some(*group),
            _ => None,
        };
        let show_tool_detail = match item {
            crate::app::TranscriptItem::ToolCall { id, response_group, .. } => {
                thread.tool_call_detail_visible(*response_group, id)
            }
            _ => false,
        };
        if let Some(group) = response_group {
            if !thread.transcript_raw && rendered_response_groups.insert(group) {
                let selected = thread.selected_response_group == Some(group);
                let collapsed = thread.collapsed_response_groups.contains(&group);
                let marker = if collapsed { "+" } else { "−" };
                let selected_marker = if selected { "> " } else { "  " };
                let header_title = match item {
                    crate::app::TranscriptItem::Message { nick, .. } if nick == "rubber-duck" => {
                        Some("rubber-duck review")
                    }
                    _ => None,
                };
                let mut header = if let Some(title) = header_title {
                    format!("{selected_marker}[{marker}] {title}")
                } else {
                    let (thoughts, tools) = thread.response_group_counts(group);
                    format!(
                        "{selected_marker}[{marker}] response: {thoughts} reasoning, {tools} tools"
                    )
                };
                if let Some(summary) = thread.response_group_change_summary(group) {
                    header.push_str(&format!(" · {summary}"));
                }
                if let Some(metrics) = thread.turn_metrics.get(&group) {
                    header.push_str(&format!(" · {}", crate::app::turn_metrics_label(metrics)));
                } else if thread.active_response_group == Some(group)
                    && let Some(started) = thread.turn_started_at
                {
                    header.push_str(&format!(
                        " · {}",
                        crate::app::format_duration(started.elapsed())
                    ));
                }
                group_header_at.insert(group, lines.len());
                lines.push(Line::from(Span::styled(header, Style::default().fg(theme::FG_DIM))));
                row_info.push(TranscriptRowInfo::Chrome);
                row_action_at.push(Some(TranscriptRowAction::ToggleCollapse(group)));
            }
            if !thread.transcript_raw && thread.collapsed_response_groups.contains(&group) {
                continue;
            }
        }
        if let Some(group) = final_response_group {
            final_response_at.entry(group).or_insert(lines.len());
        }
        let span_start = lines.len();
        let (item_lines, item_info) =
            transcript_lines_with_info(item, width, show_tool_detail, item_index);
        lines.extend(item_lines);
        row_info.extend(item_info);
        let span_end = lines.len();
        row_action_at.resize(span_end, None);
        if let Some(group) = final_response_group
            && thread.selected_final_response() == Some(group)
        {
            highlight_response_rows(&mut lines[span_start..span_end], width);
        }
        if let crate::app::TranscriptItem::ToolCall { id, response_group, .. } = item {
            // Detail continuation rows belong to the same clickable tool entry.
            for slot in &mut row_action_at[span_start..span_end] {
                *slot = Some(TranscriptRowAction::ToggleToolDetail {
                    group: *response_group,
                    tool_call_id: id.clone(),
                });
            }
        }
    }
    if let Some(crate::app::TranscriptSelection::Range { anchor, cursor }) = thread.selection {
        // Second pass over the finished rows: per-item logic above stays
        // untouched, and the spinner row appended below is never painted.
        super::agents_selection::apply_range_highlight(
            &mut lines,
            &row_info,
            anchor,
            cursor,
            width,
            app.config.tab_width,
        );
    }
    if let Some(line) = thinking_line(thread) {
        lines.push(line);
        row_info.push(TranscriptRowInfo::Chrome);
        row_action_at.push(None);
    }
    AgentTranscriptRender { lines, row_info, row_action_at, group_header_at, final_response_at }
}

/// Paints a selected final response as one full-width row with readable text.
#[cfg(feature = "agents")]
fn highlight_response_rows(lines: &mut [Line<'static>], width: usize) {
    for line in lines {
        line.style = line.style.bg(theme::BG_SELECTION).fg(theme::FG_TEXT);
        for span in &mut line.spans {
            span.style = span.style.bg(theme::BG_SELECTION).fg(theme::FG_TEXT);
        }
        let padding = width.saturating_sub(line.width());
        if padding > 0 {
            line.spans.push(Span::styled(
                " ".repeat(padding),
                Style::default().fg(theme::FG_TEXT).bg(theme::BG_SELECTION),
            ));
        }
    }
}

/// Spinner frames cycled while a turn runs (classic cli-spinners style).
const SPINNER_FRAMES: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];

/// One animated row pinned after the last transcript message while the turn
/// is still working and the final response has not arrived. It vanishes as
/// soon as the thread leaves the running state; the streamed final message
/// then occupies the last row.
fn thinking_line(thread: &crate::app::AgentThreadUi) -> Option<Line<'static>> {
    if thread.state != crate::app::ThreadUiState::Running {
        return None;
    }
    let elapsed = thread.turn_started_at.map(|started| started.elapsed());
    let frame = elapsed
        .map_or(0, |elapsed| (elapsed.as_millis() / 80) % SPINNER_FRAMES.len() as u128)
        as usize;
    let label = match elapsed {
        Some(elapsed) => {
            format!("{} Thinking ({})", SPINNER_FRAMES[frame], crate::app::format_duration(elapsed))
        }
        None => format!("{} Thinking", SPINNER_FRAMES[frame]),
    };
    Some(Line::from(Span::styled(label, Style::default().fg(theme::FG_DIM))))
}

/// Maximum visual-row offset for active agent transcript within `area`.
#[cfg(feature = "agents")]
pub(crate) fn agents_transcript_scroll_max(app: &App, area: Rect) -> usize {
    let Some(active_index) = app.agents.active_thread else {
        return 0;
    };
    let transcript_area = agents_pane_rows(app, area)[0];
    let line_count = agent_transcript_lines(
        app,
        &app.agents.threads[active_index],
        transcript_area.width.saturating_sub(1) as usize,
    )
    .len();
    line_count.saturating_sub(transcript_area.height as usize)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::{MessageRenderKind, TranscriptItem};
    use std::time::SystemTime;

    fn thought_item(text: &str) -> TranscriptItem {
        TranscriptItem::Message {
            nick: String::from("think"),
            text: String::from(text),
            kind: MessageRenderKind::Thought,
            message_id: Some(String::from("th-1")),
            response_group: Some(1),
            at: SystemTime::UNIX_EPOCH,
        }
    }

    #[test]
    fn thoughts_render_markdown_styled_like_assistant_replies() {
        let lines = transcript_lines(&thought_item("**bold** plan\n- step one\n`code`"), 80, false);
        let rendered: Vec<String> = lines.iter().map(|line| line.to_string()).collect();
        let joined = rendered.join("\n");
        assert!(!joined.contains("**"), "markers must be stripped: {joined}");
        assert!(joined.contains("bold"), "bold content survives: {joined}");
        assert!(joined.contains("•"), "bullets render: {joined}");
        assert!(joined.contains("code"), "code content survives: {joined}");

        let bold =
            lines[0].spans.iter().find(|span| span.content.contains("bold")).expect("bold span");
        assert!(
            bold.style.add_modifier.contains(Modifier::ITALIC | Modifier::BOLD),
            "thought text keeps italic+bold styling: {:?}",
            bold.style
        );
    }

    #[test]
    fn unclosed_thought_markers_stay_literal_while_streaming() {
        // Mid-stream chunks leave markers unclosed; they must pass through
        // literally until the closing marker arrives instead of vanishing.
        let lines = transcript_lines(&thought_item("**bo"), 80, false);
        let joined: String =
            lines.iter().map(|line| line.to_string()).collect::<Vec<_>>().join("\n");
        assert!(joined.contains("**bo"), "unclosed marker stays literal: {joined}");
    }
}
