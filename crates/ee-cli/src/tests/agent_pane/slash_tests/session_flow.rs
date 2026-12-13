use super::*;

#[test]
fn keys_command_renders_help_each_time_it_is_invoked() {
    let (mut app, _temp, _fake) = fake_agents_app(base_script());
    open_pane_and_wait_ready(&mut app);

    for _ in 0..2 {
        type_text(&mut app, "/keys");
        press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    }

    let notices = app.agents.threads[0].system_notices().join("\n");
    assert_eq!(
        notices.matches("Agents keys:").count(),
        2,
        "repeated /keys must append help each time: {notices}"
    );
    assert!(notices.contains("Ctrl-↑/↓"), "final-response keys are listed: {notices}");
    assert!(notices.contains("Ctrl-←/→"), "response-group keys are listed: {notices}");
    assert!(notices.contains("┌") && notices.contains("└"), "help renders as a table: {notices}");
    assert!(notices.contains("│ Key"), "table has a header row: {notices}");
    assert!(notices.contains("PORTABLE ALIASES"), "aliases are grouped: {notices}");
    assert!(notices.contains("F7") && notices.contains("F2"), "F-keys are listed: {notices}");
    let row_widths: Vec<usize> = notices
        .lines()
        .filter(|line| line.starts_with('│'))
        .map(|line| line.chars().count())
        .collect();
    assert!(row_widths.len() > 20, "table has body rows: {notices}");
    assert!(
        row_widths.iter().all(|width| *width == row_widths[0]),
        "table rows stay aligned: {row_widths:?}\n{notices}"
    );
    assert!(
        notices.lines().filter(|line| line.contains("Ctrl-") || line.contains("↑/↓")).count() >= 10,
        "shortcuts are rendered line by line: {notices}"
    );
}

#[test]
fn draft_typed_before_session_ready_carries_into_first_thread() {
    let (mut app, _temp, _fake) = fake_agents_app(base_script());

    run_ex(&mut app, "agents");
    type_text(&mut app, "hello before ready");
    assert_eq!(app.agents.pending_draft, "hello before ready");

    wait_until(&mut app, "first agent thread ready", |app| {
        app.agents.threads.len() == 1 && app.agents.threads[0].state == ThreadUiState::Ready
    });

    assert!(app.agents.pending_draft.is_empty());
    assert_eq!(app.agents.threads[0].draft, "hello before ready");
}

#[test]
fn prompt_submission_appends_optimistic_you_and_sends_acp_prompt() {
    let script =
        base_script().wait_for("session/prompt").respond(json!({ "stopReason": "end_turn" }));
    let (mut app, _temp, fake) = fake_agents_app(script);
    open_pane_and_wait_ready(&mut app);

    type_text(&mut app, "hello agent");
    press(&mut app, KeyCode::Enter, KeyModifiers::NONE);

    // Optimistic `you` message appears before any agent traffic.
    let pairs = app.agents.threads[0].message_pairs();
    assert_eq!(pairs, vec![(String::from("you"), String::from("hello agent"))]);
    assert!(app.agents.threads[0].draft.is_empty(), "draft must clear after submit");

    wait_until(&mut app, "prompt sent to agent", |_| {
        fake.agent().requests_by_method("session/prompt").len() == 1
    });
    wait_until(&mut app, "turn completed notice", |app| {
        app.agents.threads[0].state == ThreadUiState::Ready
    });
    assert_eq!(app.agents.threads[0].state, ThreadUiState::Ready);
}
