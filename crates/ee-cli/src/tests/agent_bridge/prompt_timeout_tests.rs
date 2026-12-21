//! Bridge approval prompt countdown and timeout behavior.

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

#[test]
fn unanswered_write_approval_auto_allows_after_default_timeout() {
    let temp = tempfile::tempdir().unwrap();
    let file = temp.path().join("auto-allowed.txt");
    let path = file.to_string_lossy().to_string();
    let script = base_script().emit(write_text_file(103, "s1", &path, "auto\n"));
    let (mut app, fake) = agents_app_in(&temp, script);
    open_pane_and_wait_ready(&mut app);
    wait_until(&mut app, "write approval appears", |app| app.agents.approvals.front().is_some());

    let rows = rendered_rows(&app);
    assert!(
        rows.iter().any(|row| row.contains("timeout: auto-allow in 30s")),
        "approval countdown must render in composer: {rows:#?}"
    );

    app.trust_clock.advance(Duration::from_secs(5));
    app.pump_agents();
    let rows = rendered_rows(&app);
    assert!(
        rows.iter().any(|row| row.contains("timeout: auto-allow in 25s")),
        "approval countdown must track the prompt: {rows:#?}"
    );

    app.trust_clock.advance(Duration::from_millis(PROMPT_TIMEOUT_MS));
    wait_until(&mut app, "write auto-answered", |_| fake.agent().response_with_id(103).is_some());
    let response = fake.agent().response_with_id(103).expect("write response");
    assert!(response.get("result").is_some(), "write must auto-allow: {response}");
    assert_eq!(fs::read_to_string(&file).unwrap(), "auto\n");
    assert!(app.agents.approvals.is_empty());
}

#[test]
fn unanswered_write_approval_fail_closes_when_configured() {
    let temp = tempfile::tempdir().unwrap();
    let file = temp.path().join("auto-denied.txt");
    let path = file.to_string_lossy().to_string();
    let script = base_script().emit(write_text_file(103, "s1", &path, "denied\n"));
    let (mut app, fake) = agents_app_in(&temp, script);
    app.config.agents.approval.on_timeout = crate::config::AgentApprovalTimeoutAction::Deny;
    open_pane_and_wait_ready(&mut app);
    wait_until(&mut app, "write approval appears", |app| app.agents.approvals.front().is_some());

    let rows = rendered_rows(&app);
    assert!(
        rows.iter().any(|row| row.contains("timeout: auto-deny in 30s")),
        "fail-close countdown must say auto-deny: {rows:#?}"
    );

    app.trust_clock.advance(Duration::from_millis(PROMPT_TIMEOUT_MS + 1));
    wait_until(&mut app, "write denied on timeout", |_| {
        fake.agent().response_with_id(103).is_some()
    });
    let response = fake.agent().response_with_id(103).expect("write response");
    assert!(response.get("error").is_some(), "write must be denied: {response}");
    assert!(!file.exists(), "denied timeout must not create the file");
    assert!(app.agents.approvals.is_empty());
}

#[test]
fn zero_bridge_prompt_timeout_keeps_waiting() {
    let temp = tempfile::tempdir().unwrap();
    let file = temp.path().join("waiting.txt");
    let path = file.to_string_lossy().to_string();
    let script = base_script().emit(write_text_file(103, "s1", &path, "waiting\n"));
    let (mut app, fake) = agents_app_in(&temp, script);
    app.config.agents.approval.prompt_timeout_ms = 0;
    open_pane_and_wait_ready(&mut app);
    wait_until(&mut app, "write approval appears", |app| app.agents.approvals.front().is_some());

    app.trust_clock.advance(Duration::from_secs(3_600));
    app.pump_agents();
    assert_eq!(app.agents.approvals.len(), 1);
    assert!(fake.agent().response_with_id(103).is_none());
    let rows = rendered_rows(&app);
    assert!(!rows.iter().any(|row| row.contains("timeout: auto-")), "{rows:#?}");
}
