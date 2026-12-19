//! Expanded tool-call detail rendering for the agents transcript.
//!
//! ACP reports tool results in `ToolCallContent` (`content:` in the stored
//! detail). Render that section as the visible `output:` section so the agent
//! pane labels and styles result payloads like raw-output sections.

use std::time::SystemTime;

use unicode_width::UnicodeWidthStr;

use super::super::{Color, Line, Modifier, Span, Style, fmt_hhmm, theme};

/// Hard cap for expanded tool detail rendered into rows. Persisted transcripts
/// from before detail caps may still carry oversized values; never wrap them
/// unbounded on a draw.
const MAX_TOOL_DETAIL_DISPLAY_BYTES: usize = 64 * 1024;

/// Visible label used for ACP `content:` result payloads.
const OUTPUT_LABEL: &str = "output:";

/// Builds the transcript rows for one tool call, including optional detail.
pub(super) fn tool_call_lines(
    title: &str,
    status: &str,
    detail: &str,
    at: SystemTime,
    show_tool_detail: bool,
    indent: usize,
    text_width: usize,
) -> Vec<Line<'static>> {
    let dim = Style::default().fg(theme::FG_DIM);
    let mut lines = Vec::new();
    let time = fmt_hhmm(at);
    lines.push(Line::from(vec![
        Span::styled(format!("[{time}]"), dim),
        Span::styled(" * ", Style::default().fg(theme::FG_WARNING)),
        Span::styled(format!("{title} [{status}]"), Style::default().fg(theme::FG_WARNING)),
    ]));
    if show_tool_detail {
        let detail = bounded_tool_detail(detail);
        append_detail_lines(&mut lines, detail.as_ref(), indent, text_width);
    }
    lines
}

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

fn append_detail_lines(lines: &mut Vec<Line<'static>>, detail: &str, indent: usize, width: usize) {
    let dim = Style::default().fg(theme::FG_DIM);
    let mut section = ToolDetailSection::Meta;
    for raw_line in detail.split('\n') {
        let trimmed = raw_line.trim_end();
        if trimmed == "input:" {
            section = ToolDetailSection::Input;
            push_row(lines, raw_line, indent, width, header_style(theme::FG_KEY));
        } else if trimmed == "output:" {
            section = ToolDetailSection::Output;
            push_row(lines, raw_line, indent, width, header_style(theme::FG_INFO));
        } else if section == ToolDetailSection::Meta
            && let Some(rest) = raw_line.strip_prefix("content:")
        {
            section = ToolDetailSection::Output;
            push_content_row(lines, rest, indent, width);
        } else {
            if section == ToolDetailSection::Output && trimmed.starts_with("locations:") {
                section = ToolDetailSection::Meta;
            }
            push_row(lines, raw_line, indent, width, section.style(dim));
        }
    }
}

fn push_content_row(lines: &mut Vec<Line<'static>>, rest: &str, indent: usize, width: usize) {
    let header_style = header_style(theme::FG_INFO);
    let body_style = ToolDetailSection::Output.style(Style::default().fg(theme::FG_DIM));
    let display = format!("{OUTPUT_LABEL}{rest}");
    for (index, segment) in wrapped_rows(&display, width).into_iter().enumerate() {
        let mut spans = vec![Span::raw(" ".repeat(indent))];
        if index == 0
            && let Some(body) = segment.strip_prefix(OUTPUT_LABEL)
        {
            spans.push(Span::styled(OUTPUT_LABEL, header_style));
            if !body.is_empty() {
                spans.push(Span::styled(body.to_string(), body_style));
            }
        } else {
            spans.push(Span::styled(segment, body_style));
        }
        lines.push(Line::from(spans));
    }
}

fn push_row(lines: &mut Vec<Line<'static>>, row: &str, indent: usize, width: usize, style: Style) {
    for segment in wrapped_rows(row, width) {
        lines.push(Line::from(vec![Span::raw(" ".repeat(indent)), Span::styled(segment, style)]));
    }
}

fn wrapped_rows(line: &str, width: usize) -> Vec<String> {
    if UnicodeWidthStr::width(line) <= width {
        vec![line.to_string()]
    } else {
        crate::text::wrap_text_hard(line, width)
    }
}

fn header_style(color: Color) -> Style {
    Style::default().fg(color).add_modifier(Modifier::BOLD)
}

/// Which tool-detail section the current row belongs to.
#[derive(Clone, Copy, PartialEq, Eq)]
enum ToolDetailSection {
    Meta,
    Input,
    Output,
}

impl ToolDetailSection {
    fn style(self, dim: Style) -> Style {
        match self {
            Self::Meta => dim,
            Self::Input => Style::default().fg(theme::FG_KEY),
            Self::Output => Style::default().fg(theme::FG_TEXT),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn detail_lines(detail: &str, indent: usize, width: usize) -> Vec<Line<'static>> {
        tool_call_lines(
            "Read file",
            "completed",
            detail,
            SystemTime::UNIX_EPOCH,
            true,
            indent,
            width,
        )
    }

    fn row_containing<'a>(lines: &'a [Line<'static>], needle: &str) -> &'a Line<'static> {
        lines
            .iter()
            .find(|line| line.to_string().contains(needle))
            .unwrap_or_else(|| panic!("missing row containing {needle:?}: {lines:#?}"))
    }

    #[test]
    fn content_results_render_as_styled_output_section() {
        let detail = "kind: read\nname: ee_read_text_file\ncontent: first line\nsecond line\nlocations: /w/a.rs\ninput:\n{\"path\":\"/w/a.rs\"}";
        let lines = detail_lines(detail, 2, 80);

        let content_row = row_containing(&lines, "output: first line");
        assert_eq!(content_row.to_string(), "  output: first line");
        let label = content_row
            .spans
            .iter()
            .find(|span| span.content.as_ref() == OUTPUT_LABEL)
            .expect("output label span");
        assert_eq!(label.style.fg, Some(theme::FG_INFO));
        assert!(label.style.add_modifier.contains(Modifier::BOLD));
        let body = content_row
            .spans
            .iter()
            .find(|span| span.content.as_ref() == " first line")
            .expect("output body span");
        assert_eq!(body.style.fg, Some(theme::FG_TEXT));

        let continuation = row_containing(&lines, "second line");
        let continuation_span = continuation
            .spans
            .iter()
            .find(|span| span.content.contains("second line"))
            .expect("continuation span");
        assert_eq!(continuation_span.style.fg, Some(theme::FG_TEXT));

        let locations = row_containing(&lines, "locations: /w/a.rs");
        let locations_span = locations
            .spans
            .iter()
            .find(|span| span.content.contains("locations:"))
            .expect("locations span");
        assert_eq!(locations_span.style.fg, Some(theme::FG_DIM));

        let input_header = row_containing(&lines, "input:");
        let input_label = input_header
            .spans
            .iter()
            .find(|span| span.content.as_ref() == "input:")
            .expect("input label span");
        assert_eq!(input_label.style.fg, Some(theme::FG_KEY));
        assert!(input_label.style.add_modifier.contains(Modifier::BOLD));
        let raw_input = row_containing(&lines, "\"path\"");
        let input_body = raw_input
            .spans
            .iter()
            .find(|span| span.content.contains("\"path\""))
            .expect("input body span");
        assert_eq!(input_body.style.fg, Some(theme::FG_KEY));
    }

    #[test]
    fn hidden_detail_omits_body_rows() {
        let lines = tool_call_lines(
            "Read file",
            "completed",
            "kind: read\ncontent: hidden result",
            SystemTime::UNIX_EPOCH,
            false,
            2,
            80,
        );
        let rendered: String = lines.iter().map(ToString::to_string).collect::<Vec<_>>().join("\n");
        assert!(rendered.contains("Read file [completed]"), "{rendered}");
        assert!(!rendered.contains("hidden result"), "{rendered}");
    }
}
