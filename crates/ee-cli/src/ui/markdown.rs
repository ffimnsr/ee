//! Lightweight markdown rendering for assistant chat messages and agent
//! reasoning (thought) blocks.
//!
//! Supports the common chat surface: `# headings`, `> quotes`, `-`/`*`/`+`
//! bullets with `- [ ]`/`- [x]` checkboxes, numbered lists, `---` thematic
//! breaks, fenced code blocks (```` ``` ```` and `~~~`), inline `**bold**`,
//! `*italic*`, `` `code` ``, and `[label](url)` links. Anything unrecognized
//! passes through as plain text so no content ever disappears.

use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use crate::text::wrap_text;
use crate::ui::theme;

/// One rendered source row before width wrapping.
enum Row {
    /// Styled inline content (headings, lists, paragraphs).
    Styled(Vec<Span<'static>>),
    /// Fenced code content: wrapped char-wise so indentation survives.
    Code(String),
}

/// How a rendered row joins the previous row produced by the same source line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RowWrap {
    /// First row of a source line: start a new line.
    Newline,
    /// Paragraph start after one or more blank source lines: keep a blank gap.
    Paragraph,
    /// Word-wrap continuation: join with one space.
    Space,
    /// Hard split inside one token (long code/URL): join with nothing.
    Glue,
    /// Rendered paragraph gap row: carries no text and joins nothing.
    Gap,
}

/// Renders an assistant message as wrapped, styled lines. `base` is the
/// default message style; markdown constructs layer modifiers on top.
#[must_use]
pub(crate) fn markdown_message_lines(text: &str, width: usize, base: Style) -> Vec<Line<'static>> {
    markdown_message_lines_with_wraps(text, width, base).into_iter().map(|(line, _)| line).collect()
}

/// Like [`markdown_message_lines`], but keeps per-row wrap provenance so
/// transcript selection can reflow word-wrapped rows without losing original
/// line breaks.
#[must_use]
pub(crate) fn markdown_message_lines_with_wraps(
    text: &str,
    width: usize,
    base: Style,
) -> Vec<(Line<'static>, RowWrap)> {
    let width = width.max(4);
    let rows = parse_rows(text, base, width);
    let mut lines = Vec::new();
    let mut pending_paragraph = false;
    for row in rows {
        match row {
            Row::Code(code) => {
                let first = if pending_paragraph { RowWrap::Paragraph } else { RowWrap::Newline };
                if pending_paragraph {
                    lines.push((Line::default(), RowWrap::Gap));
                }
                push_wrapped(
                    &mut lines,
                    wrap_code(&code, width, code_style(base)),
                    RowWrap::Glue,
                    first,
                );
                pending_paragraph = false;
            }
            Row::Styled(spans)
                if spans.is_empty() || spans.iter().all(|span| span.content.trim().is_empty()) =>
            {
                // Blank source line: renders one visual gap before the next
                // row, and keeps `RowWrap::Paragraph` so copy inserts a blank
                // logical line there too.
                pending_paragraph = true;
            }
            Row::Styled(spans) => {
                let first = if pending_paragraph { RowWrap::Paragraph } else { RowWrap::Newline };
                if pending_paragraph {
                    lines.push((Line::default(), RowWrap::Gap));
                }
                push_wrapped(&mut lines, wrap_styled(spans, width), RowWrap::Space, first);
                pending_paragraph = false;
            }
        }
    }
    lines
}

fn push_wrapped(
    out: &mut Vec<(Line<'static>, RowWrap)>,
    wrapped: Vec<Line<'static>>,
    continuation: RowWrap,
    first: RowWrap,
) {
    for (index, line) in wrapped.into_iter().enumerate() {
        out.push((line, if index == 0 { first } else { continuation }));
    }
}

fn parse_rows(text: &str, base: Style, width: usize) -> Vec<Row> {
    let lines: Vec<&str> = text.split('\n').collect();
    let mut rows = Vec::new();
    let mut fence: Option<&str> = None;
    let mut index = 0;
    while index < lines.len() {
        let line = lines[index];
        let trimmed = line.trim_start();
        if let Some(marker) = fence {
            if trimmed.starts_with(marker) {
                fence = None;
                rows.push(Row::Styled(vec![Span::styled(line.to_string(), dim(base))]));
            } else {
                rows.push(Row::Code(line.to_string()));
            }
            index += 1;
            continue;
        }
        if let Some(marker) = ["```", "~~~"].iter().find(|marker| trimmed.starts_with(**marker)) {
            fence = Some(marker);
            rows.push(Row::Styled(vec![Span::styled(line.to_string(), dim(base))]));
            index += 1;
            continue;
        }
        if looks_like_table(&lines, index) {
            index += push_table(&lines[index..], base, width, &mut rows);
            continue;
        }
        if trimmed.starts_with('#') {
            let heading = line.trim_start_matches('#').trim_start();
            if !heading.is_empty() {
                rows.push(Row::Styled(vec![Span::styled(
                    heading.to_string(),
                    base.add_modifier(Modifier::BOLD).fg(theme::FG_KEY),
                )]));
                index += 1;
                continue;
            }
        }
        if matches!(trimmed, "---" | "***" | "___") {
            rows.push(Row::Styled(vec![Span::styled(trimmed.to_string(), dim(base))]));
            index += 1;
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix('>') {
            let mut spans = vec![Span::styled("▍ ", dim(base))];
            spans.extend(inline_spans(rest.trim_start(), base));
            rows.push(Row::Styled(spans));
            index += 1;
            continue;
        }
        if let Some((rest, checked)) = checkbox_rest(trimmed) {
            let mut spans = vec![Span::styled(
                if checked { "☑ " } else { "☐ " },
                if checked { base.fg(theme::FG_INFO) } else { dim(base) },
            )];
            spans.extend(inline_spans(rest.trim_start(), base));
            rows.push(Row::Styled(spans));
            index += 1;
            continue;
        }
        if let Some(rest) = bullet_rest(trimmed) {
            let mut spans = vec![Span::styled("• ", base.fg(theme::FG_KEY))];
            spans.extend(inline_spans(rest.trim_start(), base));
            rows.push(Row::Styled(spans));
            index += 1;
            continue;
        }
        if let Some((number, rest)) = numbered_rest(trimmed) {
            let mut spans = vec![Span::styled(format!("{number}. "), base.fg(theme::FG_KEY))];
            spans.extend(inline_spans(rest.trim_start(), base));
            rows.push(Row::Styled(spans));
            index += 1;
            continue;
        }
        rows.push(Row::Styled(inline_spans(line, base)));
        index += 1;
    }
    rows
}

#[derive(Clone, Copy)]
enum ColumnAlign {
    Left,
    Center,
    Right,
}

/// Whether `lines[index]` starts a GitHub-style pipe table: a header row with
/// at least one pipe followed by a delimiter row of dashes and colons.
fn looks_like_table(lines: &[&str], index: usize) -> bool {
    let Some(header) = lines.get(index) else {
        return false;
    };
    let Some(delimiter) = lines.get(index + 1) else {
        return false;
    };
    if !header.contains('|') {
        return false;
    }
    let columns = split_table_row(header).len();
    is_table_delimiter(delimiter, columns)
}

fn is_table_delimiter(line: &str, columns: usize) -> bool {
    let cells: Vec<&str> = split_table_row(line);
    cells.len() == columns
        && cells.iter().all(|cell| {
            let dash = cell.trim_start_matches(':').trim_end_matches(':');
            !dash.is_empty() && dash.chars().all(|ch| ch == '-')
        })
}

fn split_table_row(line: &str) -> Vec<&str> {
    let trimmed = line.trim();
    let trimmed = trimmed.strip_prefix('|').unwrap_or(trimmed);
    let trimmed = trimmed.strip_suffix('|').unwrap_or(trimmed);
    trimmed.split('|').map(str::trim).collect()
}

fn column_align(cell: &str) -> ColumnAlign {
    let cell = cell.trim();
    match (cell.starts_with(':'), cell.ends_with(':')) {
        (true, true) => ColumnAlign::Center,
        (false, true) => ColumnAlign::Right,
        _ => ColumnAlign::Left,
    }
}

/// Renders one pipe table inline, appending its box rows. Returns the number of
/// source lines consumed.
fn push_table(lines: &[&str], base: Style, width: usize, out: &mut Vec<Row>) -> usize {
    let header: Vec<String> =
        split_table_row(lines[0]).into_iter().map(|cell| table_cell_text(cell, base)).collect();
    if header.is_empty() {
        return 0;
    }
    let columns = header.len();
    let aligns: Vec<ColumnAlign> = split_table_row(lines[1])
        .into_iter()
        .map(column_align)
        .chain(std::iter::repeat(ColumnAlign::Left))
        .take(columns)
        .collect();
    let mut body = Vec::new();
    let mut consumed = 2;
    while let Some(line) = lines.get(consumed) {
        let trimmed = line.trim();
        if trimmed.is_empty() || !trimmed.contains('|') {
            break;
        }
        let mut cells: Vec<String> =
            split_table_row(line).into_iter().map(|cell| table_cell_text(cell, base)).collect();
        cells.truncate(columns);
        cells.resize(columns, String::new());
        body.push(cells);
        consumed += 1;
    }

    let widths = table_column_widths(&header, &body, width);
    push_table_rule(out, '┌', '┬', '┐', &widths, base);
    push_table_row(out, &header, &aligns, &widths, base.add_modifier(Modifier::BOLD));
    push_table_rule(out, '├', '┼', '┤', &widths, base);
    for row in &body {
        push_table_row(out, row, &aligns, &widths, base);
    }
    push_table_rule(out, '└', '┴', '┘', &widths, base);
    consumed
}

fn table_cell_text(cell: &str, base: Style) -> String {
    inline_spans(cell, base).iter().map(|span| span.content.as_ref()).collect()
}

const MIN_TABLE_COLUMN: usize = 3;

fn table_column_widths(header: &[String], body: &[Vec<String>], width: usize) -> Vec<usize> {
    let columns = header.len();
    let mut widths = vec![0usize; columns];
    for (index, cell) in header.iter().enumerate() {
        widths[index] = UnicodeWidthStr::width(cell.as_str());
    }
    for row in body {
        for (index, cell) in row.iter().enumerate() {
            widths[index] = widths[index].max(UnicodeWidthStr::width(cell.as_str()));
        }
    }
    let budget = width.saturating_sub(columns * 3 + 1);
    let total: usize = widths.iter().sum();
    if total <= budget || columns == 0 {
        return widths;
    }
    let originals = widths.clone();
    let min_total: usize = widths.iter().map(|column| (*column).min(MIN_TABLE_COLUMN)).sum();
    if min_total >= budget {
        for column in &mut widths {
            *column = (*column).min(MIN_TABLE_COLUMN);
        }
        return widths;
    }

    // Water-fill the columns down together instead of decrementing the widest
    // column once per excess cell (O(excess × columns) on very wide tables).
    // The level search is bounded by usize::BITS, so this is O(columns).
    let max_width = widths.iter().copied().max().unwrap_or(MIN_TABLE_COLUMN);
    let capped_sum = |level: usize| -> usize {
        widths
            .iter()
            .map(|column| {
                if *column <= MIN_TABLE_COLUMN {
                    *column
                } else {
                    (*column).min(level.max(MIN_TABLE_COLUMN))
                }
            })
            .sum()
    };
    let mut low = MIN_TABLE_COLUMN;
    let mut high = max_width;
    while low < high {
        let middle = low + (high - low).div_ceil(2);
        if capped_sum(middle) <= budget {
            low = middle;
        } else {
            high = middle.saturating_sub(1);
        }
    }
    let level = low;
    for column in &mut widths {
        if *column > MIN_TABLE_COLUMN {
            *column = (*column).min(level);
        }
    }
    let mut remaining = budget.saturating_sub(widths.iter().sum::<usize>());
    for (index, column) in widths.iter_mut().enumerate() {
        if remaining == 0 {
            break;
        }
        if originals[index] > level && *column == level {
            *column += 1;
            remaining -= 1;
        }
    }
    widths
}

fn push_table_rule(
    out: &mut Vec<Row>,
    left: char,
    middle: char,
    right: char,
    widths: &[usize],
    base: Style,
) {
    let mut line = String::new();
    line.push(left);
    for (index, width) in widths.iter().enumerate() {
        line.push_str(&"─".repeat(width + 2));
        line.push(if index + 1 == widths.len() { right } else { middle });
    }
    out.push(Row::Styled(vec![Span::styled(line, dim(base))]));
}

fn push_table_row(
    out: &mut Vec<Row>,
    cells: &[String],
    aligns: &[ColumnAlign],
    widths: &[usize],
    style: Style,
) {
    let dim = Style::default().fg(theme::FG_DIM);
    let wrapped: Vec<Vec<String>> = widths
        .iter()
        .enumerate()
        .map(|(index, width)| wrap_text(cells.get(index).map(String::as_str).unwrap_or(""), *width))
        .collect();
    let height = wrapped.iter().map(Vec::len).max().unwrap_or(1).max(1);
    for line_index in 0..height {
        let mut spans = vec![Span::styled("│ ", dim)];
        for (column, width) in widths.iter().enumerate() {
            let text = wrapped[column].get(line_index).map(String::as_str).unwrap_or("");
            spans.push(Span::styled(align_table_cell(text, *width, aligns[column]), style));
            spans.push(Span::styled(if column + 1 == widths.len() { " │" } else { " │ " }, dim));
        }
        out.push(Row::Styled(spans));
    }
}

fn align_table_cell(text: &str, width: usize, align: ColumnAlign) -> String {
    let pad = width.saturating_sub(UnicodeWidthStr::width(text));
    match align {
        ColumnAlign::Left => format!("{text}{}", " ".repeat(pad)),
        ColumnAlign::Right => format!("{}{text}", " ".repeat(pad)),
        ColumnAlign::Center => {
            let left = pad / 2;
            format!("{}{text}{}", " ".repeat(left), " ".repeat(pad - left))
        }
    }
}

/// `- [ ]` / `- [x]` checkbox content and state.
fn checkbox_rest(line: &str) -> Option<(&str, bool)> {
    let rest = line.strip_prefix("- [")?;
    let checked = rest.starts_with('x') || rest.starts_with('X');
    let marker = if checked { 'x' } else { ' ' };
    let after =
        rest.strip_prefix(marker).or_else(|| rest.strip_prefix(if checked { 'X' } else { ' ' }))?;
    let after = after.strip_prefix(']')?;
    Some((after, checked))
}

/// `-` / `*` / `+` bullet content.
fn bullet_rest(line: &str) -> Option<&str> {
    let rest = line
        .strip_prefix("- ")
        .or_else(|| line.strip_prefix("* "))
        .or_else(|| line.strip_prefix("+ "))?;
    (!rest.trim().is_empty()).then_some(rest)
}

/// `1.` / `1)` numbered-list item content.
fn numbered_rest(line: &str) -> Option<(usize, &str)> {
    let digits: String = line.chars().take_while(|c| c.is_ascii_digit()).collect();
    if digits.is_empty() {
        return None;
    }
    let rest = line[digits.len()..]
        .strip_prefix(". ")
        .or_else(|| line[digits.len()..].strip_prefix(") "))?;
    let number = digits.parse::<usize>().ok()?;
    (!rest.trim().is_empty()).then_some((number, rest))
}

/// Parses inline `**bold**`, `*italic*`, `` `code` ``, and `[label](url)`.
/// Returns `(styled, chars_eaten)` relative to `rest`; unmatched markers stay
/// literal.
fn inline_spans(text: &str, base: Style) -> Vec<Span<'static>> {
    fn next_at_or_after(positions: &[usize], cursor: &mut usize, target: usize) -> Option<usize> {
        while let Some(position) = positions.get(*cursor) {
            if *position >= target {
                return Some(*position);
            }
            *cursor += 1;
        }
        None
    }

    fn next_star_pair(positions: &[usize], cursor: &mut usize, target: usize) -> Option<usize> {
        while let Some(position) = positions.get(*cursor) {
            if *position < target {
                *cursor += 1;
                continue;
            }
            if positions.get(*cursor + 1) == Some(&(*position + 1)) {
                return Some(*position);
            }
            *cursor += 1;
        }
        None
    }

    let mut stars = Vec::new();
    let mut ticks = Vec::new();
    let mut closes = Vec::new();
    let mut parens = Vec::new();
    for (byte, character) in text.char_indices() {
        match character {
            '*' => stars.push(byte),
            '`' => ticks.push(byte),
            ']' => closes.push(byte),
            ')' => parens.push(byte),
            _ => {}
        }
    }
    let mut bold_cursor = 0usize;
    let mut italic_cursor = 0usize;
    let mut tick_cursor = 0usize;
    let mut close_cursor = 0usize;
    let mut paren_cursor = 0usize;

    let mut spans = Vec::new();
    let mut plain_start = 0usize;
    let mut position = 0usize;
    while position < text.len() {
        let rest = &text[position..];
        let styled = if rest.starts_with("**") {
            next_star_pair(&stars, &mut bold_cursor, position + 2)
                .map(|end| (position + 2, end, base.add_modifier(Modifier::BOLD), end + 2))
        } else if rest.starts_with('*') {
            next_at_or_after(&stars, &mut italic_cursor, position + 1)
                .map(|end| (position + 1, end, base.add_modifier(Modifier::ITALIC), end + 1))
        } else if rest.starts_with('`') {
            next_at_or_after(&ticks, &mut tick_cursor, position + 1)
                .map(|end| (position + 1, end, code_style(base), end + 1))
        } else if rest.starts_with('[') {
            next_at_or_after(&closes, &mut close_cursor, position + 1).and_then(|close| {
                if text.as_bytes().get(close + 1) != Some(&b'(') {
                    return None;
                }
                next_at_or_after(&parens, &mut paren_cursor, close + 2).map(|end| {
                    (position + 1, close, base.add_modifier(Modifier::UNDERLINED), end + 1)
                })
            })
        } else {
            None
        };
        if let Some((content_start, content_end, style, next_position)) = styled {
            if plain_start < position {
                push_inline_plain(&mut spans, &text[plain_start..position], base);
            }
            if content_start < content_end {
                spans.push(Span::styled(text[content_start..content_end].to_string(), style));
            }
            position = next_position;
            plain_start = position;
            continue;
        }
        let next = rest.chars().next().expect("non-empty rest");
        position += next.len_utf8();
    }
    if plain_start < text.len() {
        push_inline_plain(&mut spans, &text[plain_start..], base);
    }
    spans
}

fn push_inline_plain(spans: &mut Vec<Span<'static>>, text: &str, base: Style) {
    if text.is_empty() {
        return;
    }
    if let Some(last) = spans.last_mut()
        && last.style == base
    {
        last.content.to_mut().push_str(text);
    } else {
        spans.push(Span::styled(text.to_string(), base));
    }
}

// ── Wrapping ────────────────────────────────────────────────────────────────

/// Greedy word wrap that preserves per-token styles. Overlong words (URLs,
/// long identifiers) hard-split at the width boundary.
fn wrap_styled(spans: Vec<Span<'static>>, width: usize) -> Vec<Line<'static>> {
    let total: usize = spans.iter().map(Span::width).sum();
    if total <= width {
        return vec![Line::from(spans)];
    }
    let tokens = word_tokens(spans);
    let mut lines = Vec::new();
    let mut current: Vec<Span<'static>> = Vec::new();
    let mut current_width = 0usize;
    for token in tokens {
        if token.content == " " {
            if current_width == 0 {
                continue;
            }
            if current_width + 1 > width {
                continue;
            }
            current.push(token);
            current_width += 1;
            continue;
        }
        let token_width = token.width();
        if current_width > 0 && current_width + token_width > width {
            trim_trailing_spaces(&mut current, &mut current_width);
            lines.push(Line::from(std::mem::take(&mut current)));
            current_width = 0;
        }
        if token_width > width {
            // Split an overlong token in one linear pass. Recomputing width and
            // copying the remaining string each iteration was quadratic on huge
            // unbroken lines (for example JSON/tool output rendered as a message).
            let style = token.style;
            let content = token.content;
            let mut chunk_start = 0usize;
            let mut chunk_width = 0usize;
            for (byte_index, ch) in content.char_indices() {
                let ch_width = UnicodeWidthChar::width(ch).unwrap_or(0);
                if chunk_width > 0 && chunk_width + ch_width > width {
                    lines.push(Line::from(vec![Span::styled(
                        content[chunk_start..byte_index].to_string(),
                        style,
                    )]));
                    chunk_start = byte_index;
                    chunk_width = 0;
                }
                chunk_width += ch_width;
            }
            let remainder = &content[chunk_start..];
            if !remainder.is_empty() {
                current.push(Span::styled(remainder.to_string(), style));
                current_width = chunk_width;
            }
            continue;
        }
        current.push(token);
        current_width += token_width;
    }
    if !current.is_empty() {
        trim_trailing_spaces(&mut current, &mut current_width);
        lines.push(Line::from(current));
    }
    if lines.is_empty() {
        lines.push(Line::default());
    }
    lines
}

/// Word-wrap breaks can leave the separator space at the end of a row; the
/// next row starts at the word, so the trailing space is a layout artifact.
fn trim_trailing_spaces(spans: &mut Vec<Span<'static>>, width: &mut usize) {
    while spans.last().is_some_and(|span| span.content == " ") {
        spans.pop();
        *width = width.saturating_sub(1);
    }
}

/// Splits spans into word and single-space tokens, each carrying the source
/// span style so styles survive wrapping.
fn word_tokens(spans: Vec<Span<'static>>) -> Vec<Span<'static>> {
    let mut tokens = Vec::new();
    for span in spans {
        let mut word = String::new();
        for ch in span.content.chars() {
            if ch == ' ' {
                if !word.is_empty() {
                    tokens.push(Span::styled(std::mem::take(&mut word), span.style));
                }
                tokens.push(Span::styled(" ".to_string(), span.style));
            } else {
                word.push(ch);
            }
        }
        if !word.is_empty() {
            tokens.push(Span::styled(word, span.style));
        }
    }
    tokens
}

/// Char-wise wrap for fenced code, preserving every space. Trailing newlines
/// render as a final blank line exactly like a plain message would.
fn wrap_code(code: &str, width: usize, style: Style) -> Vec<Line<'static>> {
    let mut lines = Vec::new();
    let mut current = String::new();
    for line in code.split('\n') {
        let mut rest = line;
        loop {
            let mut split_at = None;
            for (count, (byte_index, _)) in rest.char_indices().enumerate() {
                if count == width {
                    split_at = Some(byte_index);
                    break;
                }
            }
            let Some(split_at) = split_at else {
                break;
            };
            lines.push(Line::from(Span::styled(rest[..split_at].to_string(), style)));
            rest = &rest[split_at..];
        }
        if !current.is_empty() {
            current.push('\n');
        }
        current.push_str(rest);
    }
    lines.push(Line::from(Span::styled(current, style)));
    lines
}

fn code_style(base: Style) -> Style {
    base.fg(theme::FG_INFO)
}

fn dim(base: Style) -> Style {
    base.fg(theme::FG_DIM)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plain(text: &str) -> Vec<String> {
        markdown_message_lines(text, 80, Style::default())
            .into_iter()
            .map(|line| line.to_string())
            .collect()
    }

    #[test]
    fn plain_text_passes_through_unchanged() {
        let text = "Hello, this is a simple assistant reply without markdown.";
        assert_eq!(plain(text), vec![text.to_string()]);
    }

    #[test]
    fn blank_lines_render_a_paragraph_gap() {
        let text = "first\n\nsecond";
        assert_eq!(plain(text), vec!["first".to_string(), String::new(), "second".to_string()]);
    }

    #[test]
    fn github_tables_render_aligned_boxes() {
        let text = "| Name | Value |\n|:-----|------:|\n| alpha | 1 |\n| beta | 22 |";
        let lines = plain(text);
        assert!(lines[0].starts_with('┌'), "{lines:?}");
        assert!(lines.iter().any(|line| line.contains("Name") && line.contains("Value")));
        assert!(lines.iter().any(|line| line.contains("alpha")));
        assert!(lines.iter().any(|line| line.contains("beta")));
        let boxed: Vec<&String> =
            lines.iter().filter(|line| line.starts_with(['│', '┌', '├', '└'])).collect();
        assert!(boxed.len() >= 6, "full box with rules: {lines:?}");
        let width = boxed[0].chars().count();
        assert!(
            boxed.iter().all(|line| line.chars().count() == width),
            "table rows must stay aligned: {boxed:?}"
        );
        assert!(lines.last().is_some_and(|line| line.starts_with('└')), "{lines:?}");
    }

    #[test]
    fn single_column_tables_do_not_eat_thematic_rules() {
        let table = plain("| Item |\n|---|\n| one |");
        assert!(table[0].starts_with('┌'), "{table:?}");
        assert!(table.iter().any(|line| line.contains("one")), "{table:?}");

        let rule = plain("prose | with pipe\n---");
        assert_eq!(rule, vec!["prose | with pipe".to_string(), "---".to_string()]);
    }

    #[test]
    fn table_cells_wrap_instead_of_breaking_the_box() {
        let text = "| Key | Description |\n|---|---|\n| F2 | open the floating prompt editor for long input |";
        let lines = markdown_message_lines(text, 40, Style::default());
        let bodies: Vec<String> = lines.iter().map(|line| line.to_string()).collect();
        let boxed: Vec<&String> =
            bodies.iter().filter(|line| line.starts_with(['│', '┌', '├', '└'])).collect();
        let width = boxed[0].chars().count();
        assert!(width <= 40, "table fits the message width: {bodies:?}");
        assert!(
            boxed.iter().all(|line| line.chars().count() == width),
            "wrapped rows keep the border aligned: {bodies:?}"
        );
        assert!(bodies.iter().any(|line| line.contains("editor")), "{bodies:?}");
    }

    #[test]
    fn plain_text_wraps_at_width() {
        let long = "word ".repeat(30);
        let lines = plain(&long);
        assert!(lines.len() > 1);
        for line in lines {
            assert!(line.chars().count() <= 80, "{line:?}");
        }
    }

    #[test]
    fn inline_markdown_is_styled_and_stripped() {
        let lines = markdown_message_lines("**bold** *italic* `code` plain", 80, Style::default());
        let spans = &lines[0].spans;
        assert!(
            spans
                .iter()
                .any(|s| { s.content == "bold" && s.style.add_modifier.contains(Modifier::BOLD) })
        );
        assert!(
            spans.iter().any(|s| {
                s.content == "italic" && s.style.add_modifier.contains(Modifier::ITALIC)
            })
        );
        assert!(spans.iter().any(|s| s.content == "code" && s.style.fg == Some(theme::FG_INFO)));
        assert_eq!(lines[0].to_string(), "bold italic code plain");
    }

    #[test]
    fn headings_lists_quotes_and_rules() {
        let text = "# Title\n> quote\n- one\n- [x] done\n1. step\n---";
        let lines = plain(text);
        assert_eq!(lines[0], "Title");
        assert_eq!(lines[1], "▍ quote");
        assert_eq!(lines[2], "• one");
        assert_eq!(lines[3], "☑ done");
        assert_eq!(lines[4], "1. step");
    }

    #[test]
    fn heading_style_is_bold_and_key_colored() {
        let lines = markdown_message_lines("# Title", 80, Style::default());
        assert_eq!(lines[0].to_string(), "Title");
        let span = &lines[0].spans[0];
        assert!(span.style.add_modifier.contains(Modifier::BOLD));
        assert_eq!(span.style.fg, Some(theme::FG_KEY));
    }

    #[test]
    fn code_fences_preserve_content_and_indentation() {
        let text = "```\n  fn main() {\n    ok();\n  }\n```";
        let lines = markdown_message_lines(text, 80, Style::default());
        let bodies: Vec<String> = lines.iter().map(|line| line.to_string()).collect();
        assert!(bodies.iter().any(|line| line == "  fn main() {"), "{bodies:?}");
        assert!(bodies.iter().any(|line| line == "    ok();"), "{bodies:?}");
        assert_eq!(bodies.first().map(String::as_str), Some("```"));
    }

    #[test]
    fn links_keep_label_and_underline() {
        let lines = markdown_message_lines("[docs](https://example.com)", 80, Style::default());
        assert_eq!(lines[0].to_string(), "docs");
        assert!(
            lines[0]
                .spans
                .iter()
                .any(|s| s.content == "docs"
                    && s.style.add_modifier.contains(Modifier::UNDERLINED))
        );
    }

    #[test]
    fn unmatched_markers_stay_literal() {
        let text = "**unclosed and `stray";
        assert_eq!(plain(text), vec![text.to_string()]);
    }

    #[test]
    fn bold_survives_a_wrap_boundary() {
        // A bold phrase longer than the line width keeps its style across the
        // wrapped continuation line.
        let text = format!("**{}**", "word ".repeat(30).trim_end());
        let lines = markdown_message_lines(&text, 40, Style::default());
        assert!(lines.len() > 1);
        for line in &lines {
            let rendered = line.to_string();
            let words: Vec<&str> = rendered.split_whitespace().filter(|w| !w.is_empty()).collect();
            for word in words {
                let styled = line.spans.iter().any(|s| {
                    s.content.contains(word) && s.style.add_modifier.contains(Modifier::BOLD)
                });
                assert!(styled, "word {word:?} lost its bold style");
            }
        }
    }

    #[test]
    fn long_word_hard_splits_without_exceeding_width() {
        let text = "x".repeat(100);
        let lines = plain(&text);
        assert!(lines.len() >= 2);
        for line in &lines {
            assert!(line.chars().count() <= 80, "{line:?}");
        }
        assert_eq!(lines.concat(), text);
    }
}
