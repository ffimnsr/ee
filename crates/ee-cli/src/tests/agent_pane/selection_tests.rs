//! Agent pane mouse text-selection tests: drag ranges, click/drag split,
//! render painting, copy, and range invalidation.

use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};
use ratatui::layout::Rect;

use super::*;

const PANE: Rect = Rect { x: 0, y: 0, width: 80, height: 20 };

fn mouse(app: &mut App, kind: MouseEventKind, x: u16, y: u16) {
    app.handle_mouse_event_in_area(
        MouseEvent { kind, column: x, row: y, modifiers: KeyModifiers::NONE },
        PANE,
    );
}

fn drag(app: &mut App, from: (u16, u16), to: (u16, u16)) {
    mouse(app, MouseEventKind::Down(MouseButton::Left), from.0, from.1);
    mouse(app, MouseEventKind::Drag(MouseButton::Left), to.0, to.1);
    mouse(app, MouseEventKind::Up(MouseButton::Left), to.0, to.1);
}

fn transcript_pane(app: &App) -> Rect {
    crate::ui::agents_pane::agents_pane_rows(app, PANE)[0]
}

fn transcript_lines(app: &App) -> Vec<ratatui::text::Line<'static>> {
    let area = transcript_pane(app);
    crate::ui::agents_pane::agent_transcript_lines(
        app,
        &app.agents.threads[0],
        usize::from(area.width.saturating_sub(1)),
    )
}

/// Screen row for a rendered transcript line, mirroring the renderer window.
fn row_for_line(app: &App, line_index: usize) -> u16 {
    let area = transcript_pane(app);
    let lines = transcript_lines(app);
    let visible = usize::from(area.height);
    let max_scroll = lines.len().saturating_sub(visible);
    let thread = &app.agents.threads[0];
    let top = if thread.stick_to_bottom { max_scroll } else { thread.scroll.min(max_scroll) };
    let padding = visible.saturating_sub(lines.len().saturating_sub(top));
    area.y + u16::try_from(line_index + padding - top).expect("row fits the test pane")
}

fn line_index_containing(app: &App, needle: &str) -> usize {
    transcript_lines(app)
        .iter()
        .position(|line| line.to_string().contains(needle))
        .unwrap_or_else(|| panic!("no rendered line contains {needle:?}"))
}

fn chars_before(app: &App, needle: &str) -> u16 {
    let line = transcript_lines(app)
        .into_iter()
        .find(|line| line.to_string().contains(needle))
        .expect("rendered line");
    u16::try_from(line.to_string().find(needle).expect("needle column")).expect("column fits")
}

fn push_assistant(app: &mut App, text: &str, group: Option<u64>) {
    app.agents.threads[0].transcript.push(TranscriptItem::Message {
        nick: String::from("agent"),
        text: String::from(text),
        kind: MessageRenderKind::Assistant,
        message_id: None,
        response_group: group,
        at: SystemTime::now(),
    });
}

fn span_painted(app: &App, needle: &str) -> bool {
    transcript_lines(app).iter().any(|line| {
        line.spans.iter().any(|span| {
            span.content.contains(needle) && span.style.bg == Some(crate::ui::theme::BG_SELECTION)
        })
    })
}

#[test]
fn drag_paints_only_covered_cells() {
    let (mut app, _temp, _fake) = fake_agents_app(base_script());
    open_pane_and_wait_ready(&mut app);
    push_assistant(&mut app, "hello world", Some(1));

    let line = line_index_containing(&app, "hello world");
    let y = row_for_line(&app, line);
    let start = chars_before(&app, "hello");
    let end = start + 4; // inclusive: "hello"

    drag(&mut app, (start, y), (end, y));

    let (anchor, cursor) = app.agents.threads[0].selection_range().expect("range selected");
    assert_eq!(anchor.line, line);
    assert_eq!(cursor.line, line);
    assert_eq!(anchor.col, start);
    assert_eq!(cursor.col, end);
    assert!(span_painted(&app, "hello"), "covered cells are highlighted");
    assert!(!span_painted(&app, "world"), "cells outside the range stay unpainted");
    assert!(!span_painted(&app, "["), "timestamp chrome is never highlighted");
    assert!(!span_painted(&app, "agent"), "nick chrome is never highlighted");
}

#[test]
fn multi_row_drag_paints_middle_rows() {
    let (mut app, _temp, _fake) = fake_agents_app(base_script());
    open_pane_and_wait_ready(&mut app);
    app.agents.threads[0].transcript.push(TranscriptItem::Message {
        nick: String::from("agent"),
        text: String::from("alpha\nbravo\ncharlie"),
        kind: MessageRenderKind::Assistant,
        message_id: None,
        response_group: Some(1),
        at: SystemTime::now(),
    });

    let alpha_line = line_index_containing(&app, "alpha");
    let bravo_line = line_index_containing(&app, "bravo");
    let charlie_line = line_index_containing(&app, "charlie");
    assert!(alpha_line < bravo_line && bravo_line < charlie_line);

    let from = (chars_before(&app, "alpha"), row_for_line(&app, alpha_line));
    let to = (
        chars_before(&app, "charlie") + 6, // inclusive end of "charlie"
        row_for_line(&app, charlie_line),
    );
    drag(&mut app, from, to);

    assert!(span_painted(&app, "alpha"));
    assert!(span_painted(&app, "bravo"), "middle row fully covered");
    assert!(span_painted(&app, "charlie"));
}

#[test]
fn click_still_toggles_collapse_and_drag_does_not() {
    let (mut app, _temp, _fake) = fake_agents_app(base_script());
    open_pane_and_wait_ready(&mut app);
    for (nick, text, kind) in [
        (String::from("fake"), String::from("answer"), MessageRenderKind::Assistant),
        (String::from("think"), String::from("hmm"), MessageRenderKind::Thought),
    ] {
        app.agents.threads[0].transcript.push(TranscriptItem::Message {
            nick,
            text,
            kind,
            message_id: None,
            response_group: Some(1),
            at: SystemTime::now(),
        });
    }

    fn header_cell(app: &App) -> (u16, u16) {
        let line = line_index_containing(app, "response:");
        (chars_before(app, "["), row_for_line(app, line))
    }

    // A click (down + up, no movement) keeps the pre-selection behavior.
    let (header_x, header_y) = header_cell(&app);
    mouse(&mut app, MouseEventKind::Down(MouseButton::Left), header_x, header_y);
    mouse(&mut app, MouseEventKind::Up(MouseButton::Left), header_x, header_y);
    assert!(app.agents.threads[0].collapsed_response_groups.contains(&1));
    assert_eq!(app.agents.threads[0].selection, None, "click does not leave a range");

    // Expand again, then drag from the header: no toggle, range retained.
    let (header_x, header_y) = header_cell(&app);
    mouse(&mut app, MouseEventKind::Down(MouseButton::Left), header_x, header_y);
    mouse(&mut app, MouseEventKind::Up(MouseButton::Left), header_x, header_y);
    assert!(!app.agents.threads[0].collapsed_response_groups.contains(&1));

    let (header_x, header_y) = header_cell(&app);
    let end_y = row_for_line(&app, line_index_containing(&app, "hmm"));
    drag(&mut app, (header_x, header_y), (header_x + 3, end_y));
    assert!(
        !app.agents.threads[0].collapsed_response_groups.contains(&1),
        "dragging from a header must not toggle collapse"
    );
    assert!(app.agents.threads[0].selection_range().is_some());
}

#[test]
fn up_on_another_cell_without_drag_extends_range() {
    let (mut app, _temp, _fake) = fake_agents_app(base_script());
    open_pane_and_wait_ready(&mut app);
    for (nick, text, kind) in [
        (String::from("fake"), String::from("answer"), MessageRenderKind::Assistant),
        (String::from("think"), String::from("hmm"), MessageRenderKind::Thought),
    ] {
        app.agents.threads[0].transcript.push(TranscriptItem::Message {
            nick,
            text,
            kind,
            message_id: None,
            response_group: Some(1),
            at: SystemTime::now(),
        });
    }

    let header_line = line_index_containing(&app, "response:");
    let thought_line = line_index_containing(&app, "hmm");
    let header = (chars_before(&app, "["), row_for_line(&app, header_line));
    let thought = (chars_before(&app, "hmm"), row_for_line(&app, thought_line));

    // Release arrives on a different cell without intermediate Drag events:
    // treat it as a drag, never as a click on the release row.
    mouse(&mut app, MouseEventKind::Down(MouseButton::Left), header.0, header.1);
    mouse(&mut app, MouseEventKind::Up(MouseButton::Left), thought.0, thought.1);

    assert!(
        !app.agents.threads[0].collapsed_response_groups.contains(&1),
        "releasing on another row must not toggle its action"
    );
    let (_, cursor) = app.agents.threads[0].selection_range().expect("range kept");
    assert_eq!(cursor.line, thought_line);
}

#[test]
fn click_on_empty_padding_clears_range() {
    let (mut app, _temp, _fake) = fake_agents_app(base_script());
    open_pane_and_wait_ready(&mut app);
    push_assistant(&mut app, "hello world", Some(1));

    let line = line_index_containing(&app, "hello world");
    let y = row_for_line(&app, line);
    let start = chars_before(&app, "hello");
    drag(&mut app, (start, y), (start + 4, y));
    assert!(app.agents.threads[0].selection_range().is_some());

    let empty_y = transcript_pane(&app).y;
    mouse(&mut app, MouseEventKind::Down(MouseButton::Left), 1, empty_y);
    mouse(&mut app, MouseEventKind::Up(MouseButton::Left), 1, empty_y);
    assert_eq!(app.agents.threads[0].selection, None, "clicking empty space dismisses the range");
}

#[test]
fn copy_excludes_layout_chrome() {
    let (mut app, _temp, _fake) = fake_agents_app(base_script());
    open_pane_and_wait_ready(&mut app);
    push_assistant(&mut app, "hello world", Some(1));

    let line = line_index_containing(&app, "hello world");
    let y = row_for_line(&app, line);
    let end = chars_before(&app, "hello") + 4;

    // Start at column 0 (timestamp chrome): the hit clamps to the body start.
    drag(&mut app, (0, y), (end, y));
    press(&mut app, KeyCode::Char('y'), KeyModifiers::CONTROL);

    assert_eq!(app.registers.get(&RegisterName::Clipboard), "hello");
}

#[test]
fn wrapped_paragraph_reflows_without_hard_breaks() {
    let (mut app, _temp, _fake) = fake_agents_app(base_script());
    open_pane_and_wait_ready(&mut app);
    let text =
        "alpha beta gamma delta epsilon zeta eta theta iota kappa lambda mu nu xi omicron pi rho";
    push_assistant(&mut app, text, Some(1));

    let first = line_index_containing(&app, "alpha");
    let last = line_index_containing(&app, "rho");
    assert!(last > first, "test text must wrap across rows");

    let pane = transcript_pane(&app);
    let from = (0, row_for_line(&app, first));
    let to = (pane.right().saturating_sub(1), row_for_line(&app, last));
    drag(&mut app, from, to);
    press(&mut app, KeyCode::Char('y'), KeyModifiers::CONTROL);

    assert_eq!(
        app.registers.get(&RegisterName::Clipboard),
        text,
        "word-wrapped rows rejoin with spaces instead of hard newlines"
    );
}

#[test]
fn mixed_range_skips_chrome_rows() {
    let (mut app, _temp, _fake) = fake_agents_app(base_script());
    open_pane_and_wait_ready(&mut app);
    push_assistant(&mut app, "first message", Some(1));
    app.agents.threads[0].transcript.push(TranscriptItem::ToolCall {
        id: String::from("call_1"),
        title: String::from("Run tests"),
        status: String::from("completed"),
        detail: String::from("detail"),
        response_group: 1,
        at: SystemTime::now(),
    });
    push_assistant(&mut app, "second message", Some(2));

    let pane = transcript_pane(&app);
    let from = (0, row_for_line(&app, line_index_containing(&app, "first message")));
    let to = (
        pane.right().saturating_sub(1),
        row_for_line(&app, line_index_containing(&app, "second message")),
    );
    drag(&mut app, from, to);
    press(&mut app, KeyCode::Char('y'), KeyModifiers::CONTROL);

    let copied = app.registers.get(&RegisterName::Clipboard);
    assert_eq!(copied, "first message\nsecond message");
    assert!(!copied.contains('*'), "tool rows never copy");
    assert!(!copied.contains('['), "timestamp chrome never copies");
}

#[test]
fn paragraph_break_survives_reflowed_copy() {
    let (mut app, _temp, _fake) = fake_agents_app(base_script());
    open_pane_and_wait_ready(&mut app);
    let text = "first paragraph\n\nsecond paragraph";
    push_assistant(&mut app, text, Some(1));

    let first = line_index_containing(&app, "first paragraph");
    let last = line_index_containing(&app, "second paragraph");
    assert_eq!(last, first + 1, "blank source line produces no visual row");

    let pane = transcript_pane(&app);
    let from = (0, row_for_line(&app, first));
    let to = (pane.right().saturating_sub(1), row_for_line(&app, last));
    drag(&mut app, from, to);
    press(&mut app, KeyCode::Char('y'), KeyModifiers::CONTROL);

    assert_eq!(app.registers.get(&RegisterName::Clipboard), text);
}

#[test]
fn ctrl_y_copies_the_selected_range() {
    let (mut app, _temp, _fake) = fake_agents_app(base_script());
    open_pane_and_wait_ready(&mut app);
    push_assistant(&mut app, "hello world", Some(1));

    let line = line_index_containing(&app, "hello world");
    let y = row_for_line(&app, line);
    let start = chars_before(&app, "hello");
    drag(&mut app, (start, y), (start + 4, y));

    press(&mut app, KeyCode::Char('y'), KeyModifiers::CONTROL);
    assert_eq!(app.registers.get(&RegisterName::Clipboard), "hello");
    assert_eq!(app.backend.status_message.as_deref(), Some("copied 1 lines, 5 chars"));
}

#[test]
fn esc_clears_the_range_only() {
    let (mut app, _temp, _fake) = fake_agents_app(base_script());
    open_pane_and_wait_ready(&mut app);
    push_assistant(&mut app, "hello world", Some(1));

    let line = line_index_containing(&app, "hello world");
    let y = row_for_line(&app, line);
    let start = chars_before(&app, "hello");
    drag(&mut app, (start, y), (start + 4, y));
    assert!(app.agents.threads[0].selection_range().is_some());

    press(&mut app, KeyCode::Esc, KeyModifiers::NONE);
    assert_eq!(app.agents.threads[0].selection, None);
}

#[test]
fn sending_a_turn_keeps_a_live_mouse_range() {
    let (mut app, _temp, _fake) = fake_agents_app(base_script());
    open_pane_and_wait_ready(&mut app);
    push_assistant(&mut app, "hello world", Some(1));

    let line = line_index_containing(&app, "hello world");
    let y = row_for_line(&app, line);
    let start = chars_before(&app, "hello");
    drag(&mut app, (start, y), (start + 4, y));

    type_text(&mut app, "next turn");
    press(&mut app, KeyCode::Enter, KeyModifiers::NONE);

    assert!(
        app.agents.threads[0].selection_range().is_some(),
        "a user turn clears keyboard block selection but keeps the live mouse range"
    );
}

#[test]
fn slash_copy_range_uses_the_live_selection() {
    let (mut app, _temp, _fake) = fake_agents_app(base_script());
    open_pane_and_wait_ready(&mut app);
    push_assistant(&mut app, "hello world", Some(1));

    let line = line_index_containing(&app, "hello world");
    let y = row_for_line(&app, line);
    let start = chars_before(&app, "hello");
    drag(&mut app, (start, y), (start + 4, y));

    type_text(&mut app, "/copy range");
    press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    assert_eq!(app.registers.get(&RegisterName::Clipboard), "hello");
}
