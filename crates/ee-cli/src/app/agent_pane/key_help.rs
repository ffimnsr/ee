//! `/keys` content for the agents transcript.
//!
//! One row inventory drives the table so key and action columns stay aligned.
//! Layout and wrapping live in [`super::notice_table`], shared with `/status`.

use super::notice_table;

/// Placeholder replaced by the configured fork binding at render time.
const FORK_KEY: &str = "{fork}";

type Row = (&'static str, &'static str);
type Section = (&'static str, &'static [Row]);

const SECTIONS: &[Section] = &[
    (
        "Composer",
        &[
            ("Enter", "send, or queue while the turn runs"),
            ("F8", "prompt queue picker"),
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
            ("Ctrl-Enter", "send and close"),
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
        "Terminal attach",
        &[
            ("Esc / q", "detach read-only attach"),
            ("Ctrl-]", "toggle editable input"),
            ("↑/↓ ←/→", "scroll snapshot"),
        ],
    ),
    (
        "Session",
        &[
            ("Ctrl-> / Ctrl-<", "next / previous thread"),
            ("Ctrl-P", "file picker (cwd)"),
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
            ("F8", "prompt queue"),
        ],
    ),
];

const FOOTER: &[&str] = &[
    "Portable aliases F2-F8 work on Linux and macOS, including",
    "Terminal.app and legacy tmux. Configure mode=agent bindings",
    "in [keymap].",
];

/// Renders the `/keys` table for `terminal_width` columns.
pub(super) fn render(terminal_width: usize, fork_hint: &str) -> String {
    let sections: Vec<(&str, Vec<(String, String)>)> = SECTIONS
        .iter()
        .map(|(section, rows)| {
            let rows = rows
                .iter()
                .map(|(key, action)| {
                    let key = if *key == FORK_KEY { fork_hint } else { key };
                    (key.to_string(), action.to_string())
                })
                .collect();
            (*section, rows)
        })
        .collect();
    notice_table::render("Agents keys", "Key", "Action", &sections, terminal_width, FOOTER)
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
