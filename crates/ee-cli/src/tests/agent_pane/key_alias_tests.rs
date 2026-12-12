//! Portable function-key aliases for agent actions whose default bindings
//! need keys legacy terminals cannot encode.

use super::*;

fn ready_app() -> (App, tempfile::TempDir) {
    let (mut app, temp, _fake) = fake_agents_app(base_script());
    open_pane_and_wait_ready(&mut app);
    (app, temp)
}

fn draft(app: &App) -> &str {
    &app.agents.threads[0].draft
}

#[test]
fn f2_opens_and_accepts_the_prompt_editor() {
    let (mut app, _temp) = ready_app();
    type_text(&mut app, "hello");
    press(&mut app, KeyCode::F(2), KeyModifiers::NONE);
    assert!(app.agents.threads[0].prompt_editor_snapshot.is_some(), "F2 opens the prompt editor");
    type_text(&mut app, "!");
    press(&mut app, KeyCode::F(2), KeyModifiers::NONE);
    assert!(app.agents.threads[0].prompt_editor_snapshot.is_none(), "F2 accepts the draft");
    assert_eq!(draft(&app), "hello!");
    app.shutdown_agents();
}

#[test]
fn f3_queues_the_external_editor_request() {
    let (mut app, _temp) = ready_app();
    type_text(&mut app, "draft");
    press(&mut app, KeyCode::F(3), KeyModifiers::NONE);
    assert!(
        app.take_agent_external_editor_request().is_some(),
        "F3 mirrors Ctrl-Shift-E on terminals that cannot send it"
    );
    app.shutdown_agents();
}

#[test]
fn uppercase_csi_u_e_reaches_the_external_editor() {
    let (mut app, _temp) = ready_app();
    type_text(&mut app, "draft");
    press(&mut app, KeyCode::Char('E'), KeyModifiers::CONTROL | KeyModifiers::SHIFT);
    assert!(
        app.take_agent_external_editor_request().is_some(),
        "kitty CSI-u reports Shift+Ctrl+E as uppercase E"
    );
    app.shutdown_agents();
}

#[test]
fn f4_toggles_the_selected_response_group() {
    let script = base_script()
        .wait_for("session/prompt")
        .emit(wire::session_update("s1", wire::agent_message_chunk("m1", "hello")))
        .emit(wire::session_update(
            "s1",
            json!({
                "sessionUpdate": "agent_thought_chunk",
                "content": { "type": "text", "text": "hmm" }
            }),
        ))
        .respond(json!({ "stopReason": "end_turn" }));
    let (mut app, _temp, _fake) = fake_agents_app(script);
    open_pane_and_wait_ready(&mut app);
    type_text(&mut app, "hi");
    press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    wait_until(&mut app, "completed turn collapses", |app| {
        app.agents.threads[0].selected_response_group == Some(1)
            && app.agents.threads[0].response_group_ids().contains(&1)
            && app.agents.threads[0].collapsed_response_groups.contains(&1)
    });

    press(&mut app, KeyCode::F(4), KeyModifiers::NONE);
    assert!(
        !app.agents.threads[0].collapsed_response_groups.contains(&1),
        "F4 expands the selected group: selected={:?} groups={:?} collapsed={:?} state={:?}",
        app.agents.threads[0].selected_response_group,
        app.agents.threads[0].response_group_ids(),
        app.agents.threads[0].collapsed_response_groups,
        app.agents.threads[0].state
    );
    press(&mut app, KeyCode::F(4), KeyModifiers::NONE);
    assert!(
        app.agents.threads[0].collapsed_response_groups.contains(&1),
        "F4 collapses the selected group again"
    );
    app.shutdown_agents();
}

#[test]
fn f5_and_f6_stash_and_restore_the_draft() {
    let (mut app, _temp) = ready_app();
    type_text(&mut app, "keep me");
    press(&mut app, KeyCode::F(5), KeyModifiers::NONE);
    assert!(draft(&app).is_empty(), "F5 stashes and clears the draft");
    press(&mut app, KeyCode::F(6), KeyModifiers::NONE);
    assert_eq!(draft(&app), "keep me", "F6 restores the stashed draft");
    app.shutdown_agents();
}

#[test]
fn f7_inserts_a_newline_without_submitting() {
    let (mut app, _temp, fake) = fake_agents_app(base_script());
    open_pane_and_wait_ready(&mut app);
    type_text(&mut app, "line");
    press(&mut app, KeyCode::F(7), KeyModifiers::NONE);
    assert_eq!(draft(&app), "line\n");
    assert_eq!(fake.agent().requests_by_method("session/prompt").len(), 0, "F7 must not submit");
    app.shutdown_agents();
}
