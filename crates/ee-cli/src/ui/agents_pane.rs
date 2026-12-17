//! UI: agents_pane rendering.
use super::agents_transcript::highlight_response_line;
use super::*;

/// Hard cap for expanded tool detail rendered into rows. Persisted transcripts
/// from before detail caps may still carry oversized values; never wrap them
/// unbounded on a draw.
const MAX_TOOL_DETAIL_DISPLAY_BYTES: usize = 64 * 1024;

fn bounded_tool_detail(detail: &str) -> std::borrow::Cow<'_, str> {
    if detail.len() <= MAX_TOOL_DETAIL_DISPLAY_BYTES {
        return std::borrow::Cow::Borrowed(detail);
    }
    let mut end = MAX_TOOL_DETAIL_DISPLAY_BYTES;
    while !detail.is_char_boundary(end) {
        end -= 1;
    }
    let mut text = String::with_capacity(end + 32);
    text.push_str(&detail[..end]);
    text.push_str("\n… [truncated]");
    std::borrow::Cow::Owned(text)
}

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
            match kind {
                MessageRenderKind::Assistant | MessageRenderKind::Thought => {
                    // Assistant replies and agent reasoning are markdown: render
                    // styled, wrapped lines with the same first-line prefix
                    // layout. The transcript cache memoizes each item until its
                    // text or render width changes, so streaming chunks restyle
                    // as soon as their markers close without re-parsing the
                    // whole transcript every frame.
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
                    let wrapped = crate::app::wrap_text(text, text_width);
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
                let detail = bounded_tool_detail(detail);
                let mut section = ToolDetailSection::Meta;
                for segment in preformatted_rows(detail.as_ref(), text_width) {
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
    let base = cached_agent_transcript_render(app, thread, width);
    let (mut lines, row_info, _) = base.full_rows();
    apply_thread_range_highlight(app, thread, &mut lines, &row_info, width, 0);
    if let Some(line) = thinking_line(thread) {
        lines.push(line);
    }
    lines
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
    let base = cached_agent_transcript_render(app, thread, width);
    let (mut lines, mut row_info, mut row_action_at) = base.full_rows();
    apply_thread_range_highlight(app, thread, &mut lines, &row_info, width, 0);
    if let Some(line) = thinking_line(thread) {
        lines.push(line);
        row_info.push(TranscriptRowInfo::Chrome);
        row_action_at.push(None);
    }
    (lines, row_action_at, row_info)
}

/// Cached base render used by selection hit-testing without cloning all rows.
#[cfg(feature = "agents")]
pub(crate) fn agent_transcript_render_for_hit(
    app: &App,
    thread: &crate::app::AgentThreadUi,
    width: usize,
) -> std::rc::Rc<AgentTranscriptRender> {
    cached_agent_transcript_render(app, thread, width)
}

/// Visual row where one response group's header or final assistant message starts.
#[cfg(feature = "agents")]
pub(crate) fn agent_transcript_group_header_line(
    app: &App,
    thread: &crate::app::AgentThreadUi,
    width: usize,
    group: crate::app::ResponseGroupId,
) -> Option<usize> {
    cached_agent_transcript_render(app, thread, width).group_header_at.get(&group).copied()
}

/// Visual row where one response group's final assistant message starts.
#[cfg(feature = "agents")]
pub(crate) fn agent_transcript_final_response_line(
    app: &App,
    thread: &crate::app::AgentThreadUi,
    width: usize,
    group: crate::app::ResponseGroupId,
) -> Option<usize> {
    cached_agent_transcript_render(app, thread, width).final_response_at.get(&group).copied()
}

#[cfg(feature = "agents")]
#[derive(Default)]
pub(crate) struct AgentTranscriptRender {
    pub(crate) width: usize,
    pub(super) segments: Vec<TranscriptSegment>,
    pub(super) row_count: usize,
    pub(super) group_header_at: std::collections::BTreeMap<crate::app::ResponseGroupId, usize>,
    pub(super) final_response_at: std::collections::BTreeMap<crate::app::ResponseGroupId, usize>,
    /// Transcript item index -> segment index for in-place incremental updates.
    pub(super) item_segments: std::collections::BTreeMap<usize, usize>,
    /// Response group -> header segment index for cheap header refreshes.
    pub(super) group_header_segments:
        std::collections::BTreeMap<crate::app::ResponseGroupId, usize>,
    /// Active turn elapsed suffix is formatted at row materialization so a
    /// 100ms clock tick never invalidates the cached transcript render.
    pub(super) active_elapsed: Option<(crate::app::ResponseGroupId, std::time::Instant)>,
}

#[cfg(feature = "agents")]
pub(super) enum TranscriptSegmentKind {
    Header { line: Line<'static>, group: crate::app::ResponseGroupId, rubber_duck: bool },
    Rows { rendered: std::rc::Rc<super::transcript_cache::RenderedItem>, item_index: usize },
}

#[cfg(feature = "agents")]
pub(super) struct TranscriptSegment {
    pub(super) start: usize,
    pub(super) len: usize,
    pub(super) kind: TranscriptSegmentKind,
    pub(super) action: Option<TranscriptRowAction>,
    pub(super) highlight_final: bool,
}

#[cfg(feature = "agents")]
impl AgentTranscriptRender {
    fn segment_at(&self, index: usize) -> Option<(&TranscriptSegment, usize)> {
        if index >= self.row_count {
            return None;
        }
        let position =
            self.segments.partition_point(|segment| segment.start + segment.len <= index);
        let segment = self.segments.get(position)?;
        if index < segment.start || index >= segment.start.saturating_add(segment.len) {
            return None;
        }
        Some((segment, index - segment.start))
    }

    fn header_line(
        &self,
        mut line: Line<'static>,
        group: crate::app::ResponseGroupId,
    ) -> Line<'static> {
        if let Some((active_group, started)) = self.active_elapsed
            && active_group == group
        {
            line.spans.push(Span::styled(
                format!(" · {}", crate::app::format_duration(started.elapsed())),
                Style::default().fg(theme::FG_DIM),
            ));
        }
        line
    }

    pub(crate) fn line_at(&self, index: usize) -> Option<Line<'static>> {
        let (segment, local) = self.segment_at(index)?;
        match &segment.kind {
            TranscriptSegmentKind::Header { line, group, .. } => {
                Some(self.header_line(line.clone(), *group))
            }
            TranscriptSegmentKind::Rows { rendered, .. } => {
                let mut line = rendered.lines.get(local)?.clone();
                if segment.highlight_final {
                    highlight_response_line(&mut line, self.width);
                }
                Some(line)
            }
        }
    }

    pub(crate) fn line_count(&self) -> usize {
        self.row_count
    }

    pub(crate) fn line_width(&self, index: usize) -> Option<usize> {
        let (segment, local) = self.segment_at(index)?;
        match &segment.kind {
            TranscriptSegmentKind::Header { line, group, .. } => {
                Some(self.header_line(line.clone(), *group).width())
            }
            TranscriptSegmentKind::Rows { rendered, .. } => {
                let line = rendered.lines.get(local)?;
                Some(if segment.highlight_final {
                    self.width.max(line.width())
                } else {
                    line.width()
                })
            }
        }
    }

    pub(crate) fn row_info_at(&self, index: usize) -> Option<TranscriptRowInfo> {
        let (segment, local) = self.segment_at(index)?;
        match &segment.kind {
            TranscriptSegmentKind::Header { .. } => Some(TranscriptRowInfo::Chrome),
            TranscriptSegmentKind::Rows { rendered, item_index } => {
                Some(match *rendered.info.get(local)? {
                    TranscriptRowInfo::Chrome => TranscriptRowInfo::Chrome,
                    TranscriptRowInfo::Body { body_start, join, .. } => {
                        TranscriptRowInfo::Body { body_start, join, group: *item_index }
                    }
                })
            }
        }
    }

    pub(crate) fn row_action_at(&self, index: usize) -> Option<TranscriptRowAction> {
        let (segment, _) = self.segment_at(index)?;
        segment.action.clone()
    }

    fn full_rows(
        &self,
    ) -> (Vec<Line<'static>>, Vec<TranscriptRowInfo>, Vec<Option<TranscriptRowAction>>) {
        let mut lines = Vec::with_capacity(self.row_count);
        let mut row_info = Vec::with_capacity(self.row_count);
        let mut actions = Vec::with_capacity(self.row_count);
        for index in 0..self.row_count {
            lines.push(self.line_at(index).unwrap_or_default());
            row_info.push(self.row_info_at(index).unwrap_or(TranscriptRowInfo::Chrome));
            actions.push(self.row_action_at(index));
        }
        (lines, row_info, actions)
    }
}

#[cfg(feature = "agents")]
pub(crate) fn cached_agent_transcript_render(
    app: &App,
    thread: &crate::app::AgentThreadUi,
    width: usize,
) -> std::rc::Rc<AgentTranscriptRender> {
    app.agents.transcript_render_cache.render(app, thread, width)
}

#[cfg(feature = "agents")]
fn apply_thread_range_highlight(
    app: &App,
    thread: &crate::app::AgentThreadUi,
    lines: &mut [Line<'static>],
    row_info: &[TranscriptRowInfo],
    width: usize,
    line_offset: usize,
) {
    if let Some(crate::app::TranscriptSelection::Range { anchor, cursor }) = thread.selection {
        super::agents_selection::apply_range_highlight_window(
            lines,
            row_info,
            anchor,
            cursor,
            width,
            app.config.tab_width,
            line_offset,
        );
    }
}

/// Builds the visible transcript window plus its maximum scroll offset without
/// cloning or re-rendering the rest of a long transcript.
#[cfg(feature = "agents")]
pub(crate) fn agent_transcript_viewport(
    app: &App,
    thread: &crate::app::AgentThreadUi,
    width: usize,
    visible_height: usize,
) -> (Vec<Line<'static>>, usize) {
    let base = cached_agent_transcript_render(app, thread, width);
    let thinking = thinking_line(thread);
    let total_lines = base.row_count + usize::from(thinking.is_some());
    let max_scroll = total_lines.saturating_sub(visible_height);
    let top = if thread.stick_to_bottom { max_scroll } else { thread.scroll.min(max_scroll) };
    let end = top.saturating_add(visible_height).min(total_lines);
    let mut window = Vec::with_capacity(end.saturating_sub(top));
    let mut window_info = Vec::with_capacity(end.saturating_sub(top));
    for index in top..end {
        if index < base.row_count {
            if let Some(line) = base.line_at(index) {
                window.push(line);
                window_info.push(base.row_info_at(index).unwrap_or(TranscriptRowInfo::Chrome));
            }
        } else if let Some(line) = &thinking {
            window.push(line.clone());
            window_info.push(TranscriptRowInfo::Chrome);
        }
    }
    apply_thread_range_highlight(app, thread, &mut window, &window_info, width, top);
    (window, max_scroll)
}

#[cfg(feature = "agents")]
pub(super) fn item_response_group(
    thread: &crate::app::AgentThreadUi,
    item: &crate::app::TranscriptItem,
) -> Option<crate::app::ResponseGroupId> {
    thread.response_group_for_item(item).or_else(|| match item {
        crate::app::TranscriptItem::Message {
            nick,
            kind: crate::app::MessageRenderKind::Assistant,
            response_group: Some(group),
            ..
        } if nick == "rubber-duck" => Some(*group),
        _ => None,
    })
}

#[cfg(feature = "agents")]
pub(super) fn item_final_response_group(
    item: &crate::app::TranscriptItem,
) -> Option<crate::app::ResponseGroupId> {
    match item {
        crate::app::TranscriptItem::Message {
            kind: crate::app::MessageRenderKind::Assistant,
            response_group: Some(group),
            ..
        } => Some(*group),
        _ => None,
    }
}

#[cfg(feature = "agents")]
pub(super) fn item_skipped(app: &App, item: &crate::app::TranscriptItem) -> bool {
    if matches!(item, crate::app::TranscriptItem::Message { text, .. } if text.trim().is_empty()) {
        return true;
    }
    !app.agents.show_thoughts
        && matches!(
            item,
            crate::app::TranscriptItem::Message {
                kind: crate::app::MessageRenderKind::Thought,
                ..
            }
        )
}

#[cfg(feature = "agents")]
pub(super) fn response_group_header_line(
    thread: &crate::app::AgentThreadUi,
    group: crate::app::ResponseGroupId,
    group_meta: Option<&super::transcript_cache::ResponseGroupRenderMeta>,
    rubber_duck: bool,
) -> Line<'static> {
    let selected = thread.selected_response_group == Some(group);
    let collapsed = thread.collapsed_response_groups.contains(&group);
    let marker = if collapsed { "+" } else { "−" };
    let selected_marker = if selected { "> " } else { "  " };
    let mut header = if rubber_duck {
        format!("{selected_marker}[{marker}] rubber-duck review")
    } else {
        let (thoughts, tools) = group_meta.map(|meta| meta.counts()).unwrap_or((0, 0));
        format!("{selected_marker}[{marker}] response: {thoughts} reasoning, {tools} tools")
    };
    if let Some(summary) = group_meta.and_then(|meta| meta.change_summary()) {
        header.push_str(&format!(" · {summary}"));
    }
    if let Some(metrics) = thread.turn_metrics.get(&group) {
        header.push_str(&format!(" · {}", crate::app::turn_metrics_label(metrics)));
    }
    Line::from(Span::styled(header, Style::default().fg(theme::FG_DIM)))
}

#[cfg(feature = "agents")]
pub(super) fn transcript_item_rows(
    thread: &crate::app::AgentThreadUi,
    item: &crate::app::TranscriptItem,
    item_hash: u64,
    width: usize,
    item_cache: &mut super::transcript_cache::ItemRenderCache,
    used_keys: &mut Vec<super::transcript_cache::ItemCacheKey>,
) -> Option<(std::rc::Rc<super::transcript_cache::RenderedItem>, Option<TranscriptRowAction>, bool)>
{
    let show_tool_detail = match item {
        crate::app::TranscriptItem::ToolCall { id, response_group, .. } => {
            thread.tool_call_detail_visible(*response_group, id)
        }
        _ => false,
    };
    let detail_visible =
        matches!(item, crate::app::TranscriptItem::ToolCall { .. }) && show_tool_detail;
    let rendered = item_cache.render_item(width, detail_visible, item_hash, used_keys, || {
        let (lines, info) = transcript_lines_with_info(item, width, show_tool_detail, 0);
        super::transcript_cache::RenderedItem { lines, info }
    });
    if rendered.lines.is_empty() {
        return None;
    }
    let action = match item {
        crate::app::TranscriptItem::ToolCall { id, response_group, .. } => {
            Some(TranscriptRowAction::ToggleToolDetail {
                group: *response_group,
                tool_call_id: id.clone(),
            })
        }
        _ => None,
    };
    let highlight_final = item_final_response_group(item)
        .is_some_and(|group| thread.selected_final_response() == Some(group));
    Some((rendered, action, highlight_final))
}

#[cfg(feature = "agents")]
impl AgentTranscriptRender {
    fn refresh_group_header(
        &mut self,
        thread: &crate::app::AgentThreadUi,
        group: crate::app::ResponseGroupId,
        group_meta: &std::collections::BTreeMap<
            crate::app::ResponseGroupId,
            super::transcript_cache::ResponseGroupRenderMeta,
        >,
    ) {
        let Some(&segment_index) = self.group_header_segments.get(&group) else {
            return;
        };
        let Some(segment) = self.segments.get_mut(segment_index) else {
            return;
        };
        let TranscriptSegmentKind::Header { line, rubber_duck, .. } = &mut segment.kind else {
            return;
        };
        *line = response_group_header_line(thread, group, group_meta.get(&group), *rubber_duck);
    }

    fn shift_rows(&mut self, segment_index: usize, old_end: usize, delta: isize) {
        if delta == 0 {
            return;
        }
        for segment in self.segments.iter_mut().skip(segment_index + 1) {
            segment.start = (segment.start as isize + delta).max(0) as usize;
        }
        for value in self.group_header_at.values_mut() {
            if *value >= old_end {
                *value = (*value as isize + delta).max(0) as usize;
            }
        }
        for value in self.final_response_at.values_mut() {
            if *value >= old_end {
                *value = (*value as isize + delta).max(0) as usize;
            }
        }
        self.row_count = (self.row_count as isize + delta).max(0) as usize;
    }

    pub(super) fn apply_transcript_delta(
        &mut self,
        app: &App,
        thread: &crate::app::AgentThreadUi,
        width: usize,
        delta: super::transcript_cache::TranscriptDelta,
        inputs: super::transcript_cache::TranscriptRenderInputs<'_>,
    ) -> bool {
        let super::transcript_cache::TranscriptRenderInputs {
            item_hashes,
            group_meta,
            item_cache,
            used_keys,
        } = inputs;
        let old_item_group = match delta {
            super::transcript_cache::TranscriptDelta::Item { old_group, .. } => old_group,
            _ => None,
        };
        match delta {
            super::transcript_cache::TranscriptDelta::Appended { old_len } => {
                if old_len > thread.transcript.len() {
                    return false;
                }
                let mut touched_groups = std::collections::BTreeSet::new();
                for index in old_len..thread.transcript.len() {
                    let item = &thread.transcript[index];
                    if item_skipped(app, item) {
                        continue;
                    }
                    let response_group = item_response_group(thread, item);
                    let final_response_group = item_final_response_group(item);
                    if let Some(group) = response_group
                        && !thread.transcript_raw
                        && !self.group_header_segments.contains_key(&group)
                    {
                        let rubber_duck = matches!(
                            item,
                            crate::app::TranscriptItem::Message { nick, .. }
                                if nick == "rubber-duck"
                        );
                        let line = response_group_header_line(
                            thread,
                            group,
                            group_meta.get(&group),
                            rubber_duck,
                        );
                        self.group_header_at.insert(group, self.row_count);
                        let segment_index = self.segments.len();
                        self.group_header_segments.insert(group, segment_index);
                        self.segments.push(TranscriptSegment {
                            start: self.row_count,
                            len: 1,
                            kind: TranscriptSegmentKind::Header { line, group, rubber_duck },
                            action: Some(TranscriptRowAction::ToggleCollapse(group)),
                            highlight_final: false,
                        });
                        self.row_count += 1;
                    } else if let Some(group) = response_group {
                        touched_groups.insert(group);
                    }
                    if !thread.transcript_raw
                        && response_group
                            .is_some_and(|group| thread.collapsed_response_groups.contains(&group))
                    {
                        continue;
                    }
                    if let Some(group) = final_response_group {
                        self.final_response_at.entry(group).or_insert(self.row_count);
                    }
                    let item_hash = item_hashes.get(index).copied().unwrap_or_default();
                    if let Some((rendered, action, highlight_final)) =
                        transcript_item_rows(thread, item, item_hash, width, item_cache, used_keys)
                    {
                        let len = rendered.lines.len();
                        let segment_index = self.segments.len();
                        self.item_segments.insert(index, segment_index);
                        self.segments.push(TranscriptSegment {
                            start: self.row_count,
                            len,
                            kind: TranscriptSegmentKind::Rows { rendered, item_index: index },
                            action,
                            highlight_final,
                        });
                        self.row_count += len;
                    }
                }
                for group in touched_groups {
                    self.refresh_group_header(thread, group, group_meta);
                }
                true
            }
            super::transcript_cache::TranscriptDelta::Item { index, .. } => {
                let Some(item) = thread.transcript.get(index) else {
                    return false;
                };
                let response_group = item_response_group(thread, item);
                let final_response_group = item_final_response_group(item);
                let old_segment = self.item_segments.get(&index).copied();
                let collapsed = !thread.transcript_raw
                    && response_group
                        .is_some_and(|group| thread.collapsed_response_groups.contains(&group));
                if item_skipped(app, item) || collapsed {
                    if old_segment.is_some() {
                        return false;
                    }
                    if let Some(group) = response_group {
                        self.refresh_group_header(thread, group, group_meta);
                    }
                    return true;
                }
                let Some(segment_index) = old_segment else {
                    return false;
                };
                if let Some(group) = response_group
                    && !thread.transcript_raw
                    && !self.group_header_segments.contains_key(&group)
                {
                    return false;
                }
                let item_hash = item_hashes.get(index).copied().unwrap_or_default();
                let Some((rendered, action, highlight_final)) =
                    transcript_item_rows(thread, item, item_hash, width, item_cache, used_keys)
                else {
                    return false;
                };
                let new_len = rendered.lines.len();
                let Some(segment) = self.segments.get(segment_index) else {
                    return false;
                };
                let old_len = segment.len;
                let start = segment.start;
                let old_end = start + old_len;
                let segment = &mut self.segments[segment_index];
                segment.len = new_len;
                segment.kind = TranscriptSegmentKind::Rows { rendered, item_index: index };
                segment.action = action;
                segment.highlight_final = highlight_final;
                let row_delta = new_len as isize - old_len as isize;
                self.shift_rows(segment_index, old_end, row_delta);
                if let Some(group) = final_response_group {
                    self.final_response_at.entry(group).or_insert(start);
                }
                if let Some(group) = response_group {
                    self.refresh_group_header(thread, group, group_meta);
                }
                if let Some(old_group) = old_item_group
                    && Some(old_group) != response_group
                {
                    self.refresh_group_header(thread, old_group, group_meta);
                }
                true
            }
            super::transcript_cache::TranscriptDelta::Unchanged
            | super::transcript_cache::TranscriptDelta::Rebuilt => true,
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
    let thread = &app.agents.threads[active_index];
    let base = cached_agent_transcript_render(
        app,
        thread,
        transcript_area.width.saturating_sub(1) as usize,
    );
    let line_count = base.row_count + usize::from(thinking_line(thread).is_some());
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
