//! Regression tests for agent-pane context snapshot deduplication and
//! live-thread reconnect replay behavior.

use super::*;

#[test]
fn session_context_files_sent_once_and_deduped_against_mentions() {
    let script = base_script()
        .wait_for("session/prompt")
        .respond(json!({ "stopReason": "end_turn" }))
        .wait_for("session/prompt")
        .respond(json!({ "stopReason": "end_turn" }))
        .wait_for("session/prompt")
        .respond(json!({ "stopReason": "end_turn" }));
    let (mut app, temp, fake) = fake_agents_app(script);
    open_pane_and_wait_ready(&mut app);
    let file_path = temp.path().join("notes.txt");
    fs::write(&file_path, "version one\n").unwrap();

    // Attach once, then also `/mention` the same file: must not duplicate.
    type_text(&mut app, "/context add notes.txt");
    press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    type_text(&mut app, "/mention notes.txt");
    press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    assert_eq!(app.agents.threads[0].context_files.len(), 1);
    assert!(
        app.agents.threads[0].next_prompt_context_files.is_empty(),
        "mention of already-attached session file refreshes in place instead of duplicating"
    );

    // Prompt 1: sends snapshot once.
    type_text(&mut app, "first prompt");
    press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    wait_until(&mut app, "first prompt completed", |app| {
        fake.agent().requests_by_method("session/prompt").len() == 1
            && app.agents.threads[0].state == ThreadUiState::Ready
    });
    let first = &fake.agent().requests_by_method("session/prompt")[0]["params"]["prompt"];
    assert_eq!(first.as_array().map(Vec::len), Some(2), "prompt + one snapshot: {first}");
    assert!(first[1]["text"].as_str().is_some_and(|t| t.contains("version one")));

    // Prompt 2: unchanged session context file is NOT resent.
    type_text(&mut app, "second prompt");
    press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    wait_until(&mut app, "second prompt completed", |app| {
        fake.agent().requests_by_method("session/prompt").len() == 2
            && app.agents.threads[0].state == ThreadUiState::Ready
    });
    let second = &fake.agent().requests_by_method("session/prompt")[1]["params"]["prompt"];
    assert_eq!(
        second.as_array().map(Vec::len),
        Some(1),
        "unchanged session context file must not resend: {second}"
    );

    // Modify file and re-add: changed snapshot IS resent once.
    fs::write(&file_path, "version two\n").unwrap();
    type_text(&mut app, "/context add notes.txt");
    press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    type_text(&mut app, "third prompt");
    press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    wait_until(&mut app, "third prompt completed", |app| {
        fake.agent().requests_by_method("session/prompt").len() == 3
            && app.agents.threads[0].state == ThreadUiState::Ready
    });
    let third = &fake.agent().requests_by_method("session/prompt")[2]["params"]["prompt"];
    assert_eq!(third.as_array().map(Vec::len), Some(2), "changed snapshot resends: {third}");
    assert!(third[1]["text"].as_str().is_some_and(|t| t.contains("version two")));
}

#[test]
fn live_thread_reconnect_replay_does_not_duplicate_visible_scrollback() {
    let state_dir = tempfile::tempdir().expect("state dir");
    let script = FakeAgentScript::new()
        .wait_for("initialize")
        .respond(json!({
            "protocolVersion": 1,
            "agentCapabilities": { "loadSession": true }
        }))
        .wait_for("session/new")
        .respond(json!({ "sessionId": "s1" }))
        .wait_for("session/set_mode")
        .respond(json!({}))
        .wait_for("session/prompt")
        .emit(wire::session_update("s1", wire::agent_message_chunk("live-1", "live answer")))
        .respond(json!({ "stopReason": "end_turn" }))
        .wait_for("session/load")
        .emit(wire::session_update("s1", wire::user_message_chunk("hello live")))
        .emit(wire::session_update("s1", wire::agent_message_chunk("replay-a-1", "live answer")))
        .respond(json!({}))
        .wait_for("session/set_mode")
        .respond(json!({}));
    let (mut app, _temp, fake) = fake_agents_app(script);
    app.agents.test_session_state_base = Some(state_dir.path().to_path_buf());
    open_pane_and_wait_ready(&mut app);

    type_text(&mut app, "hello live");
    press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    wait_until(&mut app, "first turn completes", |app| {
        app.agents.threads[0].state == ThreadUiState::Ready
            && app.agents.threads[0].transcript.iter().any(|item| {
                matches!(
                    item,
                    TranscriptItem::Message { kind: MessageRenderKind::Assistant, text, .. }
                        if text == "live answer"
                )
            })
    });

    type_text(&mut app, "/reconnect");
    press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    wait_until(&mut app, "reconnect completes", |app| {
        !fake.agent().requests_by_method("session/load").is_empty()
            && app.agents.pending_sessions.is_empty()
            && app.agents.pending_replay.is_empty()
            && app.agents.threads[0].state == ThreadUiState::Ready
    });

    let user_count = app.agents.threads[0]
        .transcript
        .iter()
        .filter(|item| {
            matches!(
                item,
                TranscriptItem::Message { kind: MessageRenderKind::User, text, .. }
                    if text == "hello live"
            )
        })
        .count();
    let assistant_count = app.agents.threads[0]
        .transcript
        .iter()
        .filter(|item| {
            matches!(
                item,
                TranscriptItem::Message { kind: MessageRenderKind::Assistant, text, .. }
                    if text == "live answer"
            )
        })
        .count();
    assert_eq!(user_count, 1, "reconnected live thread must not duplicate user prompt");
    assert_eq!(assistant_count, 1, "reconnected live thread must not duplicate assistant reply");
}
