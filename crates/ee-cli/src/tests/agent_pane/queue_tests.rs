//! `impl App` agents-pane tests: prompt queue picker modal and `/queue` commands.
use super::*;

fn queue_item_labels(app: &App) -> Vec<String> {
    let picker = app.picker.as_ref().expect("queue picker should be open");
    assert_eq!(picker.kind, crate::picker::PickerKind::AgentQueue);
    picker.visible_items_range(0, picker.visible_count())
}

#[test]
fn queue_picker_modal_marks_entries_and_cancels_only_selected_follow_up() {
    let script = base_script()
        .capture(CaptureSource::Request { method: "session/prompt".into() }, "id", "first_id")
        .capture(CaptureSource::Request { method: "session/prompt".into() }, "id", "gate_id")
        .capture(CaptureSource::Request { method: "session/prompt".into() }, "id", "release_id")
        .emit(json!({
            "jsonrpc": "2.0",
            "id": { "$capture": "first_id" },
            "result": { "stopReason": "end_turn" }
        }))
        .emit(json!({
            "jsonrpc": "2.0",
            "id": { "$capture": "gate_id" },
            "result": { "stopReason": "end_turn" }
        }))
        .emit(json!({
            "jsonrpc": "2.0",
            "id": { "$capture": "release_id" },
            "result": { "stopReason": "end_turn" }
        }))
        .capture(CaptureSource::Request { method: "session/prompt".into() }, "id", "remaining_id")
        .emit(json!({
            "jsonrpc": "2.0",
            "id": { "$capture": "remaining_id" },
            "result": { "stopReason": "end_turn" }
        }));
    let (mut app, _temp, fake) = fake_agents_app(script);
    open_pane_and_wait_ready(&mut app);

    type_text(&mut app, "first prompt");
    press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    wait_until(&mut app, "turn running", |app| {
        app.agents.threads[0].state == ThreadUiState::Running
    });
    wait_until(&mut app, "first prompt sent", |_| {
        fake.agent().requests_by_method("session/prompt").len() == 1
    });

    type_text(&mut app, "cancel enter");
    press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    type_text(&mut app, "cancel delete");
    press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    type_text(&mut app, "keep this one");
    press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    assert_eq!(app.agents.threads[0].queued_prompts.len(), 3);

    type_text(&mut app, "/queue");
    press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    let picker = app.picker.as_ref().expect("/queue opens prompt queue picker");
    assert_eq!(picker.title, "Prompt Queue");
    let labels = queue_item_labels(&app);
    assert_eq!(
        labels,
        vec![
            String::from("queued · cancel enter"),
            String::from("queued · cancel delete"),
            String::from("queued · keep this one"),
        ],
        "{labels:?}"
    );
    let detail = picker.selected_item().and_then(|item| item.detail.as_deref()).unwrap_or_default();
    assert!(detail.contains("follow-up 1/3"), "{detail}");
    assert!(detail.contains("not yet sent to agent"), "{detail}");

    // Enter cancels only the selected queued follow-up; the picker stays open
    // for the remaining queue entries.
    press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    assert_eq!(app.agents.threads[0].queued_prompts.len(), 2);
    assert_eq!(app.agents.threads[0].queued_prompts[0].text, "cancel delete");
    assert!(
        app.backend
            .status_message
            .as_deref()
            .is_some_and(|status| status.contains("queued follow-up cancelled")),
        "{:?}",
        app.backend.status_message
    );
    assert_eq!(queue_item_labels(&app).len(), 2);

    // Delete uses the same cancel path for the next selected follow-up.
    press(&mut app, KeyCode::Delete, KeyModifiers::NONE);
    assert_eq!(app.agents.threads[0].queued_prompts.len(), 1);
    assert_eq!(app.agents.threads[0].queued_prompts[0].text, "keep this one");
    assert_eq!(queue_item_labels(&app), vec![String::from("queued · keep this one")]);
    press(&mut app, KeyCode::Esc, KeyModifiers::NONE);
    assert!(app.picker.is_none());

    // A steer message queued into the running turn is listed and marked
    // separately; it is not a cancellable local follow-up.
    type_text(&mut app, "/steer gate message");
    press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    assert_eq!(app.agents.threads[0].pending_steers.len(), 1);
    assert_eq!(app.agents.threads[0].pending_steers[0].text, "gate message");
    wait_until(&mut app, "steer request sent", |_| {
        fake.agent().requests_by_method("session/prompt").len() == 2
    });

    type_text(&mut app, "/queue list");
    press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    let labels = queue_item_labels(&app);
    assert_eq!(
        labels,
        vec![String::from("steer · gate message"), String::from("queued · keep this one"),],
        "{labels:?}"
    );
    let detail = app
        .picker
        .as_ref()
        .and_then(|picker| picker.selected_item())
        .and_then(|item| item.detail.as_deref())
        .unwrap_or_default();
    assert!(detail.contains("steer 1/1"), "{detail}");
    assert!(detail.contains("not yet delivered to agent"), "{detail}");

    press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    assert_eq!(app.agents.threads[0].pending_steers.len(), 1);
    assert!(app.picker.is_some(), "Enter on a steer row keeps the picker open");
    assert!(
        app.backend
            .status_message
            .as_deref()
            .is_some_and(|status| status.contains("steer message is already queued")),
        "{:?}",
        app.backend.status_message
    );
    press(&mut app, KeyCode::Esc, KeyModifiers::NONE);

    // Release the fake agent; the surviving follow-up still dispatches after
    // the running turn completes, while both cancelled prompts never do.
    type_text(&mut app, "/steer release gate");
    press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    wait_until(&mut app, "queued follow-up dispatched and completed", |app| {
        app.agents.threads[0].state == ThreadUiState::Ready
            && fake.agent().requests_by_method("session/prompt").len() == 4
    });
    assert!(app.agents.threads[0].pending_steers.is_empty());
    assert!(app.agents.threads[0].queued_prompts.is_empty());
    let texts: Vec<String> = fake
        .agent()
        .requests_by_method("session/prompt")
        .into_iter()
        .filter_map(|prompt| prompt["params"]["prompt"][0]["text"].as_str().map(str::to_string))
        .collect();
    assert_eq!(
        texts,
        vec![
            String::from("first prompt"),
            String::from("gate message"),
            String::from("release gate"),
            String::from("keep this one"),
        ],
        "cancelled prompts must never reach the agent and the rest must continue"
    );
    app.shutdown_agents();
}

#[test]
fn f8_opens_the_prompt_queue_picker() {
    let script = base_script().wait_for("session/prompt").wait_for("session/cancel");
    let (mut app, _temp, fake) = fake_agents_app(script);
    open_pane_and_wait_ready(&mut app);

    type_text(&mut app, "long turn");
    press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    wait_until(&mut app, "turn running", |app| {
        app.agents.threads[0].state == ThreadUiState::Running
    });
    wait_until(&mut app, "first prompt sent", |_| {
        fake.agent().requests_by_method("session/prompt").len() == 1
    });

    type_text(&mut app, "queued follow-up");
    press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    assert_eq!(app.agents.threads[0].queued_prompts.len(), 1);

    press(&mut app, KeyCode::F(8), KeyModifiers::NONE);
    assert_eq!(queue_item_labels(&app), vec![String::from("queued · queued follow-up")]);

    press(&mut app, KeyCode::Esc, KeyModifiers::NONE);
    assert!(app.picker.is_none());
    type_text(&mut app, "/stop");
    press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    wait_until(&mut app, "turn cancelled", |app| {
        app.agents.threads[0].state == ThreadUiState::Ready
    });
    app.shutdown_agents();
}
