//! Shared box table for agent transcript notices.
//!
//! `/keys` and `/status` render through this so both keep the same width
//! policy, column alignment, and wrapping behavior on every terminal.

use crate::text::wrap_text;

const MIN_TABLE_WIDTH: usize = 44;
const MAX_TABLE_WIDTH: usize = 96;
const MIN_KEY_WIDTH: usize = 14;
const MAX_KEY_WIDTH: usize = 22;
const MIN_ACTION_WIDTH: usize = 12;

/// Renders a titled table with one header row and named sections. Cells wrap
/// inside their column; the table narrows to the terminal width.
pub(super) fn render(
    title: &str,
    key_header: &str,
    action_header: &str,
    sections: &[(&str, Vec<(String, String)>)],
    terminal_width: usize,
    footer: &[&str],
) -> String {
    let table_width = terminal_width.saturating_sub(10).clamp(MIN_TABLE_WIDTH, MAX_TABLE_WIDTH);
    let key_width = table_width.saturating_sub(7).clamp(MIN_KEY_WIDTH, MAX_KEY_WIDTH);
    let action_width = table_width.saturating_sub(key_width + 7).max(MIN_ACTION_WIDTH);

    let mut out = format!("{title}:\n\n");
    push_rule(&mut out, '┌', '┬', '┐', key_width, action_width);
    push_cells(&mut out, key_header, action_header, key_width, action_width);
    push_rule(&mut out, '├', '┼', '┤', key_width, action_width);
    for (index, (section, rows)) in sections.iter().enumerate() {
        if index > 0 {
            push_rule(&mut out, '├', '┼', '┤', key_width, action_width);
        }
        push_cells(&mut out, &section.to_ascii_uppercase(), "", key_width, action_width);
        for (key, action) in rows {
            push_row(&mut out, key, action, key_width, action_width);
        }
    }
    push_rule(&mut out, '└', '┴', '┘', key_width, action_width);
    if !footer.is_empty() {
        out.push('\n');
        out.push_str(&footer.join("\n"));
    }
    out
}

fn push_rule(out: &mut String, left: char, middle: char, right: char, key: usize, action: usize) {
    out.push(left);
    out.push_str(&"─".repeat(key + 2));
    out.push(middle);
    out.push_str(&"─".repeat(action + 2));
    out.push(right);
    out.push('\n');
}

fn push_cells(out: &mut String, key: &str, action: &str, key_width: usize, action_width: usize) {
    out.push_str("│ ");
    out.push_str(&pad(key, key_width));
    out.push_str(" │ ");
    out.push_str(&pad(action, action_width));
    out.push_str(" │\n");
}

fn push_row(out: &mut String, key: &str, action: &str, key_width: usize, action_width: usize) {
    let key = pad(key, key_width);
    let blank = " ".repeat(key_width);
    for (index, line) in wrap_text(action, action_width).iter().enumerate() {
        out.push_str("│ ");
        out.push_str(if index == 0 { key.as_str() } else { blank.as_str() });
        out.push_str(" │ ");
        out.push_str(&pad(line, action_width));
        out.push_str(" │\n");
    }
}

/// Pads or truncates one cell to exactly `width` display columns.
fn pad(text: &str, width: usize) -> String {
    let length = text.chars().count();
    if length == width {
        return String::from(text);
    }
    if length > width {
        let mut out: String = text.chars().take(width.saturating_sub(1)).collect();
        out.push('…');
        return out;
    }
    let mut out = String::from(text);
    out.push_str(&" ".repeat(width - length));
    out
}

#[cfg(test)]
mod tests {
    use super::render;

    fn rows(sections: &[(&str, Vec<(String, String)>)]) -> String {
        render("Status", "Field", "Value", sections, 80, &["footer"])
    }

    #[test]
    fn rows_stay_aligned_with_wrapped_values() {
        let sections = vec![(
            "Runtime",
            vec![
                (String::from("model"), String::from("deepseek-v4.1-flash")),
                (
                    String::from("description"),
                    String::from("a long value that has to wrap across several rows cleanly"),
                ),
            ],
        )];
        let text = rows(&sections);
        let boxed: Vec<&str> =
            text.lines().filter(|line| line.starts_with(['│', '┌', '├', '└'])).collect();
        let width = boxed[0].chars().count();
        assert!(boxed.iter().all(|line| line.chars().count() == width), "{text}");
        assert!(text.contains("deepseek-v4.1-flash"), "{text}");
        assert!(text.contains("footer"), "{text}");
    }

    #[test]
    fn headers_and_section_labels_render() {
        let text = rows(&[("Session", vec![(String::from("id"), String::from("s1"))])]);
        assert!(text.contains("│ Field"), "{text}");
        assert!(text.contains("│ Value"), "{text}");
        assert!(text.contains("SESSION"), "{text}");
    }
}
