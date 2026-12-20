//! MCP terminal-execution trust tests: a separate explicit opt-in for
//! `ee_terminal_create`/`ee_terminal_open`, never folded into general server
//! trust.

use std::fs;
use std::os::unix::net::UnixStream;
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyModifiers};
use serde_json::{Value, json};

use crate::app::App;
use crate::app::ApprovalChoice;
use crate::mcp_trust::McpTrustStore;
use crate::tests::agent_mcp::{
    base_agent_script, connect_proxy, mcp_app, open_pane_and_wait_ready, press, proxy_recv,
    proxy_send, run_agent_slash, wait_until,
};
use crate::tests::helpers::{CurrentDirGuard, run_ex};
use crate::workspace_trust::{WorkspaceTrustDecision, WorkspaceTrustStore};

fn terminal_frame(command: &str, args: Value) -> Value {
    json!({ "method": "terminal_create", "command": command, "args": args })
}

fn select_option(app: &mut App, index: usize) {
    run_ex(app, "agents");
    for _ in 0..index {
        press(app, KeyCode::Right, KeyModifiers::NONE);
    }
    press(app, KeyCode::Enter, KeyModifiers::NONE);
    if app
        .agents
        .approvals
        .front()
        .is_some_and(|prompt| prompt.allow_confirmation_preview().is_some())
    {
        press(app, KeyCode::Enter, KeyModifiers::NONE);
    }
}

#[test]
fn builtin_terminal_authority_comes_from_workspace_grant() {
    let (mut app, temp, _fake) = mcp_app(base_agent_script(), false, true);
    open_pane_and_wait_ready(&mut app);
    let _cwd_lock = crate::config::test_cwd_lock().lock().unwrap();
    let _cwd_restore = CurrentDirGuard::capture();
    std::env::set_current_dir(temp.path()).unwrap();
    let state_dir = temp.path().join("state");
    fs::create_dir_all(&state_dir).unwrap();
    app.agents.test_trust_store_base = Some(state_dir.clone());
    app.agents.test_sandbox_available = Some(true);
    app.config.agents.read_only_modes.clear();
    WorkspaceTrustStore::at(&state_dir, temp.path())
        .unwrap()
        .set_decision(WorkspaceTrustDecision::Trusted)
        .unwrap();

    let mut stream = connect_proxy(&app);
    proxy_send(&mut stream, 1, terminal_frame("git", json!(["stash"])));
    wait_until(&mut app, "terminal approval queued", |app| !app.agents.approvals.is_empty());
    let workspace_index = {
        let options = &app.agents.approvals.front().unwrap().options;
        assert!(
            options.iter().all(|(_, choice)| !matches!(
                choice,
                ApprovalChoice::AllowServer | ApprovalChoice::AllowServerExecution
            )),
            "MCP server grants never cover terminal execution"
        );
        options
            .iter()
            .position(|(_, choice)| *choice == ApprovalChoice::AllowWorkspaceTerminal)
            .unwrap_or_else(|| {
                panic!(
                    "one workspace terminal grant is offered: {:?}",
                    options.iter().map(|(label, _)| label.as_str()).collect::<Vec<_>>()
                )
            })
    };
    select_option(&mut app, workspace_index);

    wait_until(&mut app, "terminal spawned and workspace grant persisted", |app| {
        app.agents.terminals.tracked_count() == 1
            && WorkspaceTrustStore::at(&state_dir, temp.path())
                .ok()
                .and_then(|store| store.terminal_execution().ok())
                .unwrap_or(false)
    });
    let _ = proxy_recv(&mut stream);
    assert!(
        app.agents_action_log().iter().any(|entry| matches!(
            entry,
            crate::app::ActionLogEntry::TrustRuleMutation { action, .. }
                if action == "workspace-terminal-grant"
        )),
        "the workspace terminal grant must be audited: {:?}",
        app.agents_action_log()
    );

    // No MCP execute pin was written: terminal authority lives on the
    // workspace trust document only.
    assert!(
        McpTrustStore::at(&state_dir, temp.path())
            .ok()
            .and_then(|store| store.load().ok())
            .is_none_or(|trust| trust.grants().iter().all(|grant| !grant.includes_execution())),
        "terminal execution is not an MCP grant"
    );

    // From here the session runs write-mode: the workspace grant dispatches
    // only outside the read-only modes (default ask/plan).
    app.config.agents.read_only_modes.clear();

    // A different command and argument set dispatches without a prompt.
    proxy_send(&mut stream, 2, terminal_frame("git", json!(["stash", "pop"])));
    wait_until(&mut app, "second terminal auto-dispatched", |app| {
        app.agents.terminals.tracked_count() == 2 && app.agents.approvals.is_empty()
    });
    let _ = proxy_recv(&mut stream);

    // Shell wrappers stay outside the simple workspace grant and prompt.
    proxy_send(&mut stream, 3, terminal_frame("sh", json!(["-c", "echo hi"])));
    wait_until(&mut app, "shell wrapper still prompts", |app| !app.agents.approvals.is_empty());
    let prompt = app.agents.approvals.front().unwrap();
    assert!(
        prompt.options.iter().all(|(_, choice)| !matches!(
            choice,
            ApprovalChoice::AllowServer | ApprovalChoice::AllowServerExecution
        )),
        "shell wrappers never inherit terminal execution trust"
    );
    press(&mut app, KeyCode::Esc, KeyModifiers::NONE);
    wait_until(&mut app, "shell wrapper denied", |app| app.agents.approvals.is_empty());
    let _ = proxy_recv(&mut stream);
}

#[test]
fn unrestricted_workspace_grant_auto_runs_shell_command_text() {
    let (mut app, temp, _fake) = mcp_app(base_agent_script(), false, true);
    open_pane_and_wait_ready(&mut app);
    let _cwd_lock = crate::config::test_cwd_lock().lock().unwrap();
    let _cwd_restore = CurrentDirGuard::capture();
    std::env::set_current_dir(temp.path()).unwrap();
    let state_dir = temp.path().join("state");
    fs::create_dir_all(&state_dir).unwrap();
    app.agents.test_trust_store_base = Some(state_dir.clone());
    app.config.agents.read_only_modes.clear();
    let decision = WorkspaceTrustStore::at(&state_dir, temp.path()).unwrap();
    decision.set_decision(WorkspaceTrustDecision::Trusted).unwrap();
    decision.grant_terminal_execution_unrestricted().unwrap();

    let mut stream = connect_proxy(&app);
    proxy_send(&mut stream, 1, terminal_frame("printf yolo > mcp-yolo-marker", json!([])));
    wait_until(&mut app, "unrestricted MCP terminal auto-spawned", |app| {
        app.agents.terminals.tracked_count() == 1
            && app.agents.approvals.is_empty()
            && temp.path().join("mcp-yolo-marker").exists()
    });
    let _ = proxy_recv(&mut stream);

    // The same unrestricted workspace grant covers shell-text PTY opens.
    proxy_send(
        &mut stream,
        2,
        json!({ "method": "terminal_open", "command": "sh", "args": ["-c", "true"] }),
    );
    wait_until(&mut app, "unrestricted MCP PTY open auto-spawned", |app| {
        app.agents.terminals.tracked_count() == 2 && app.agents.approvals.is_empty()
    });
    let open = proxy_recv(&mut stream);
    assert!(open["result"].get("error").is_none(), "unrestricted PTY open: {open}");
    app.shutdown_agents();
}

#[test]
fn workspace_terminal_grant_falls_back_to_prompt_when_sandbox_unavailable() {
    let (mut app, temp, _fake) = mcp_app(base_agent_script(), false, true);
    open_pane_and_wait_ready(&mut app);
    let _cwd_lock = crate::config::test_cwd_lock().lock().unwrap();
    let _cwd_restore = CurrentDirGuard::capture();
    std::env::set_current_dir(temp.path()).unwrap();
    let state_dir = temp.path().join("state");
    fs::create_dir_all(&state_dir).unwrap();
    app.agents.test_trust_store_base = Some(state_dir.clone());
    app.agents.test_sandbox_available = Some(false);
    app.config.agents.read_only_modes.clear();
    let decision = WorkspaceTrustStore::at(&state_dir, temp.path()).unwrap();
    decision.set_decision(WorkspaceTrustDecision::Trusted).unwrap();
    decision.grant_terminal_execution_unrestricted().unwrap();

    let mut stream = connect_proxy(&app);
    proxy_send(
        &mut stream,
        1,
        terminal_frame("printf no-sandbox > mcp-fallback-marker", json!([])),
    );
    wait_until(&mut app, "explicit fallback prompt", |app| !app.agents.approvals.is_empty());
    assert_eq!(app.agents.terminals.tracked_count(), 0);
    assert!(!temp.path().join("mcp-fallback-marker").exists());
}

#[test]
fn general_server_trust_does_not_auto_allow_terminal_execution() {
    let (mut app, temp, _fake) = mcp_app(base_agent_script(), false, true);
    open_pane_and_wait_ready(&mut app);
    let _cwd_lock = crate::config::test_cwd_lock().lock().unwrap();
    let _cwd_restore = CurrentDirGuard::capture();
    std::env::set_current_dir(temp.path()).unwrap();
    let state_dir = temp.path().join("state");
    fs::create_dir_all(&state_dir).unwrap();
    app.agents.test_trust_store_base = Some(state_dir.clone());
    app.agents.test_sandbox_available = Some(true);
    app.config.agents.read_only_modes.clear();
    WorkspaceTrustStore::at(&state_dir, temp.path())
        .unwrap()
        .set_decision(WorkspaceTrustDecision::Trusted)
        .unwrap();

    // Seed only the general server grant (no execute pin).
    let store = McpTrustStore::at(&state_dir, temp.path()).unwrap();
    let grant = crate::policy::McpServerGrant::new(
        String::from("mcp_server_general"),
        *store.workspace(),
        String::from("ee"),
        String::from("stdio:ee --mcp-proxy"),
        crate::policy::mcp_server_trust::granted_at_now(),
        crate::policy::pinned_server_tools(ee_mcp::ToolTransport::Stdio),
    )
    .unwrap();
    store.add_grant(grant).unwrap();
    app.reload_mcp_server_trust();

    let mut stream = connect_proxy(&app);
    proxy_send(&mut stream, 1, terminal_frame("git", json!(["stash"])));
    wait_until(&mut app, "terminal still prompts under general trust", |app| {
        !app.agents.approvals.is_empty()
    });
    let prompt = app.agents.approvals.front().unwrap();
    assert!(
        prompt.options.iter().all(|(_, choice)| *choice != ApprovalChoice::AllowServer),
        "general server trust never applies to terminal execution"
    );
    assert!(
        prompt.options.iter().any(|(_, choice)| *choice == ApprovalChoice::AllowWorkspaceTerminal),
        "terminal execution is a separate workspace opt-in"
    );
    assert!(
        !McpTrustStore::at(&state_dir, temp.path())
            .unwrap()
            .load()
            .unwrap()
            .grants()
            .iter()
            .any(|grant| grant.includes_execution()),
        "MCP grants carry no terminal execution authority"
    );
    press(&mut app, KeyCode::Esc, KeyModifiers::NONE);
    let _ = proxy_recv(&mut stream);
}

fn proxy_call_pumped(app: &mut App, stream: &mut UnixStream, id: u64, frame: Value) -> Value {
    proxy_send(stream, id, frame);
    let mut reader = stream.try_clone().expect("clone proxy stream");
    let (tx, rx) = mpsc::channel();
    let handle = thread::spawn(move || {
        let reply = proxy_recv(&mut reader);
        let _ = tx.send(reply);
    });
    let deadline = Instant::now() + Duration::from_secs(30);
    let reply = loop {
        app.pump_agents();
        let _ = app.backend.drain_events();
        if let Ok(reply) = rx.try_recv() {
            break reply;
        }
        assert!(Instant::now() < deadline, "timed out waiting for proxy reply id {id}");
        thread::sleep(Duration::from_millis(5));
    };
    handle.join().expect("proxy reply reader thread");
    reply
}

#[test]
fn workspace_grant_covers_pty_session_lifecycle_and_proxy_cleanup() {
    let (mut app, temp, _fake) = mcp_app(base_agent_script(), false, true);
    open_pane_and_wait_ready(&mut app);
    let _cwd_lock = crate::config::test_cwd_lock().lock().unwrap();
    let _cwd_restore = CurrentDirGuard::capture();
    std::env::set_current_dir(temp.path()).unwrap();
    let trust_base = temp.path().join(".ee-test-trusted-state");
    let trust = WorkspaceTrustStore::at(&trust_base, temp.path()).unwrap();
    trust.set_decision(WorkspaceTrustDecision::Trusted).unwrap();
    trust.set_terminal_execution(true).unwrap();
    app.reload_workspace_trust_store().unwrap();
    app.config.agents.read_only_modes.clear();
    app.agents.test_sandbox_available = Some(true);

    let owner = crate::app::TerminalOwner {
        agent_id: app.agents.threads[0].agent_id.clone(),
        session_id: app.agents.threads[0].session_id.clone(),
    };
    let mut stream = connect_proxy(&app);

    let open = proxy_call_pumped(
        &mut app,
        &mut stream,
        1,
        json!({
            "method": "terminal_open",
            "cols": 80,
            "rows": 24,
            "name": "pty-e2e"
        }),
    );
    assert!(open["result"].get("error").is_none(), "open failed: {open}");
    let terminal_id = open["result"]["value"].as_str().expect("terminal id").to_string();
    assert!(terminal_id.starts_with("term-"), "terminal id: {terminal_id}");
    assert_eq!(app.agents.terminals.tracked_count(), 1);
    let summaries = app.agents.terminals.list_owned(&owner, 0);
    assert_eq!(summaries.len(), 1);
    assert_eq!(summaries[0].name.as_deref(), Some("pty-e2e"));
    assert_eq!((summaries[0].cols, summaries[0].rows), (80, 24));

    let list = proxy_call_pumped(&mut app, &mut stream, 2, json!({ "method": "terminal_list" }));
    assert_eq!(list["result"]["value"]["terminals"][0]["kind"], json!("pty"));
    assert_eq!(list["result"]["value"]["terminals"][0]["name"], json!("pty-e2e"));

    let input = proxy_call_pumped(
        &mut app,
        &mut stream,
        3,
        json!({
            "method": "terminal_input",
            "terminal_id": terminal_id,
            "input": "printf 'PTY_%s\\n' E2E\n"
        }),
    );
    assert!(
        input["result"]["value"]["bytesWritten"].as_u64().is_some_and(|bytes| bytes > 0),
        "input reply: {input}"
    );
    wait_until(&mut app, "pty output marker", |app| {
        app.agents
            .terminals
            .list_owned(&owner, 512)
            .iter()
            .any(|summary| summary.output_tail.contains("PTY_E2E"))
    });

    let screen = proxy_call_pumped(
        &mut app,
        &mut stream,
        4,
        json!({ "method": "terminal_screen", "terminal_id": terminal_id }),
    );
    assert!(
        screen["result"]["value"]["text"].as_str().is_some_and(|text| text.contains("PTY_E2E")),
        "screen reply: {screen}"
    );

    let resize = proxy_call_pumped(
        &mut app,
        &mut stream,
        5,
        json!({
            "method": "terminal_resize",
            "terminal_id": terminal_id,
            "cols": 100,
            "rows": 40
        }),
    );
    assert_eq!(resize["result"]["value"]["cols"], json!(100));
    assert_eq!(resize["result"]["value"]["rows"], json!(40));
    wait_until(&mut app, "pty geometry updated", |app| {
        app.agents
            .terminals
            .list_owned(&owner, 0)
            .first()
            .is_some_and(|summary| (summary.cols, summary.rows) == (100, 40))
    });

    let activity = proxy_call_pumped(
        &mut app,
        &mut stream,
        6,
        json!({
            "method": "terminal_wait_activity",
            "terminal_id": terminal_id,
            "timeout_ms": 1000,
            "after_seq": 0,
            "after_revision": 0
        }),
    );
    assert_eq!(activity["result"]["value"]["activity"], json!("output"));
    assert!(
        activity["result"]["value"]["output"]
            .as_str()
            .is_some_and(|output| output.contains("PTY_E2E")),
        "activity reply: {activity}"
    );
    let output_sequence =
        activity["result"]["value"]["outputSequence"].as_u64().expect("output sequence");
    let timeout = proxy_call_pumped(
        &mut app,
        &mut stream,
        7,
        json!({
            "method": "terminal_wait_activity",
            "terminal_id": terminal_id,
            "timeout_ms": 50,
            "after_seq": output_sequence
        }),
    );
    assert_eq!(timeout["result"]["value"]["activity"], json!("timeout"));

    run_agent_slash(&mut app, "/ps");
    assert!(
        app.backend.status_message.as_deref().is_some_and(|status| status.contains(&terminal_id)),
        "/ps must list the MCP-owned PTY: {:?}",
        app.backend.status_message
    );
    run_agent_slash(&mut app, &format!("/stop {terminal_id}"));
    assert!(
        app.backend
            .status_message
            .as_deref()
            .is_some_and(|status| status.contains("terminal stop requested")),
        "/stop must resolve the MCP-owned PTY: {:?}",
        app.backend.status_message
    );

    drop(stream);
    wait_until(&mut app, "proxy close cleanup", |app| {
        app.agents.terminals.tracked_count() == 0 && app.agents.proxy_terminal_owners.is_empty()
    });
    assert!(app.agents.proxy_terminal_ids.is_empty());
}
