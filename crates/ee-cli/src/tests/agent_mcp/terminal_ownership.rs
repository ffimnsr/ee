use super::*;

use crate::app::ApprovalChoice;
use crate::workspace_trust::{WorkspaceTrustDecision, WorkspaceTrustStore};

fn grant_workspace_terminal(app: &mut App, temp: &tempfile::TempDir) {
    let base = temp.path().join(".ee-test-trusted-state");
    std::fs::create_dir_all(&base).unwrap();
    app.agents.test_trust_store_base = Some(base.clone());
    let store = WorkspaceTrustStore::at(&base, temp.path()).unwrap();
    store.set_decision(WorkspaceTrustDecision::Trusted).unwrap();
    store.set_terminal_execution(true).unwrap();
    app.reload_workspace_trust_store().unwrap();
    app.agents.test_sandbox_available = Some(true);
}

fn acp_native_terminal_open(app: &mut App, scope: &str, name: &str) -> String {
    let (tx, mut rx) = tokio::sync::oneshot::channel();
    app.agents
        .bridge_tx
        .send(crate::app::BridgeUiMessage::ProxyTool {
            route: crate::app::agents_mcp::ProxyRoute::AcpNative,
            call: crate::app::agents_mcp::ProxyToolCall::TerminalOpen {
                session_id: scope.to_owned(),
                request: ee_mcp::TerminalOpenParams {
                    command: None,
                    args: Vec::new(),
                    cwd: None,
                    env: Vec::new(),
                    cols: Some(80),
                    rows: Some(24),
                    name: Some(name.to_owned()),
                },
            },
            reply: tx,
        })
        .expect("send ACP-native terminal open");
    let deadline = Instant::now() + WAIT;
    loop {
        app.pump_agents();
        let _ = app.backend.drain_events();
        match rx.try_recv() {
            Ok(Ok(ee_agent_host::ClientRequestResponse::ProxyValue(Value::String(id)))) => {
                return id;
            }
            Ok(Ok(_)) => panic!("ACP-native terminal open returned unexpected payload"),
            Ok(Err(error)) => panic!("ACP-native terminal open failed: {error}"),
            Err(tokio::sync::oneshot::error::TryRecvError::Empty) => {}
            Err(tokio::sync::oneshot::error::TryRecvError::Closed) => {
                panic!("ACP-native terminal open reply dropped")
            }
        }
        assert!(Instant::now() < deadline, "timed out waiting for ACP-native terminal open");
        thread::sleep(Duration::from_millis(5));
    }
}

fn receive_proxy_reply_pumped(app: &mut App, stream: &mut UnixStream) -> Value {
    let mut reader = stream.try_clone().expect("clone proxy stream");
    let (tx, rx) = mpsc::channel();
    let handle = thread::spawn(move || {
        let _ = tx.send(proxy_recv(&mut reader));
    });
    let deadline = Instant::now() + WAIT;
    loop {
        app.pump_agents();
        let _ = app.backend.drain_events();
        if let Ok(reply) = rx.try_recv() {
            handle.join().expect("proxy reply reader thread");
            return reply;
        }
        assert!(Instant::now() < deadline, "timed out waiting for proxy reply");
        thread::sleep(Duration::from_millis(5));
    }
}

fn proxy_call_pumped(app: &mut App, stream: &mut UnixStream, id: u64, frame: Value) -> Value {
    proxy_send(stream, id, frame);
    receive_proxy_reply_pumped(app, stream)
}

fn error_message(reply: &Value) -> String {
    reply["result"]["error"]["message"].as_str().unwrap_or_default().to_string()
}

#[test]
fn acp_native_terminal_open_observes_session_registered_in_same_pump_pass() {
    let script = acp_connect_script(json!({
        "name": "ee_terminal_open",
        "arguments": { "command": "true", "args": [] }
    }));
    let (mut app, _temp, _fake) = mcp_app(script, false, true);
    run_ex(&mut app, "agents");
    app.config.agents.read_only_modes.clear();

    // Hold the pane pump while the host finishes `session/new` and the fake
    // agent immediately issues the ACP-native MCP `terminal_open` call. Both
    // the session reply and the bridge tool request are queued before the
    // first pump pass; taking and re-queueing the bridge message keeps them
    // in deterministic order without pumping the pane.
    let deadline = Instant::now() + WAIT;
    let bridge_message = loop {
        match app.agents.bridge_rx.try_recv() {
            Ok(
                message @ crate::app::BridgeUiMessage::ProxyTool {
                    call: crate::app::agents_mcp::ProxyToolCall::TerminalOpen { .. },
                    ..
                },
            ) => break message,
            Ok(_) => {}
            Err(mpsc::TryRecvError::Empty) => {
                assert!(Instant::now() < deadline, "terminal_open never reached bridge");
                thread::sleep(Duration::from_millis(5));
            }
            Err(mpsc::TryRecvError::Disconnected) => panic!("bridge disconnected"),
        }
    };
    assert!(app.agents.threads.is_empty(), "session reply must still be pending");
    app.agents.bridge_tx.send(bridge_message).expect("requeue bridge tool call");

    app.pump_agents();

    assert_eq!(app.agents.threads.len(), 1, "session reply must register first");
    assert_eq!(app.agents.threads[0].session_id, "s1");
    let prompt = app.agents.approvals.front().expect("terminal open approval queued");
    assert!(prompt.title.contains("terminal/open"), "unexpected prompt: {}", prompt.title);
    assert!(
        app.agents.proxy_terminal_owners.values().any(|owner| owner.session_id == "s1"),
        "proxy scope must bind to the just-registered session"
    );
    assert_eq!(app.agents.terminals.tracked_count(), 0, "approval must precede spawn");
    app.shutdown_agents();
}

fn two_session_prompt_script() -> FakeAgentScript {
    FakeAgentScript::new()
        .wait_for("initialize")
        .respond(json!({ "protocolVersion": 1, "agentCapabilities": {} }))
        .wait_for("session/new")
        .respond(json!({ "sessionId": "s1" }))
        .wait_for("session/set_mode")
        .respond(json!({}))
        .wait_for("session/new")
        .respond(json!({ "sessionId": "s2" }))
        .wait_for("session/set_mode")
        .respond(json!({}))
        .wait_for("session/prompt")
        .wait_for("session/cancel")
        .wait_for("session/prompt")
        .wait_for("session/cancel")
}

fn open_second_session(app: &mut App) {
    type_text(app, "/new_thread");
    press(app, KeyCode::Enter, KeyModifiers::NONE);
    wait_until(app, "second session ready", |app| {
        app.agents.threads.len() == 2 && app.agents.threads[1].state == ThreadUiState::Ready
    });
}

#[test]
fn proxy_terminal_owner_binds_stably_isolates_sessions_and_cleans_up() {
    let (mut app, temp, fake) = mcp_app(two_session_prompt_script(), false, true);
    open_pane_and_wait_ready(&mut app);
    open_second_session(&mut app);
    grant_workspace_terminal(&mut app, &temp);
    app.config.agents.read_only_modes.clear();

    let mut stream_a = connect_proxy(&app);
    let mut stream_b = connect_proxy(&app);

    // Two idle sessions sharing one agent process resolve deterministically
    // to the focused session instead of blocking every terminal tool.
    let initial =
        proxy_call_pumped(&mut app, &mut stream_a, 1, json!({ "method": "terminal_list" }));
    assert!(
        error_message(&initial).is_empty(),
        "focused-session fallback must serve terminal_list: {initial}"
    );
    let active_session = app.agents.threads
        [app.agents.active_thread_index().expect("active session")]
    .session_id
    .clone();
    assert!(
        app.agents.proxy_terminal_owners.values().any(|owner| owner.session_id == active_session),
        "proxy scope must bind to the focused session while ownership is ambiguous"
    );

    app.focus_thread(0);
    type_text(&mut app, "turn one");
    press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    wait_until(&mut app, "first turn running", |app| {
        app.agents.threads[0].host.is_turn_running()
            && fake.agent().requests_by_method("session/prompt").len() == 1
    });

    let open_a = proxy_call_pumped(
        &mut app,
        &mut stream_a,
        2,
        json!({ "method": "terminal_open", "cols": 80, "rows": 24, "name": "pty-a" }),
    );
    let id_a = open_a["result"]["value"].as_str().expect("terminal A id").to_string();
    let owner_a = app
        .agents
        .proxy_terminal_owners
        .values()
        .find(|owner| owner.session_id == "s1")
        .cloned()
        .expect("scope A bound to s1");
    assert_eq!(owner_a.agent_id, "fake");
    assert!(app.agents.terminals.ensure_owner(&id_a, &owner_a).is_ok());
    assert!(app.agents.approvals.is_empty());

    // Turn cancel preserves the interactive PTY and its stable owner binding.
    run_agent_slash(&mut app, "/stop");
    wait_until(&mut app, "first turn cancelled", |app| {
        app.agents.threads[0].state == ThreadUiState::Ready && app.agents.pending_cancels.is_empty()
    });
    wait_until(&mut app, "first cancel reached fake", |_| {
        fake.agent().log_contains("\"method\":\"session/cancel\"")
    });
    assert!(app.agents.terminals.ensure_owner(&id_a, &owner_a).is_ok());
    assert_eq!(app.agents.terminals.tracked_count(), 1);

    app.focus_thread(1);
    type_text(&mut app, "turn two");
    press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    wait_until(&mut app, "second turn running", |app| {
        app.agents.threads[1].host.is_turn_running()
            && fake.agent().requests_by_method("session/prompt").len() == 2
    });

    let open_b = proxy_call_pumped(
        &mut app,
        &mut stream_b,
        3,
        json!({ "method": "terminal_open", "cols": 100, "rows": 30, "name": "pty-b" }),
    );
    let id_b = open_b["result"]["value"].as_str().expect("terminal B id").to_string();
    assert_ne!(id_a, id_b);
    let owner_b = app
        .agents
        .proxy_terminal_owners
        .values()
        .find(|owner| owner.session_id == "s2")
        .cloned()
        .expect("scope B bound to s2");
    assert!(app.agents.terminals.ensure_owner(&id_b, &owner_b).is_ok());
    assert_eq!(app.agents.terminals.tracked_count(), 2);
    assert_eq!(
        app.agents.proxy_terminal_owners.get(&owner_scope(&app, "s1")).map(|o| &o.session_id),
        Some(&String::from("s1"))
    );

    run_agent_slash(&mut app, "/stop");
    wait_until(&mut app, "second turn cancelled", |app| {
        app.agents.threads[1].state == ThreadUiState::Ready && app.agents.pending_cancels.is_empty()
    });

    // Cross-session operations fail closed on every terminal tool.
    for (id, frame) in [
        (4, json!({ "method": "terminal_output", "terminal_id": id_b })),
        (5, json!({ "method": "terminal_input", "terminal_id": id_b, "input": "x" })),
        (6, json!({ "method": "terminal_resize", "terminal_id": id_b, "cols": 60, "rows": 20 })),
        (7, json!({ "method": "terminal_screen", "terminal_id": id_b })),
        (
            8,
            json!({
                "method": "terminal_wait_activity",
                "terminal_id": id_b,
                "timeout_ms": 10
            }),
        ),
        (9, json!({ "method": "terminal_kill", "terminal_id": id_b })),
        (10, json!({ "method": "terminal_release", "terminal_id": id_b })),
    ] {
        let reply = proxy_call_pumped(&mut app, &mut stream_a, id, frame);
        assert!(
            error_message(&reply).contains("terminal_not_owned"),
            "session A must not operate session B's terminal: {reply}"
        );
    }

    // UI listing resolves only the active session's MCP-created terminals.
    run_agent_slash(&mut app, "/ps");
    let active_b_status = app.backend.status_message.clone().unwrap_or_default();
    assert!(active_b_status.contains(&id_b), "/ps must list session B: {active_b_status}");
    assert!(!active_b_status.contains(&id_a), "/ps must hide session A: {active_b_status}");
    run_agent_slash(&mut app, "/terminals");
    let terminals_status = app.backend.status_message.clone().unwrap_or_default();
    assert!(terminals_status.contains(&id_b), "/terminals must list session B: {terminals_status}");
    assert!(
        !terminals_status.contains(&id_a),
        "/terminals must hide session A: {terminals_status}"
    );
    assert!(terminals_status.contains("[pty]"), "kind missing: {terminals_status}");
    assert!(terminals_status.contains("name:pty-b"), "name missing: {terminals_status}");
    assert!(terminals_status.contains("running"), "state missing: {terminals_status}");
    assert!(terminals_status.contains("100x30"), "geometry missing: {terminals_status}");
    assert!(terminals_status.contains("elapsed:"), "elapsed missing: {terminals_status}");
    assert!(terminals_status.contains("output:"), "output total missing: {terminals_status}");
    run_agent_slash(&mut app, &format!("/terminal attach {id_b}"));
    let attach = app.agents.terminal_attach.view.as_ref().expect("v2 MCP PTY attaches");
    assert_eq!(attach.terminal_id, id_b);
    assert_eq!(attach.owner, owner_b);
    assert_eq!(attach.display_name(), "pty-b");
    press(&mut app, KeyCode::Esc, KeyModifiers::NONE);
    assert!(!app.agents.terminal_attach.is_open());
    run_agent_slash(&mut app, &format!("/stop {id_a}"));
    assert!(
        app.backend
            .status_message
            .as_deref()
            .is_some_and(|status| status.contains("terminal_not_owned")),
        "/stop must reject the foreign session terminal: {:?}",
        app.backend.status_message
    );

    app.focus_thread(0);
    run_agent_slash(&mut app, "/ps");
    let active_a_status = app.backend.status_message.clone().unwrap_or_default();
    assert!(active_a_status.contains(&id_a), "/ps must list session A: {active_a_status}");
    assert!(!active_a_status.contains(&id_b), "/ps must hide session B: {active_a_status}");
    run_agent_slash(&mut app, &format!("/terminal attach {id_b}"));
    assert!(
        app.backend
            .status_message
            .as_deref()
            .is_some_and(|status| status.contains("terminal_not_owned")),
        "session A must not attach session B's terminal: {:?}",
        app.backend.status_message
    );
    assert!(!app.agents.terminal_attach.is_open());

    // Closing one proxy connection kills only the terminals created through it.
    drop(stream_a);
    wait_until(&mut app, "proxy A cleanup", |app| {
        app.agents.terminals.tracked_count() == 1
            && !app.agents.proxy_terminal_owners.values().any(|owner| owner.session_id == "s1")
    });
    assert!(app.agents.terminals.ensure_owner(&id_b, &owner_b).is_ok());

    app.focus_thread(1);
    run_agent_slash(&mut app, &format!("/stop {id_b}"));
    assert!(
        app.backend
            .status_message
            .as_deref()
            .is_some_and(|status| status.contains("terminal stop requested")),
        "/stop must resolve session B's MCP-created terminal: {:?}",
        app.backend.status_message
    );

    app.shutdown_agents();
    assert_eq!(app.agents.terminals.tracked_count(), 0);
    assert!(app.agents.proxy_terminal_owners.is_empty());
    assert!(app.agents.proxy_terminal_ids.is_empty());
}

fn owner_scope(app: &App, session_id: &str) -> String {
    app.agents
        .proxy_terminal_owners
        .iter()
        .find_map(|(scope, owner)| (owner.session_id == session_id).then(|| scope.clone()))
        .expect("session has a bound proxy scope")
}

#[test]
fn acp_native_shared_scope_rebinds_to_running_session() {
    let (mut app, temp, fake) = mcp_app(two_session_prompt_script(), false, true);
    open_pane_and_wait_ready(&mut app);
    open_second_session(&mut app);
    grant_workspace_terminal(&mut app, &temp);
    app.config.agents.read_only_modes.clear();
    let scope = "ee-mcp:ee-mcp-proxy:fake:0";

    app.focus_thread(0);
    type_text(&mut app, "turn one");
    press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    wait_until(&mut app, "first turn running", |app| {
        app.agents.threads[0].host.is_turn_running()
            && fake.agent().requests_by_method("session/prompt").len() == 1
    });

    let id_a = acp_native_terminal_open(&mut app, scope, "acp-pty-a");
    let owner_a = app
        .agents
        .proxy_terminal_owners
        .get(scope)
        .cloned()
        .expect("shared scope bound to first session");
    assert_eq!(owner_a.session_id, "s1");
    assert!(app.agents.terminals.ensure_owner(&id_a, &owner_a).is_ok());

    run_agent_slash(&mut app, "/stop");
    wait_until(&mut app, "first turn cancelled", |app| {
        app.agents.threads[0].state == ThreadUiState::Ready && app.agents.pending_cancels.is_empty()
    });
    wait_until(&mut app, "first cancel reached fake", |_| {
        fake.agent().log_contains("\"method\":\"session/cancel\"")
    });

    app.focus_thread(1);
    type_text(&mut app, "turn two");
    press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    wait_until(&mut app, "second turn running", |app| {
        app.agents.threads[1].host.is_turn_running()
            && fake.agent().requests_by_method("session/prompt").len() == 2
    });

    let id_b = acp_native_terminal_open(&mut app, scope, "acp-pty-b");
    let owner_b = app
        .agents
        .proxy_terminal_owners
        .get(scope)
        .cloned()
        .expect("shared scope rebound to second session");
    assert_eq!(owner_b.session_id, "s2");
    assert_ne!(id_a, id_b);
    assert!(app.agents.terminals.ensure_owner(&id_b, &owner_b).is_ok());
    assert!(
        app.agents.terminals.ensure_owner(&id_b, &owner_a).is_err(),
        "second session terminal must not inherit first session owner"
    );
    assert!(app.agents.terminals.ensure_owner(&id_a, &owner_a).is_ok());
    assert_eq!(app.agents.terminals.tracked_count(), 2);

    run_agent_slash(&mut app, "/stop");
    wait_until(&mut app, "second turn cancelled", |app| {
        app.agents.threads[1].state == ThreadUiState::Ready && app.agents.pending_cancels.is_empty()
    });
    app.shutdown_agents();
    assert_eq!(app.agents.terminals.tracked_count(), 0);
}

fn mode_script(current_mode_id: &str) -> FakeAgentScript {
    FakeAgentScript::new()
        .wait_for("initialize")
        .respond(json!({ "protocolVersion": 1, "agentCapabilities": {} }))
        .wait_for("session/new")
        .respond(json!({
            "sessionId": "s1",
            "modes": {
                "currentModeId": current_mode_id,
                "availableModes": [
                    { "id": "ask", "name": "Ask" },
                    { "id": "write", "name": "Write" }
                ]
            }
        }))
        .wait_for("session/set_mode")
        .respond(json!({}))
}

#[test]
fn terminal_open_read_only_denies_without_prompt() {
    let (mut app, temp, _fake) = mcp_app(mode_script("ask"), false, true);
    open_pane_and_wait_ready(&mut app);
    grant_workspace_terminal(&mut app, &temp);
    let mut stream = connect_proxy(&app);

    let open = proxy_call_pumped(
        &mut app,
        &mut stream,
        1,
        json!({ "method": "terminal_open", "cols": 80, "rows": 24, "name": "readonly-pty" }),
    );
    assert!(
        error_message(&open).contains("terminal open denied in read-only mode"),
        "open must be denied in read-only mode: {open}"
    );
    assert!(app.agents.approvals.is_empty(), "read-only open must not prompt");
    assert_eq!(app.agents.terminals.tracked_count(), 0);
    app.shutdown_agents();
}

#[test]
fn terminal_input_and_resize_denied_after_read_only_mode_switch() {
    let (mut app, temp, _fake) = mcp_app(mode_script("write"), false, true);
    open_pane_and_wait_ready(&mut app);
    grant_workspace_terminal(&mut app, &temp);
    app.config.agents.read_only_modes.clear();
    let mut stream = connect_proxy(&app);

    let open = proxy_call_pumped(
        &mut app,
        &mut stream,
        1,
        json!({ "method": "terminal_open", "cols": 80, "rows": 24, "name": "writable-pty" }),
    );
    let terminal_id = open["result"]["value"].as_str().expect("terminal id").to_string();
    assert_eq!(app.agents.terminals.tracked_count(), 1);

    app.config.agents.read_only_modes.insert(String::from("write"));
    let input = proxy_call_pumped(
        &mut app,
        &mut stream,
        2,
        json!({ "method": "terminal_input", "terminal_id": terminal_id, "input": "x" }),
    );
    assert!(
        error_message(&input).contains("terminal input denied in read-only mode"),
        "input must be denied in read-only mode: {input}"
    );
    let resize = proxy_call_pumped(
        &mut app,
        &mut stream,
        3,
        json!({
            "method": "terminal_resize",
            "terminal_id": terminal_id,
            "cols": 100,
            "rows": 40
        }),
    );
    assert!(
        error_message(&resize).contains("terminal resize denied in read-only mode"),
        "resize must be denied in read-only mode: {resize}"
    );
    app.shutdown_agents();
}

#[test]
fn terminal_open_workspace_grant_covers_default_shell_and_simple_commands_only() {
    let (mut app, temp, _fake) = mcp_app(base_agent_script(), false, true);
    open_pane_and_wait_ready(&mut app);
    grant_workspace_terminal(&mut app, &temp);
    app.config.agents.read_only_modes.clear();
    let mut stream = connect_proxy(&app);

    let reserved = proxy_call_pumped(
        &mut app,
        &mut stream,
        1,
        json!({
            "method": "terminal_open",
            "env": [["EE_WORKSPACE_TRUSTED", "1"]]
        }),
    );
    assert!(
        error_message(&reserved).contains("reserved"),
        "reserved env must fail before approval: {reserved}"
    );
    assert!(app.agents.approvals.is_empty());
    assert_eq!(app.agents.terminals.tracked_count(), 0);

    let secret = proxy_call_pumped(
        &mut app,
        &mut stream,
        2,
        json!({
            "method": "terminal_open",
            "env": [["API_KEY", "secret-value"]]
        }),
    );
    assert!(
        error_message(&secret).contains("secret-like environment keys"),
        "secret-like env must fail before approval: {secret}"
    );
    assert!(app.agents.approvals.is_empty());
    assert_eq!(app.agents.terminals.tracked_count(), 0);

    proxy_send(
        &mut stream,
        3,
        json!({
            "method": "terminal_open",
            "command": "sh",
            "args": ["-c", "true"]
        }),
    );
    // Shell wrapper opens stay on explicit approval rather than auto-dispatch.
    wait_until(&mut app, "shell wrapper open prompts", |app| !app.agents.approvals.is_empty());
    assert_eq!(app.agents.terminals.tracked_count(), 0);
    app.confirm_bridge_approval_for_test(ApprovalChoice::DenyOnce);
    let wrapper = receive_proxy_reply_pumped(&mut app, &mut stream);
    assert!(wrapper["result"].get("error").is_some(), "wrapper denial: {wrapper}");
    assert_eq!(app.agents.terminals.tracked_count(), 0);

    let simple = proxy_call_pumped(
        &mut app,
        &mut stream,
        4,
        json!({
            "method": "terminal_open",
            "command": "true",
            "args": []
        }),
    );
    let terminal_id = simple["result"]["value"].as_str().expect("simple terminal id").to_string();
    assert!(terminal_id.starts_with("term-"), "{terminal_id}");
    assert!(app.agents.approvals.is_empty());
    assert_eq!(app.agents.terminals.tracked_count(), 1);
    app.shutdown_agents();
}

#[test]
fn terminal_proxy_rejects_invalid_args_and_command_kind_mismatch() {
    let (mut app, temp, _fake) = mcp_app(base_agent_script(), false, true);
    open_pane_and_wait_ready(&mut app);
    grant_workspace_terminal(&mut app, &temp);
    app.config.agents.read_only_modes.clear();
    let mut stream = connect_proxy(&app);

    let invalid_open = proxy_call_pumped(
        &mut app,
        &mut stream,
        1,
        json!({ "method": "terminal_open", "cols": 19, "rows": 24 }),
    );
    assert!(
        error_message(&invalid_open).contains("terminal cols must be 20..=400"),
        "invalid open geometry: {invalid_open}"
    );
    let invalid_resize = proxy_call_pumped(
        &mut app,
        &mut stream,
        2,
        json!({ "method": "terminal_resize", "terminal_id": "term-missing", "cols": 0, "rows": 24 }),
    );
    assert!(
        error_message(&invalid_resize).contains("terminal resize must be"),
        "invalid resize geometry: {invalid_resize}"
    );
    let invalid_id = proxy_call_pumped(
        &mut app,
        &mut stream,
        3,
        json!({ "method": "terminal_input", "terminal_id": "", "input": "x" }),
    );
    assert!(
        error_message(&invalid_id).contains("terminal_id must not be empty"),
        "invalid terminal id: {invalid_id}"
    );
    assert_eq!(app.agents.terminals.tracked_count(), 0);
    assert!(app.agents.approvals.is_empty());

    let created = proxy_call_pumped(
        &mut app,
        &mut stream,
        4,
        json!({ "method": "terminal_create", "command": "true", "args": [] }),
    );
    let command_id = created["result"]["value"].as_str().expect("command terminal id").to_string();
    for (id, frame) in [
        (5, json!({ "method": "terminal_input", "terminal_id": command_id, "input": "x" })),
        (
            6,
            json!({ "method": "terminal_resize", "terminal_id": command_id, "cols": 80, "rows": 24 }),
        ),
        (7, json!({ "method": "terminal_screen", "terminal_id": command_id })),
    ] {
        let reply = proxy_call_pumped(&mut app, &mut stream, id, frame);
        assert!(
            error_message(&reply).contains("terminal_kind_mismatch"),
            "command terminals must reject PTY operations: {reply}"
        );
    }
    app.shutdown_agents();
}
