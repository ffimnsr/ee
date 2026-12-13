//! Formatted `/keys` table for the agents transcript.
//!
//! One row inventory drives the whole table, so key and action columns stay
//! aligned. Cells wrap inside the border instead of breaking it on narrow
//! panes, and the table width follows the terminal width.

use crate::text::wrap_text;

const MIN_TABLE_WIDTH: usize = 44;
const MAX_TABLE_WIDTH: usize = 96;
const MIN_KEY_WIDTH: usize = 14;
const MAX_KEY_WIDTH: usize = 22;
const MIN_ACTION_WIDTH: usize = 12;

/// Placeholder replaced by the configured fork binding at render time.
const FORK_KEY: &str = "{fork}";

type Row = (&'static str, &'static str);
type Section = (&'static str, &'static [Row]);

const SECTIONS: &[Section] = &[
    (
        "Composer",
        &[
            ("Enter", "send, or queue while the turn runs"),
            ("Alt-Enter / F7", "insert newline"),
            ("Ctrl-U", "clear draft"),
            ("Ctrl-W / Ctrl-H", "delete previous word"),
            ("Ctrl-S / F5", "stash draft"),
            ("Ctrl-O / F6", "restore draft"),
            ("Tab", "slash/@ completion"),
            ("Insert / F2", "open prompt editor"),
        ],
    ),
    (
        "Prompt editor",
        &[
            ("Insert / F2", "accept and close"),
            ("Enter", "insert newline"),
            ("Esc", "cancel and restore the pre-open draft"),
        ],
    ),
    (
        "Transcript",
        &[
            ("↑/↓", "prompt history"),
            ("Ctrl-R", "reverse history search"),
            ("PgUp / PgDn", "scroll transcript"),
            ("Ctrl-PgUp / Ctrl-PgDn", "jump transcript top/bottom"),
            ("Ctrl-Home / Ctrl-End", "jump transcript top/bottom"),
            ("Ctrl-←/→", "select response group"),
            ("Ctrl-↑/↓", "select final response"),
            ("Ctrl-R / Ctrl-Shift-R", "collapse selected response group"),
            ("Ctrl-E", "toggle selected group's tool detail"),
        ],
    ),
    (
        "Session",
        &[
            ("Ctrl-N / Ctrl-P", "next / previous thread"),
            ("Ctrl-T", "thread picker"),
            ("Ctrl-G", "plan modal"),
            ("Ctrl-K", "toggle agents pane/editor"),
            ("Ctrl-Shift-E / F3", "external editor"),
            (FORK_KEY, "fork from selected response"),
            ("/copy", "copy selected final response, else latest"),
        ],
    ),
    (
        "Portable aliases",
        &[
            ("F2", "prompt editor open / accept"),
            ("F3", "external editor"),
            ("F4", "collapse selected response group"),
            ("F5 / F6", "stash / restore draft"),
            ("F7", "insert newline"),
        ],
    ),
];

/// Renders the `/keys` table for `terminal_width` columns.
pub(super) fn render(terminal_width: usize, fork_hint: &str) -> String {
    let table_width = terminal_width.saturating_sub(10).clamp(MIN_TABLE_WIDTH, MAX_TABLE_WIDTH);
    let key_width = table_width.saturating_sub(7).clamp(MIN_KEY_WIDTH, MAX_KEY_WIDTH);
    let action_width = table_width.saturating_sub(key_width + 7).max(MIN_ACTION_WIDTH);

    let mut out = String::from("Agents keys:\n\n");
    push_rule(&mut out, '┌', '┬', '┐', key_width, action_width);
    push_cells(&mut out, "Key", "Action", key_width, action_width);
    push_rule(&mut out, '├', '┼', '┤', key_width, action_width);
    for (index, (section, rows)) in SECTIONS.iter().enumerate() {
        if index > 0 {
            push_rule(&mut out, '├', '┼', '┤', key_width, action_width);
        }
        push_cells(&mut out, &section.to_ascii_uppercase(), "", key_width, action_width);
        for (key, action) in *rows {
            let key = if *key == FORK_KEY { fork_hint } else { key };
            push_row(&mut out, key, action, key_width, action_width);
        }
    }
    push_rule(&mut out, '└', '┴', '┘', key_width, action_width);

    out.push('\n');
    out.push_str("Portable aliases F2-F7 work on Linux and macOS, including\n");
    out.push_str("Terminal.app and legacy tmux. Configure mode=agent bindings\n");
    out.push_str("in [keymap].");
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

    fn boxed_lines(text: &str) -> Vec<&str> {
        text.lines().filter(|line| line.starts_with(['│', '├', '┌', '└'])).collect()
    }

    #[test]
    fn table_stays_aligned_and_untruncated_at_common_widths() {
        for width in [60, 80, 120] {
            let text = render(width, "Ctrl-Alt-F");
            let lines = boxed_lines(&text);
            let expected = lines[0].chars().count();
            assert!(
                lines.iter().all(|line| line.chars().count() == expected),
                "width={width}: table rows must stay aligned\n{text}"
            );
            assert!(!text.contains('…'), "width={width} must not truncate\n{text}");
            assert!(text.contains("copy") && text.contains("latest"), "{text}");
        }
    }

    #[test]
    fn configured_fork_binding_replaces_the_placeholder() {
        let text = render(80, "Ctrl-Alt-F");
        assert!(text.contains("Ctrl-Alt-F"), "{text}");
        assert!(!text.contains("{fork}"), "placeholder must not leak\n{text}");
    }
}
