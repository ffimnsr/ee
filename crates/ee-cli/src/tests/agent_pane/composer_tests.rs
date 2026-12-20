//! `impl App` agents-pane tests: composer caret movement and editing.
use super::*;

fn composer_app() -> (App, tempfile::TempDir) {
    let script = base_script().wait_for("session/prompt");
    let (mut app, temp, fake) = fake_agents_app(script);
    open_pane_and_wait_ready(&mut app);
    begin_fixture_turn(&mut app, &fake);
    (app, temp)
}

fn draft(app: &App) -> &str {
    &app.agents.threads[0].draft
}

fn cursor(app: &App) -> usize {
    app.agents.threads[0].draft_cursor
}

#[test]
fn left_right_move_caret_and_typing_inserts_at_it() {
    let (mut app, _temp) = composer_app();
    type_text(&mut app, "abc");
    press(&mut app, KeyCode::Left, KeyModifiers::NONE);
    press(&mut app, KeyCode::Left, KeyModifiers::NONE);
    assert_eq!(cursor(&app), 1);
    type_text(&mut app, "X");
    assert_eq!(draft(&app), "aXbc");
    assert_eq!(cursor(&app), 2);
    press(&mut app, KeyCode::Right, KeyModifiers::NONE);
    press(&mut app, KeyCode::Right, KeyModifiers::NONE);
    assert_eq!(cursor(&app), 4);
    type_text(&mut app, "!");
    assert_eq!(draft(&app), "aXbc!");
    // Backspace removes the char before the caret, not the tail.
    press(&mut app, KeyCode::Left, KeyModifiers::NONE);
    press(&mut app, KeyCode::Backspace, KeyModifiers::NONE);
    assert_eq!(draft(&app), "aXb!");
    assert_eq!(cursor(&app), 3);
    app.shutdown_agents();
}

#[test]
fn alt_left_right_skip_words() {
    let (mut app, _temp) = composer_app();
    type_text(&mut app, "one two  three");
    press(&mut app, KeyCode::Left, KeyModifiers::ALT);
    assert_eq!(cursor(&app), 9, "jump to start of three");
    press(&mut app, KeyCode::Left, KeyModifiers::ALT);
    assert_eq!(cursor(&app), 4, "jump to start of two");
    press(&mut app, KeyCode::Right, KeyModifiers::ALT);
    assert_eq!(cursor(&app), 7, "jump past two (word end)");
    press(&mut app, KeyCode::Right, KeyModifiers::ALT);
    assert_eq!(cursor(&app), 9, "jump over the double space to the next word");
    press(&mut app, KeyCode::Right, KeyModifiers::ALT);
    assert_eq!(cursor(&app), 14, "jump to the end of three");
    // Movement clamps at the edges.
    press(&mut app, KeyCode::Left, KeyModifiers::ALT);
    press(&mut app, KeyCode::Right, KeyModifiers::ALT);
    for _ in 0..10 {
        press(&mut app, KeyCode::Right, KeyModifiers::ALT);
    }
    assert_eq!(cursor(&app), 14);
    app.shutdown_agents();
}

#[test]
fn ctrl_backspace_and_alt_backspace_delete_words() {
    let (mut app, _temp) = composer_app();
    type_text(&mut app, "alpha beta gamma");
    press(&mut app, KeyCode::Backspace, KeyModifiers::CONTROL);
    assert_eq!(draft(&app), "alpha beta ");
    press(&mut app, KeyCode::Left, KeyModifiers::ALT);
    assert_eq!(cursor(&app), 6, "caret at start of beta");
    press(&mut app, KeyCode::Backspace, KeyModifiers::ALT);
    assert_eq!(draft(&app), "beta ");
    // Ctrl+H is the terminal alias for Ctrl+Backspace; nothing left to delete
    // at the start of the draft.
    press(&mut app, KeyCode::Char('h'), KeyModifiers::CONTROL);
    assert_eq!(draft(&app), "beta ");
    // From the end, Ctrl+H deletes the whole remaining word; the trailing
    // space stays.
    press(&mut app, KeyCode::Right, KeyModifiers::ALT);
    press(&mut app, KeyCode::Char('h'), KeyModifiers::CONTROL);
    assert_eq!(draft(&app), " ");
    app.shutdown_agents();
}

#[test]
fn ctrl_w_deletes_word_backward_in_bar_and_editor() {
    let (mut app, _temp) = composer_app();
    type_text(&mut app, "one two three");
    press(&mut app, KeyCode::Char('w'), KeyModifiers::CONTROL);
    assert_eq!(draft(&app), "one two ");

    // Same binding inside the floating prompt editor.
    press(&mut app, KeyCode::Insert, KeyModifiers::NONE);
    press(&mut app, KeyCode::Char('w'), KeyModifiers::CONTROL);
    assert_eq!(draft(&app), "one ");

    // Esc restores the pre-open draft, undoing the word delete.
    press(&mut app, KeyCode::Esc, KeyModifiers::NONE);
    assert_eq!(draft(&app), "one two ");
    app.shutdown_agents();
}

#[test]
fn failed_turn_returns_to_ready_and_accepts_next_prompt() {
    let script = base_script()
        .wait_for("session/prompt")
        .respond_error(-32602, "invalid request: cannot resolve attachment")
        .wait_for("session/prompt")
        .respond(json!({ "stopReason": "end_turn" }));
    let (mut app, _temp, fake) = fake_agents_app(script);
    open_pane_and_wait_ready(&mut app);

    type_text(&mut app, "first");
    press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    wait_until(&mut app, "failed turn unlocks the composer", |app| {
        app.agents.threads[0].state == ThreadUiState::Ready
            && app.agents.threads[0].last_error.is_some()
    });

    // Regression: the thread used to stay `Failed`, so this second prompt was
    // refused locally and never reached the agent.
    type_text(&mut app, "second");
    press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    wait_until(&mut app, "retry prompt reaches the agent", |_| {
        fake.agent().requests_by_method("session/prompt").len() == 2
    });

    app.shutdown_agents();
}

#[test]
fn ctrl_u_clears_draft_and_resets_caret() {
    let (mut app, _temp) = composer_app();
    type_text(&mut app, "hello draft");
    press(&mut app, KeyCode::Left, KeyModifiers::NONE);
    press(&mut app, KeyCode::Char('u'), KeyModifiers::CONTROL);
    assert!(draft(&app).is_empty());
    assert_eq!(cursor(&app), 0);
    app.shutdown_agents();
}

#[test]
fn home_end_jump_to_current_line_edges() {
    let (mut app, _temp) = composer_app();
    type_text(&mut app, "ab cd");
    for _ in 0..4 {
        press(&mut app, KeyCode::Left, KeyModifiers::NONE);
    }
    assert_eq!(cursor(&app), 1);
    press(&mut app, KeyCode::Home, KeyModifiers::NONE);
    assert_eq!(cursor(&app), 0, "Home goes to start of line");
    press(&mut app, KeyCode::End, KeyModifiers::NONE);
    assert_eq!(cursor(&app), 5, "End goes to end of line");
    // Multiline: Home/End stay on the current line. "ab cd\n ef" has the
    // second line starting at char 6 and ending at char 9.
    app.agents.threads[0].draft = String::from("ab cd\n ef");
    app.agents.threads[0].draft_cursor = 9;
    press(&mut app, KeyCode::Home, KeyModifiers::NONE);
    assert_eq!(cursor(&app), 6, "Home lands at start of second line");
    press(&mut app, KeyCode::End, KeyModifiers::NONE);
    assert_eq!(cursor(&app), 9, "End lands at end of second line");
    app.shutdown_agents();
}

#[test]
fn insert_opens_editor_and_enter_adds_newline_without_submitting() {
    let (mut app, _temp) = composer_app();
    type_text(&mut app, "hello");
    press(&mut app, KeyCode::Insert, KeyModifiers::NONE);
    assert!(app.agents.threads[0].prompt_editor_snapshot.is_some(), "Insert opens the editor");
    press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    assert!(
        app.agents.threads[0].prompt_editor_snapshot.is_some(),
        "Enter must not submit while the editor is open"
    );
    assert_eq!(draft(&app), "hello\n");
    type_text(&mut app, "world");
    assert_eq!(draft(&app), "hello\nworld");
    // Caret editing still works inside the editor: Home + word-right lands at
    // the end of the second line, then typing inserts there.
    press(&mut app, KeyCode::Home, KeyModifiers::NONE);
    press(&mut app, KeyCode::Right, KeyModifiers::CONTROL);
    type_text(&mut app, "!");
    assert_eq!(draft(&app), "hello\nworld!");
    app.shutdown_agents();
}

#[test]
fn editor_esc_cancels_and_insert_accepts() {
    let (mut app, _temp) = composer_app();
    type_text(&mut app, "original");
    press(&mut app, KeyCode::Insert, KeyModifiers::NONE);
    type_text(&mut app, "X");
    press(&mut app, KeyCode::Esc, KeyModifiers::NONE);
    assert!(app.agents.threads[0].prompt_editor_snapshot.is_none(), "Esc closes the editor");
    assert_eq!(draft(&app), "original", "Esc restores the pre-open draft");

    // INSERT toggles: opens the editor, then accepts the edited draft.
    press(&mut app, KeyCode::Insert, KeyModifiers::NONE);
    type_text(&mut app, "+");
    press(&mut app, KeyCode::Insert, KeyModifiers::NONE);
    assert!(app.agents.threads[0].prompt_editor_snapshot.is_none());
    assert_eq!(draft(&app), "original+", "Insert keeps the edited draft");
    app.shutdown_agents();
}

#[test]
fn editor_ctrl_enter_sends_multiline_prompt_and_closes() {
    let script =
        base_script().wait_for("session/prompt").respond(json!({ "stopReason": "end_turn" }));
    let (mut app, _temp, fake) = fake_agents_app(script);
    open_pane_and_wait_ready(&mut app);

    press(&mut app, KeyCode::Insert, KeyModifiers::NONE);
    type_text(&mut app, "line one");
    press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    type_text(&mut app, "line two");
    assert_eq!(draft(&app), "line one\nline two");

    press(&mut app, KeyCode::Enter, KeyModifiers::CONTROL);
    assert!(
        app.agents.threads[0].prompt_editor_snapshot.is_none(),
        "Ctrl+Enter closes the prompt editor"
    );
    assert!(draft(&app).is_empty(), "submitted draft is cleared");
    wait_until(&mut app, "ctrl-enter prompt reaches agent", |_| {
        fake.agent().requests_by_method("session/prompt").len() == 1
    });
    let prompts = fake.agent().requests_by_method("session/prompt");
    assert_eq!(prompts[0]["params"]["prompt"][0]["text"], "line one\nline two");
    app.shutdown_agents();
}

#[test]
fn editor_accepts_bracketed_paste_and_cancel_discards_it() {
    let (mut app, _temp) = composer_app();
    press(&mut app, KeyCode::Insert, KeyModifiers::NONE);
    app.handle_event(Event::Paste(String::from("line1\r\nline2")));
    assert_eq!(draft(&app), "line1\nline2");
    press(&mut app, KeyCode::Esc, KeyModifiers::NONE);
    assert_eq!(draft(&app), "", "cancelling discards the pasted content");
    app.shutdown_agents();
}

#[test]
fn delete_removes_char_at_caret_in_bar_and_editor() {
    let (mut app, _temp) = composer_app();
    type_text(&mut app, "abcd");
    press(&mut app, KeyCode::Left, KeyModifiers::NONE);
    press(&mut app, KeyCode::Left, KeyModifiers::NONE);
    assert_eq!(cursor(&app), 2);
    press(&mut app, KeyCode::Delete, KeyModifiers::NONE);
    assert_eq!(draft(&app), "abd", "Delete removes the char at the caret");
    assert_eq!(cursor(&app), 2, "Delete keeps the caret in place");

    // Delete at the end is a no-op.
    press(&mut app, KeyCode::End, KeyModifiers::NONE);
    press(&mut app, KeyCode::Delete, KeyModifiers::NONE);
    assert_eq!(draft(&app), "abd");

    // Works inside the floating editor too.
    press(&mut app, KeyCode::Insert, KeyModifiers::NONE);
    press(&mut app, KeyCode::Home, KeyModifiers::NONE);
    press(&mut app, KeyCode::Delete, KeyModifiers::NONE);
    assert_eq!(draft(&app), "bd");
    press(&mut app, KeyCode::Esc, KeyModifiers::NONE);
    assert_eq!(draft(&app), "abd", "Esc restores the pre-open draft (forward delete undone)");
    app.shutdown_agents();
}

#[test]
fn legacy_control_bytes_stay_equivalent_under_kitty_encoding() {
    let (mut app, _temp) = composer_app();
    // Ctrl+H keeps its agent-pane meaning: word delete, the alias of
    // Ctrl+Backspace that the composer already handled before kitty encoding.
    type_text(&mut app, "abc def");
    press(&mut app, KeyCode::Char('h'), KeyModifiers::CONTROL);
    assert_eq!(draft(&app), "abc ");

    // Ctrl+[ is the legacy Esc byte (0x1B); it must still cancel the editor.
    type_text(&mut app, "X");
    press(&mut app, KeyCode::Insert, KeyModifiers::NONE);
    type_text(&mut app, "Y");
    press(&mut app, KeyCode::Char('['), KeyModifiers::CONTROL);
    assert!(
        app.agents.threads[0].prompt_editor_snapshot.is_none(),
        "Ctrl+[ cancels the editor like Esc"
    );
    assert_eq!(draft(&app), "abc X", "cancel restores the pre-open draft");
    app.shutdown_agents();
}
