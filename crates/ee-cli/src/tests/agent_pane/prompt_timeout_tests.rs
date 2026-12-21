//! Approval prompt countdown and timeout behavior for ACP permissions and bridge approvals.

use super::*;

const PROMPT_TIMEOUT_MS: u64 = crate::config::DEFAULT_AGENT_APPROVAL_PROMPT_TIMEOUT_MS;

fn rendered_rows(app: &App) -> Vec<String> {
    let backend = TestBackend::new(120, 24);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|frame| ui(frame, app)).unwrap();
    let rows = terminal.backend().buffer();
    (0..24)
        .map(|y| (0..120).map(|x| rows.cell((x, y)).unwrap().symbol()).collect::<String>())
        .collect()
}

fn permission_script() -> FakeAgentScript {
    base_script().wait_for("session/prompt").emit(permission_request(
        700,
        "s1",
        "call-timeout",
        "Run timed command",
    ))
}

#[test]
fn unanswered_permission_prompt_auto_allows_after_default_timeout() {
    let (mut app, _temp, fake) = fake_agents_app(permission_script());
    open_pane_and_wait_ready(&mut app);
    type_text(&mut app, "run");
    press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    wait_until(&mut app, "pending permission", |app| app.agents.permission().is_some());

    let rows = rendered_rows(&app);
    assert!(
        rows.iter().any(|row| row.contains("auto-allow in 30s")),
        "countdown must render in composer: {rows:#?}"
    );

    app.trust_clock.advance(Duration::from_secs(5));
    app.pump_agents();
    let rows = rendered_rows(&app);
    assert!(
        rows.iter().any(|row| row.contains("auto-allow in 25s")),
        "countdown must track the armed prompt: {rows:#?}"
    );

    app.trust_clock.advance(Duration::from_millis(PROMPT_TIMEOUT_MS));
    wait_until(&mut app, "permission timeout response", |_| {
        fake.agent().response_with_id(700).is_some()
    });
    let response = fake.agent().response_with_id(700).expect("permission response");
    assert_eq!(response["result"]["outcome"]["optionId"], "allow_once");
    assert!(app.agents.permission().is_none());
    assert!(
        app.agents.threads[0]
            .system_notices()
            .iter()
            .any(|notice| { notice.contains("approval: Allow once (auto after timeout)") }),
        "timeout answer must leave a transcript notice"
    );
}

#[test]
fn unanswered_permission_prompt_fail_closes_when_configured() {
    let (mut app, _temp, fake) = fake_agents_app(permission_script());
    app.config.agents.approval.on_timeout = crate::config::AgentApprovalTimeoutAction::Deny;
    open_pane_and_wait_ready(&mut app);
    type_text(&mut app, "run");
    press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    wait_until(&mut app, "pending permission", |app| app.agents.permission().is_some());

    app.trust_clock.advance(Duration::from_millis(PROMPT_TIMEOUT_MS + 1));
    wait_until(&mut app, "permission timeout deny", |_| {
        fake.agent().response_with_id(700).is_some()
    });
    let response = fake.agent().response_with_id(700).expect("permission response");
    assert_eq!(response["result"]["outcome"]["optionId"], "deny");
    assert!(app.agents.permission().is_none());
}

#[test]
fn all_queued_permission_prompts_expire_together() {
    let script = base_script()
        .wait_for("session/prompt")
        .emit(permission_request(700, "s1", "call-1", "First"))
        .emit(permission_request(701, "s1", "call-2", "Second"));
    let (mut app, _temp, fake) = fake_agents_app(script);
    open_pane_and_wait_ready(&mut app);
    type_text(&mut app, "run");
    press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    wait_until(&mut app, "two pending permissions", |app| {
        app.agents.permissions.get("s1").is_some_and(|queue| queue.len() == 2)
    });

    app.trust_clock.advance(Duration::from_millis(PROMPT_TIMEOUT_MS + 1));
    wait_until(&mut app, "both permission prompts auto-answered", |_| {
        fake.agent().response_with_id(700).is_some() && fake.agent().response_with_id(701).is_some()
    });
    assert_eq!(
        fake.agent().response_with_id(700).expect("first response")["result"]["outcome"]["optionId"],
        "allow_once"
    );
    assert_eq!(
        fake.agent().response_with_id(701).expect("second response")["result"]["outcome"]["optionId"],
        "allow_once"
    );
    assert!(app.agents.permissions.is_empty());
}

#[test]
fn hidden_session_permission_prompt_expires_without_focus() {
    let script = two_session_script().wait_for("session/prompt").emit(permission_request(
        101,
        "s2",
        "call-hidden",
        "Hidden",
    ));
    let (mut app, _temp, fake) = fake_agents_app(script);
    open_pane_and_wait_ready(&mut app);
    open_second_thread(&mut app);
    app.focus_thread(1);
    type_text(&mut app, "run");
    press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    wait_until(&mut app, "hidden session permission", |app| {
        app.agents.permissions.get("s2").is_some_and(|queue| queue.len() == 1)
    });

    app.focus_thread(0);
    assert!(app.agents.permission().is_none(), "session s2 prompt is hidden");
    app.trust_clock.advance(Duration::from_millis(PROMPT_TIMEOUT_MS + 1));
    wait_until(&mut app, "hidden permission auto-answered", |_| {
        fake.agent().response_with_id(101).is_some()
    });
    let response = fake.agent().response_with_id(101).expect("permission response");
    assert_eq!(response["result"]["outcome"]["optionId"], "allow_once");
    assert!(app.agents.permissions.is_empty());
}

#[test]
fn zero_permission_prompt_timeout_keeps_waiting() {
    let (mut app, _temp, fake) = fake_agents_app(permission_script());
    app.config.agents.approval.prompt_timeout_ms = 0;
    open_pane_and_wait_ready(&mut app);
    type_text(&mut app, "run");
    press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    wait_until(&mut app, "pending permission", |app| app.agents.permission().is_some());

    app.trust_clock.advance(Duration::from_secs(3_600));
    app.pump_agents();
    assert!(app.agents.permission().is_some());
    assert!(fake.agent().response_with_id(700).is_none());
    let rows = rendered_rows(&app);
    assert!(!rows.iter().any(|row| row.contains("auto-allow")), "{rows:#?}");
}
