//! Zero-config onboarding: detected-agent picker, inline trust, and
//! sessionless `/help` / `/status`.
use super::*;
use crate::agent_discovery::{DiscoveredAgent, DiscoveredKind};
use crate::workspace_trust::{WorkspaceTrustDecision, WorkspaceTrustStore};
use std::sync::mpsc;

fn known_cli(id: &str, display: &str) -> DiscoveredAgent {
    DiscoveredAgent {
        id: id.to_owned(),
        display_name: display.to_owned(),
        command: PathBuf::from(format!("/detected/{id}")),
        args: vec![String::from("acp")],
        kind: DiscoveredKind::KnownAcpCli,
        file_name: id.to_owned(),
    }
}

fn zero_config_app(temp: &tempfile::TempDir) -> App {
    fs::write(temp.path().join(".ee.toml"), "[agents]\nenabled = true\n").unwrap();
    let _cwd_lock = crate::config::test_cwd_lock().lock().unwrap();
    let _cwd_restore = CurrentDirGuard::capture();
    std::env::set_current_dir(temp.path()).unwrap();
    let mut app = App::from_path(None).unwrap();
    app.config.agents.servers.clear();
    app.config.agents.default_agent = None;
    app
}

#[test]
fn zero_config_pane_opens_detected_agents_and_registry_picker() {
    let temp = tempfile::tempdir().unwrap();
    let mut app = zero_config_app(&temp);
    app.agents.test_discovered_agents = Some(vec![
        DiscoveredAgent {
            id: String::from("alpha"),
            display_name: String::from("Alpha Agent"),
            command: temp.path().join("ee-agent-alpha"),
            args: Vec::new(),
            kind: DiscoveredKind::EeAgent,
            file_name: String::from("ee-agent-alpha"),
        },
        known_cli("opencode", "OpenCode"),
    ]);

    run_ex(&mut app, "agents");

    let picker = app.picker.as_ref().expect("zero config opens the setup picker");
    assert_eq!(picker.kind, crate::picker::PickerKind::AgentSetup);
    let rows = picker.visible_items_range(0, picker.visible_count());
    assert_eq!(rows.len(), 3, "{rows:?}");
    assert!(rows[0].contains("Alpha Agent"), "{rows:?}");
    assert!(rows[1].contains("OpenCode"), "{rows:?}");
    assert!(rows[2].contains("Browse ACP registry"), "{rows:?}");
    assert!(app.agents.threads.is_empty());
    assert!(app.agents.pending_sessions.is_empty());
}

#[test]
fn selecting_a_detected_agent_starts_a_session_and_offers_inline_trust() {
    let temp = tempfile::tempdir().unwrap();
    let mut app = zero_config_app(&temp);
    pin_workspace_root(&mut app, &temp);
    let state_base = temp.path().join(".ee-test-state");
    fs::create_dir_all(&state_base).unwrap();
    app.agents.test_trust_store_base = Some(state_base.clone());
    app.agents.test_discovered_agents = Some(vec![known_cli("detected-one", "Detected One")]);
    app.agents.test_setup_config_write = Some(Ok(temp.path().join("config.toml")));
    app.agents.test_setup_server = Some(crate::config::AgentServerSettings {
        label: None,
        command: String::from("unused"),
        args: vec![String::from("acp")],
        env: Default::default(),
        cwd: None,
        protocol: crate::config::AgentProtocol::V1,
        mcp_servers: None,
        runtime: Default::default(),
    });
    let fake = ScriptedFake::new(base_script());
    app.agents.test_fake_transports.insert(String::from("detected-one"), Arc::new(fake.clone()));

    run_ex(&mut app, "agents");
    assert_eq!(
        app.picker.as_ref().map(|picker| picker.kind),
        Some(crate::picker::PickerKind::AgentSetup)
    );
    press(&mut app, KeyCode::Enter, KeyModifiers::NONE);

    assert!(app.config.agents.servers.contains_key("detected-one"));
    assert_eq!(app.config.agents.default_agent.as_deref(), Some("detected-one"));
    assert!(app.picker.is_none(), "confirm closes the setup picker");
    assert!(
        app.agents.pending_sessions.len() == 1,
        "session request missing; launch_failures={:?} error={:?} status={:?}",
        app.agents.launch_failures,
        app.agents.error,
        app.backend.status_message
    );
    assert_eq!(app.agents.setup_trust_pending.as_deref(), Some("detected-one"));
    assert!(app.agents.startup_trust_notice.is_some());

    wait_until(&mut app, "detected agent session", |app| {
        app.agents.threads.len() == 1 && session_thread_established(app.agents.threads[0].state)
    });
    assert!(fake.handle.lock().unwrap().is_some(), "session used the detected agent");

    press(&mut app, KeyCode::Char('y'), KeyModifiers::NONE);
    let decision = WorkspaceTrustStore::at(&state_base, temp.path()).unwrap().decision().unwrap();
    assert_eq!(decision, Some(WorkspaceTrustDecision::Trusted));
    assert!(app.agents.setup_trust_pending.is_none());
    assert!(
        app.backend.status_message.as_deref().unwrap_or_default().contains("workspace trusted"),
        "{:?}",
        app.backend.status_message
    );
}

fn app_with_pending_setup_trust(temp: &tempfile::TempDir) -> (App, PathBuf) {
    let mut app = zero_config_app(temp);
    pin_workspace_root(&mut app, temp);
    let state_base = temp.path().join(".ee-test-state");
    fs::create_dir_all(&state_base).unwrap();
    app.agents.test_trust_store_base = Some(state_base.clone());
    app.agents.test_discovered_agents = Some(vec![known_cli("detected-one", "Detected One")]);
    app.agents.test_setup_config_write = Some(Ok(temp.path().join("config.toml")));
    app.agents.test_setup_server = Some(crate::config::AgentServerSettings {
        label: None,
        command: String::from("unused"),
        args: vec![String::from("acp")],
        env: Default::default(),
        cwd: None,
        protocol: crate::config::AgentProtocol::V1,
        mcp_servers: None,
        runtime: Default::default(),
    });
    let fake = ScriptedFake::new(base_script());
    app.agents.test_fake_transports.insert(String::from("detected-one"), Arc::new(fake));

    run_ex(&mut app, "agents");
    press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    wait_until(&mut app, "detected agent session", |app| {
        app.agents.threads.len() == 1 && session_thread_established(app.agents.threads[0].state)
    });
    assert!(app.agents.setup_trust_pending.is_some());
    (app, state_base)
}

#[test]
fn modified_trust_keys_are_composer_input_not_trust_answers() {
    for modifier in [KeyModifiers::CONTROL, KeyModifiers::ALT, KeyModifiers::SUPER] {
        let temp = tempfile::tempdir().unwrap();
        let (mut app, state_base) = app_with_pending_setup_trust(&temp);
        press(&mut app, KeyCode::Char('y'), modifier);
        assert!(
            app.agents.setup_trust_pending.is_some(),
            "{modifier:?}+y must not answer workspace trust"
        );
        assert_eq!(
            WorkspaceTrustStore::at(&state_base, temp.path()).unwrap().decision().unwrap(),
            None,
            "{modifier:?}+y must not persist a decision"
        );
    }
}

#[test]
fn active_overlays_own_the_trust_shortcut() {
    let temp = tempfile::tempdir().unwrap();
    let (mut app, state_base) = app_with_pending_setup_trust(&temp);

    app.agents.mode_selection = Some(crate::app::agent_pane::ModeSelectionPrompt {
        thread_index: 0,
        options: Vec::new(),
        selected: 0,
    });
    press(&mut app, KeyCode::Char('y'), KeyModifiers::NONE);
    assert!(app.agents.setup_trust_pending.is_some(), "mode picker owns y");
    app.agents.mode_selection = None;

    app.agents.approval_mode_confirmation =
        Some(crate::app::agent_pane::ApprovalModeConfirmation {
            thread_index: 0,
            session_id: String::from("s1"),
        });
    press(&mut app, KeyCode::Char('n'), KeyModifiers::NONE);
    assert!(app.agents.setup_trust_pending.is_some(), "confirmation owns n");
    app.agents.approval_mode_confirmation = None;

    if let Some(thread) = app.agents.threads.first_mut() {
        thread.prompt_editor_snapshot = Some(String::new());
    }
    press(&mut app, KeyCode::Char('s'), KeyModifiers::NONE);
    assert!(app.agents.setup_trust_pending.is_some(), "prompt editor owns s");
    assert!(app.agents.session_workspace_trust.is_none());
    assert_eq!(
        WorkspaceTrustStore::at(&state_base, temp.path()).unwrap().decision().unwrap(),
        None
    );
}

#[test]
fn hidden_trust_banner_never_consumes_keys() {
    let temp = tempfile::tempdir().unwrap();
    let (mut app, _state_base) = app_with_pending_setup_trust(&temp);
    app.agents.trust_banner_visible.set(false);
    press(&mut app, KeyCode::Char('y'), KeyModifiers::NONE);
    assert!(
        app.agents.setup_trust_pending.is_some(),
        "a hidden banner must never capture trust keys"
    );
}

#[test]
fn setup_trust_persist_clears_session_grant_and_undecided_flag() {
    let temp = tempfile::tempdir().unwrap();
    let (mut app, state_base) = app_with_pending_setup_trust(&temp);
    app.agents.session_workspace_trust = Some(app.primary_workspace_identity());
    app.agents.workspace_trust_undecided = true;

    press(&mut app, KeyCode::Char('n'), KeyModifiers::NONE);
    assert!(app.agents.session_workspace_trust.is_none());
    assert!(!app.agents.workspace_trust_undecided);
    assert_eq!(
        WorkspaceTrustStore::at(&state_base, temp.path()).unwrap().decision().unwrap(),
        Some(WorkspaceTrustDecision::Untrusted)
    );
}

#[test]
fn trust_shortcut_never_swallows_a_non_empty_draft() {
    let temp = tempfile::tempdir().unwrap();
    let mut app = zero_config_app(&temp);
    pin_workspace_root(&mut app, &temp);
    let state_base = temp.path().join(".ee-test-state");
    fs::create_dir_all(&state_base).unwrap();
    app.agents.test_trust_store_base = Some(state_base.clone());
    app.agents.test_discovered_agents = Some(vec![known_cli("detected-one", "Detected One")]);
    app.agents.test_setup_config_write = Some(Ok(temp.path().join("config.toml")));
    app.agents.test_setup_server = Some(crate::config::AgentServerSettings {
        label: None,
        command: String::from("unused"),
        args: vec![String::from("acp")],
        env: Default::default(),
        cwd: None,
        protocol: crate::config::AgentProtocol::V1,
        mcp_servers: None,
        runtime: Default::default(),
    });
    let fake = ScriptedFake::new(base_script());
    app.agents.test_fake_transports.insert(String::from("detected-one"), Arc::new(fake));

    run_ex(&mut app, "agents");
    press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    wait_until(&mut app, "detected agent session", |app| {
        app.agents.threads.len() == 1 && session_thread_established(app.agents.threads[0].state)
    });
    assert!(app.agents.setup_trust_pending.is_some());

    type_text(&mut app, "keep me");
    assert_eq!(app.agents.threads[0].draft, "keep me");
    press(&mut app, KeyCode::Char('y'), KeyModifiers::NONE);

    assert!(
        app.agents.setup_trust_pending.is_some(),
        "a typed draft must keep the trust shortcut inert"
    );
    assert_eq!(
        WorkspaceTrustStore::at(&state_base, temp.path()).unwrap().decision().unwrap(),
        None,
        "y must be composer input, not a trust grant"
    );
    assert_eq!(app.agents.threads[0].draft, "keep mey");
}

#[test]
fn initial_trust_context_refresh_preserves_session_workspace_trust() {
    let (mut app, _temp, _fake) = fake_agents_app(base_script());
    let identity = app.primary_workspace_identity();
    app.agents.trust_workspace_root.replace(None);
    app.agents.session_workspace_trust = Some(identity);

    app.refresh_workspace_trust_context_if_changed();

    assert_eq!(
        app.agents.session_workspace_trust,
        Some(identity),
        "the first evaluation establishes the workspace; it must not clear a grant for it"
    );
}

#[test]
fn repo_switch_clears_session_workspace_trust() {
    let (mut app, temp, _fake) = fake_agents_app(base_script());
    app.agents.session_workspace_trust = Some(app.primary_workspace_identity());
    // Simulate a previous evaluation of a different repository.
    app.agents.trust_workspace_root.replace(Some(temp.path().join("other-repo")));

    app.refresh_workspace_trust_context_if_changed();

    assert!(
        app.agents.session_workspace_trust.is_none(),
        "a session grant never survives a repository switch"
    );
}

#[test]
fn registry_results_replace_the_picker_with_a_back_row_and_agent_rows() {
    let temp = tempfile::tempdir().unwrap();
    let mut app = zero_config_app(&temp);
    app.agents.test_discovered_agents = Some(Vec::new());

    run_ex(&mut app, "agents");
    assert_eq!(
        app.picker.as_ref().map(|picker| picker.kind),
        Some(crate::picker::PickerKind::AgentSetup)
    );

    let registry = serde_json::from_str(
        r#"{"id":"alpha","name":"Alpha","version":"1.0.0","description":"Alpha agent","distribution":{"npx":{"package":"alpha@1.0.0"}}}"#,
    )
    .unwrap();
    let (tx, rx) = mpsc::channel();
    tx.send(Ok(vec![registry])).unwrap();
    app.agents.setup_registry_pending = Some(rx);

    app.pump_agents();

    let picker = app.picker.as_ref().expect("registry page replaces the picker");
    assert_eq!(picker.kind, crate::picker::PickerKind::AgentSetup);
    let rows = picker.visible_items_range(0, picker.visible_count());
    assert_eq!(rows.len(), 2, "{rows:?}");
    assert!(rows[0].contains("← Back to detected agents"), "{rows:?}");
    assert!(rows[1].contains("Alpha 1.0.0"), "{rows:?}");
    assert!(app.agents.setup_registry_pending.is_none());
}

#[test]
fn inline_workspace_trust_persists_yes_and_no() {
    for (key, expected) in [
        (KeyCode::Char('y'), WorkspaceTrustDecision::Trusted),
        (KeyCode::Char('n'), WorkspaceTrustDecision::Untrusted),
    ] {
        let temp = tempfile::tempdir().unwrap();
        let mut app = zero_config_app(&temp);
        pin_workspace_root(&mut app, &temp);
        let state_base = temp.path().join(".ee-test-state");
        fs::create_dir_all(&state_base).unwrap();
        app.agents.test_trust_store_base = Some(state_base.clone());
        app.agents.workspace_trust_undecided = true;

        run_ex(&mut app, "agents");
        assert!(app.agents.pending_workspace_trust.is_some());
        assert!(app.picker.is_none());
        assert!(
            app.backend
                .status_message
                .as_deref()
                .unwrap_or_default()
                .contains("workspace trust needed")
        );

        press(&mut app, key, KeyModifiers::NONE);
        assert!(app.agents.pending_workspace_trust.is_none());
        assert!(!app.agents.workspace_trust_undecided);
        let decision =
            WorkspaceTrustStore::at(&state_base, temp.path()).unwrap().decision().unwrap();
        assert_eq!(decision, Some(expected));
        assert_eq!(
            app.picker.as_ref().map(|picker| picker.kind),
            Some(crate::picker::PickerKind::AgentSetup),
            "resume opens onboarding for zero servers"
        );
    }
}

#[test]
fn inline_workspace_trust_session_answer_does_not_persist() {
    let temp = tempfile::tempdir().unwrap();
    let mut app = zero_config_app(&temp);
    pin_workspace_root(&mut app, &temp);
    let state_base = temp.path().join(".ee-test-state");
    fs::create_dir_all(&state_base).unwrap();
    app.agents.test_trust_store_base = Some(state_base.clone());
    app.agents.workspace_trust_undecided = true;

    run_ex(&mut app, "agents");
    press(&mut app, KeyCode::Char('s'), KeyModifiers::NONE);

    assert!(app.agents.session_workspace_trust.is_some());
    assert!(app.agents.pending_workspace_trust.is_none());
    let decision = WorkspaceTrustStore::at(&state_base, temp.path()).unwrap().decision().unwrap();
    assert_eq!(decision, None, "session trust is never written to disk");
    assert!(app.workspace_trusted(), "session trust unblocks workspace launches");
}

#[test]
fn help_and_status_answer_without_an_active_session() {
    let temp = tempfile::tempdir().unwrap();
    let mut app = zero_config_app(&temp);
    app.agents.test_discovered_agents = Some(Vec::new());

    run_ex(&mut app, "agents");
    press(&mut app, KeyCode::Esc, KeyModifiers::NONE);

    type_text(&mut app, "/help");
    press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    let picker = app.picker.as_ref().expect("/help opens the command picker");
    assert_eq!(picker.kind, crate::picker::PickerKind::Help);
    assert!(
        picker
            .visible_items_range(0, picker.visible_count())
            .iter()
            .any(|row| row.contains("/help"))
    );
    press(&mut app, KeyCode::Esc, KeyModifiers::NONE);

    type_text(&mut app, "/status");
    press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    let status = app.backend.status_message.clone().unwrap_or_default();
    assert!(status.contains("no active agent session"), "{status}");
    assert!(status.contains("servers=0"), "{status}");
    assert!(status.contains("trust=undecided"), "{status}");
    assert!(app.agents.threads.is_empty());
}
