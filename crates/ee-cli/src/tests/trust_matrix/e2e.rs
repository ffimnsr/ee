use super::*;
use crate::app::App;
use crate::tests::agent_bridge::base_script;
use crate::tests::agent_mcp::{
    acp_connect_script, base_agent_script, connect_proxy, fake_response, mcp_app, mcp_app_in,
    open_pane_and_wait_ready, press, proxy_recv, proxy_send, settle, wait_until,
};
use crate::tests::helpers::pin_workspace_root;
use crossterm::event::{KeyCode, KeyModifiers};
use serde_json::json;
use std::fs;
use std::path::Path;

fn seed_command_rule(state_dir: &Path, workspace: &Path, id: &str) {
    crate::workspace_trust::WorkspaceTrustStore::at(state_dir, workspace)
        .expect("decision store")
        .set_decision(crate::workspace_trust::WorkspaceTrustDecision::Trusted)
        .expect("trusted fixture workspace");
    let store = TrustStore::at(state_dir, workspace).unwrap();
    let rule = command_rule_for(*store.workspace(), id, 20);
    store
        .write(&TrustStoreDocument {
            workspace: *store.workspace(),
            workspace_enabled: true,
            tool_defaults: Vec::new(),
            category_defaults: Vec::new(),
            global_default: crate::policy::FallbackEffect::Confirm,
            rules: vec![rule],
        })
        .expect("seed store");
}

fn ledger_workspace(state_dir: &Path, workspace: &Path) -> WorkspaceIdentity {
    *TrustStore::at(state_dir, workspace).unwrap().workspace()
}

// ── Part 2: transport matrix ─────────────────────────────────────────────

#[test]
fn terminal_command_decision_is_identical_across_transports() {
    // Direct ACP: the agent asks through the native session bridge.
    let temp = tempfile::tempdir().unwrap();
    let state_dir = temp.path().join("state");
    fs::create_dir_all(&state_dir).unwrap();
    let frame = json!({
        "jsonrpc": "2.0",
        "id": 102,
        "method": "terminal/create",
        "params": { "sessionId": "s1", "command": "git", "args": ["status"] }
    });
    let script = base_script().emit(frame);
    let (mut acp_app, _fake) = crate::tests::agent_bridge::agents_app_in(&temp, script);
    pin_workspace_root(&mut acp_app, &temp);
    acp_app.agents.test_trust_store_base = Some(state_dir.clone());
    seed_command_rule(&state_dir, temp.path(), "cmd_transport");
    open_pane_and_wait_ready(&mut acp_app);
    wait_until(&mut acp_app, "direct ACP terminal spawned", |app| {
        app.agents.terminals.tracked_count() == 1 && app.agents.approvals.is_empty()
    });
    assert_eq!(
        acp_app.agents.usage_ledger.used(
            ledger_workspace(&state_dir, temp.path()),
            "s1",
            "cmd_transport"
        ),
        1,
        "direct ACP consumes the same rule"
    );

    // stdio MCP proxy: the same command through the proxy listener.
    let (mut proxy_app, proxy_temp, _fake) = mcp_app(base_agent_script(), false, true);
    open_pane_and_wait_ready(&mut proxy_app);
    let proxy_state = proxy_temp.path().join("state");
    fs::create_dir_all(&proxy_state).unwrap();
    proxy_app.agents.test_trust_store_base = Some(proxy_state.clone());
    seed_command_rule(&proxy_state, proxy_temp.path(), "cmd_transport");
    let mut stream = connect_proxy(&proxy_app);
    proxy_send(
        &mut stream,
        1,
        json!({ "method": "terminal_create", "command": "git", "args": ["status"] }),
    );
    wait_until(&mut proxy_app, "stdio proxy terminal spawned", |app| {
        app.agents.terminals.tracked_count() == 1 && app.agents.approvals.is_empty()
    });
    let proxy_session =
        proxy_app.agents.terminals.single_owner_session_for_test().expect("proxy terminal owner");
    assert_eq!(
        proxy_app.agents.usage_ledger.used(
            ledger_workspace(&proxy_state, proxy_temp.path()),
            &proxy_session,
            "cmd_transport"
        ),
        1,
        "stdio proxy consumes the same rule"
    );
    let _ = proxy_recv(&mut stream);

    // ACP-native MCP-over-ACP: the same command as an MCP tool call.
    let acp_temp = tempfile::tempdir().unwrap();
    let acp_state = acp_temp.path().join("state");
    fs::create_dir_all(&acp_state).unwrap();
    let script = acp_connect_script(json!({
        "name": "ee_terminal_create",
        "arguments": { "command": "git", "args": ["status"] }
    }));
    let (mut native_app, fake) = mcp_app_in(&acp_temp, script, false, true);
    native_app.agents.test_trust_store_base = Some(acp_state.clone());
    seed_command_rule(&acp_state, acp_temp.path(), "cmd_transport");
    open_pane_and_wait_ready(&mut native_app);
    wait_until(&mut native_app, "ACP-native terminal spawned", |app| {
        app.agents.terminals.tracked_count() == 1 && app.agents.approvals.is_empty()
    });
    let native_session = native_app
        .agents
        .terminals
        .single_owner_session_for_test()
        .expect("ACP-native terminal owner");
    let reply = fake_response(&fake.agent(), 202);
    assert_eq!(
        reply["result"]["isError"],
        json!(false),
        "ACP-native tool call auto-allowed: {reply}"
    );
    assert_eq!(
        native_app.agents.usage_ledger.used(
            ledger_workspace(&acp_state, acp_temp.path()),
            &native_session,
            "cmd_transport"
        ),
        1,
        "ACP-native consumes the same rule"
    );
    native_app.shutdown_agents();
    acp_app.shutdown_agents();
    proxy_app.shutdown_agents();
}

#[test]
fn pty_open_uses_workspace_terminal_grant_for_stdio_and_acp_native() {
    let (mut proxy_app, proxy_temp, _fake) = mcp_app(base_agent_script(), false, true);
    let proxy_state = proxy_temp.path().join("state");
    fs::create_dir_all(&proxy_state).unwrap();
    proxy_app.agents.test_trust_store_base = Some(proxy_state.clone());
    let decision = crate::workspace_trust::WorkspaceTrustStore::at(&proxy_state, proxy_temp.path())
        .expect("workspace trust store");
    decision.set_decision(crate::workspace_trust::WorkspaceTrustDecision::Trusted).unwrap();
    decision.set_terminal_execution(true).unwrap();
    proxy_app.reload_workspace_trust_store().unwrap();
    proxy_app.config.agents.read_only_modes.clear();
    proxy_app.agents.test_sandbox_available = Some(true);
    open_pane_and_wait_ready(&mut proxy_app);
    let mut stream = connect_proxy(&proxy_app);
    proxy_send(&mut stream, 1, json!({ "method": "terminal_open", "command": "true", "args": [] }));
    wait_until(&mut proxy_app, "stdio PTY open auto-dispatched", |app| {
        app.agents.terminals.tracked_count() == 1 && app.agents.approvals.is_empty()
    });
    let reply = proxy_recv(&mut stream);
    assert!(reply["result"].get("error").is_none(), "stdio PTY open: {reply}");

    let acp_temp = tempfile::tempdir().unwrap();
    let acp_state = acp_temp.path().join("state");
    fs::create_dir_all(&acp_state).unwrap();
    let script = acp_connect_script(json!({
        "name": "ee_terminal_open",
        "arguments": { "command": "true", "args": [] }
    }));
    let (mut native_app, fake) = mcp_app_in(&acp_temp, script, false, true);
    native_app.agents.test_trust_store_base = Some(acp_state.clone());
    let decision = crate::workspace_trust::WorkspaceTrustStore::at(&acp_state, acp_temp.path())
        .expect("workspace trust store");
    decision.set_decision(crate::workspace_trust::WorkspaceTrustDecision::Trusted).unwrap();
    decision.set_terminal_execution(true).unwrap();
    native_app.reload_workspace_trust_store().unwrap();
    native_app.config.agents.read_only_modes.clear();
    native_app.agents.test_sandbox_available = Some(true);
    open_pane_and_wait_ready(&mut native_app);
    wait_until(&mut native_app, "ACP-native PTY open auto-dispatched", |app| {
        app.agents.terminals.tracked_count() == 1 && app.agents.approvals.is_empty()
    });
    let reply = fake_response(&fake.agent(), 202);
    assert_eq!(reply["result"]["isError"], json!(false), "ACP-native PTY open: {reply}");

    native_app.shutdown_agents();
    proxy_app.shutdown_agents();
}

// ── Part 3: lifecycle matrix ─────────────────────────────────────────────

#[test]
fn connection_close_before_approval_dispatches_nothing() {
    let (mut app, temp, _fake) = mcp_app(base_agent_script(), false, true);
    open_pane_and_wait_ready(&mut app);
    let state_dir = temp.path().join("state");
    fs::create_dir_all(&state_dir).unwrap();
    app.agents.test_trust_store_base = Some(state_dir.clone());
    // A seed rule for `git status` proves the store is untouched by the
    // abandoned request for `git commit`.
    seed_command_rule(&state_dir, temp.path(), "cmd_seed");

    let mut stream = connect_proxy(&app);
    proxy_send(
        &mut stream,
        1,
        json!({ "method": "terminal_create", "command": "git", "args": ["commit", "-m", "x"] }),
    );
    wait_until(&mut app, "approval queued", |app| !app.agents.approvals.is_empty());
    // Connection closes before any resolution.
    drop(stream);
    settle(&mut app);

    assert_eq!(app.agents.terminals.tracked_count(), 0, "no dispatch on connection close");
    assert!(app.agents.usage_ledger.is_empty(), "no usage consumed by the abandoned request");
    let store = TrustStore::at(&state_dir, temp.path()).unwrap();
    let document = store.load().unwrap();
    assert_eq!(document.rules.len(), 1, "no rule written by the abandoned request");
    assert_eq!(document.rules[0].id(), "cmd_seed");
}

#[test]
fn session_close_clears_session_state_but_persistent_rules_remain() {
    // A persistent rule grants a write through the bridge session; a
    // session-scoped allow and a usage row are then recorded directly,
    // and session close must drop both while the host-local rule stays
    // stored and scope-checked.
    let temp = tempfile::tempdir().unwrap();
    fs::create_dir_all(temp.path().join("src/generated")).unwrap();
    let covered = temp.path().join("src/generated/covered.txt");
    fs::write(&covered, "v0").unwrap();
    let state_dir = temp.path().join("state");
    fs::create_dir_all(&state_dir).unwrap();
    crate::workspace_trust::WorkspaceTrustStore::at(&state_dir, temp.path())
        .expect("decision store")
        .set_decision(crate::workspace_trust::WorkspaceTrustDecision::Trusted)
        .expect("trusted fixture workspace");
    let store = TrustStore::at(&state_dir, temp.path()).unwrap();
    let ws = *store.workspace();
    let rule = TrustRule::Write(WriteRule {
        id: "write_persist".into(),
        effect: crate::policy::TrustEffect::Allow,
        scope: TrustRuleScope {
            workspace: ws,
            agent: None,
            expires_at: Some(at("2026-08-08T12:00:00Z")),
            max_uses: Some(5),
        },
        operation: WriteOperationKind::Modify,
        path_prefix: PathPrefix::parse("src/generated").expect("prefix"),
        max_files: 1,
        max_total_bytes: 65_536,
        max_file_bytes: 16_384,
    });
    store
        .write(&TrustStoreDocument {
            workspace: ws,
            workspace_enabled: true,
            tool_defaults: Vec::new(),
            category_defaults: Vec::new(),
            global_default: crate::policy::FallbackEffect::Confirm,
            rules: vec![rule],
        })
        .expect("seed store");

    let script = base_script().emit(crate::tests::agent_bridge::write_text_file(
        103,
        "s1",
        &covered.display().to_string(),
        "persisted",
    ));
    let (mut app, fake) = crate::tests::agent_bridge::agents_app_in(&temp, script);
    app.agents.test_trust_store_base = Some(state_dir.clone());
    open_pane_and_wait_ready(&mut app);
    wait_until(&mut app, "covered write auto-allowed", |_app| {
        fake.agent().response_with_id(103).is_some()
    });

    // Session-scoped state: an allow-session decision and an extra usage
    // row for the same session.
    let fingerprint = format!("write:{}", covered.display());
    app.agents.approval_policy.record("s1", &fingerprint, crate::policy::SessionChoice::Allow);
    assert!(app.agents.approval_policy.is_allowed("s1", &fingerprint));
    app.agents.usage_ledger.record_use(
        ledger_workspace(&state_dir, temp.path()),
        "s1",
        "write_persist",
    );

    app.shutdown_agents();
    assert!(app.agents.approval_policy.is_empty(), "session decisions die with the session");
    assert!(app.agents.usage_ledger.is_empty(), "runtime budgets die with the session");

    // The persistent rule remains stored and scope-checked.
    let reloaded = TrustStore::at(&state_dir, temp.path()).unwrap().load().unwrap();
    assert_eq!(reloaded.rules.len(), 1, "persistent rule survives the session");
    assert_eq!(reloaded.rules[0].scope().max_uses, Some(5));
    let now = at("2026-08-07T12:00:00Z");
    assert!(
        reloaded.rules[0].scope().expires_at.is_some_and(|expires| expires > now),
        "rule still within its window"
    );
    let op = TrustOperation {
        workspace: ws,
        agent: None,
        transport: crate::policy::TransportKind::Acp,
        category: TrustCategory::WriteModify,
        identity: OperationIdentity::Write {
            relative_path: "src/generated/covered.txt".into(),
            file_count: 1,
            total_bytes: Some(1024),
            max_file_bytes: Some(1024),
        },
    };
    let decision = decide(
        &op,
        &reloaded.rules,
        &SessionPolicy::default(),
        true,
        now,
        &UsageSnapshot::default(),
    );
    assert_eq!(
        decision.outcome,
        TrustOutcome::Allow,
        "persistent rule stays scope-checked and effective"
    );
}

#[test]
fn store_reload_applies_valid_changes_and_fails_closed_on_corruption() {
    let (mut app, temp, _fake) = mcp_app(base_agent_script(), false, true);
    open_pane_and_wait_ready(&mut app);
    let state_dir = temp.path().join("state");
    fs::create_dir_all(&state_dir).unwrap();
    app.agents.test_trust_store_base = Some(state_dir.clone());
    seed_command_rule(&state_dir, temp.path(), "cmd_status");
    app.reload_workspace_trust_store().expect("reload seeded command rule");

    let mut stream = connect_proxy(&app);
    proxy_send(
        &mut stream,
        1,
        json!({ "method": "terminal_create", "command": "git", "args": ["status"] }),
    );
    wait_until(&mut app, "seeded rule auto-allows", |app| {
        app.agents.terminals.tracked_count() == 1 && app.agents.approvals.is_empty()
    });
    let _ = proxy_recv(&mut stream);

    // External host-local changes are noticed from the document
    // fingerprint on the next evaluation; no manual reload is required.
    let store = TrustStore::at(&state_dir, temp.path()).unwrap();
    let mut document = store.load().unwrap();
    document.rules.push(TrustRule::Command(CommandRule {
        id: "cmd_diff".into(),
        effect: crate::policy::TrustEffect::Allow,
        scope: TrustRuleScope {
            workspace: *store.workspace(),
            agent: None,
            expires_at: Some(at("2026-08-08T12:00:00Z")),
            max_uses: Some(20),
        },
        executable: "git".into(),
        match_mode: MatchMode::ArgvExact,
        argv: vec!["diff".into()],
    }));
    store.write(&document).expect("apply valid host-local change");
    proxy_send(
        &mut stream,
        2,
        json!({ "method": "terminal_create", "command": "git", "args": ["diff"] }),
    );
    wait_until(&mut app, "external rule activates from the fingerprint", |app| {
        app.agents.terminals.tracked_count() == 2 && app.agents.approvals.is_empty()
    });
    let _ = proxy_recv(&mut stream);

    // Corrupt external change fails closed: the stale in-memory allow is
    // dropped and the operation returns to the explicit prompt.
    write_store_text(store.path(), "broken [[[[ not toml");
    proxy_send(
        &mut stream,
        4,
        json!({ "method": "terminal_create", "command": "git", "args": ["status"] }),
    );
    wait_until(&mut app, "corrupt store falls back to a prompt", |app| {
        !app.agents.approvals.is_empty() && app.agents.terminals.tracked_count() == 2
    });
    press(&mut app, KeyCode::Esc, KeyModifiers::NONE); // Deny
    let reply = proxy_recv(&mut stream);
    assert!(reply["result"]["error"].is_object(), "denied: {reply}");

    // Restoring the document and evaluating again re-applies valid rules.
    store.write(&document).expect("restore store");
    crate::workspace_trust::WorkspaceTrustStore::at(&state_dir, temp.path())
        .expect("decision store")
        .set_decision(crate::workspace_trust::WorkspaceTrustDecision::Trusted)
        .expect("restore trusted workspace");
    proxy_send(
        &mut stream,
        5,
        json!({ "method": "terminal_create", "command": "git", "args": ["status"] }),
    );
    wait_until(&mut app, "restored rule auto-allows again", |app| {
        app.agents.terminals.tracked_count() == 3 && app.agents.approvals.is_empty()
    });
    let _ = proxy_recv(&mut stream);
}

#[test]
fn repository_config_trust_fields_never_grant_authority() {
    // A repository ee.toml carrying trust-looking fields is rejected by
    // the strict config parser; it cannot grant authority even though
    // agents mode defaults on. The host-local trust store stays empty.
    let temp = tempfile::tempdir().unwrap();
    fs::write(
            temp.path().join(".ee.toml"),
            "[agents]\nenabled = true\n\n[agents.servers.fake]\ncommand = \"unused\"\n\n[policy]\nworkspace_enabled = true\n\n[[command_allow]]\nid = \"cmd_repo\"\nexecutable = \"git\"\nmatch = \"argv_exact\"\nargv = [\"status\"]\nexpires_at = \"2099-01-01T00:00:00Z\"\nmax_uses = 20\n",
        )
        .unwrap();
    let _cwd_lock = crate::config::test_cwd_lock().lock().unwrap();
    let isolated_config = tempfile::tempdir().unwrap();
    fs::create_dir_all(isolated_config.path().join("ee")).unwrap();
    fs::write(isolated_config.path().join("ee").join("config.toml"), "").unwrap();
    let xdg_guard = crate::config::TestEnvVarGuard::set("XDG_CONFIG_HOME", isolated_config.path());
    let cwd_restore = crate::tests::helpers::CurrentDirGuard::capture();
    std::env::set_current_dir(temp.path()).unwrap();
    let mut app = App::from_path(None).unwrap();
    drop(cwd_restore);
    drop(xdg_guard);
    drop(_cwd_lock);
    let state_dir = temp.path().join("state");
    fs::create_dir_all(&state_dir).unwrap();
    app.agents.test_trust_store_base = Some(state_dir.clone());

    // The pane reports agents unavailable (no configured server), so no
    // operation can even reach the policy engine.
    assert!(app.config.agents.enabled, "agents mode defaults on");
    assert!(app.config.agents.servers.is_empty(), "rejected config adds no server");
    assert_eq!(
        TrustStore::at(&state_dir, temp.path()).unwrap().load().unwrap().rules.len(),
        0,
        "repository config never writes host-local grants"
    );
}

#[test]
fn fixture_secrets_never_reach_store_or_diagnostics() {
    // A trusted write carries a secret-like fixture value; the store
    // document, the generated schema, and the audit entries must never
    // contain it.
    let secret = "FIXTURE_API_TOKEN=super-secret-7";
    let temp = tempfile::tempdir().unwrap();
    fs::create_dir_all(temp.path().join("src/generated")).unwrap();
    // The fixture filename must not itself be secret-like; the secret
    // lives in the content.
    let target = temp.path().join("src/generated/fixture.rs");
    fs::write(&target, "v0").unwrap();
    let state_dir = temp.path().join("state");
    fs::create_dir_all(&state_dir).unwrap();
    crate::workspace_trust::WorkspaceTrustStore::at(&state_dir, temp.path())
        .expect("decision store")
        .set_decision(crate::workspace_trust::WorkspaceTrustDecision::Trusted)
        .expect("trusted fixture workspace");
    let store = TrustStore::at(&state_dir, temp.path()).unwrap();
    let ws = *store.workspace();
    let rule = TrustRule::Write(WriteRule {
        id: "write_secret".into(),
        effect: crate::policy::TrustEffect::Allow,
        scope: TrustRuleScope {
            workspace: ws,
            agent: None,
            expires_at: Some(at("2026-08-08T12:00:00Z")),
            max_uses: Some(5),
        },
        operation: WriteOperationKind::Modify,
        path_prefix: PathPrefix::parse("src/generated").expect("prefix"),
        max_files: 1,
        max_total_bytes: 65_536,
        max_file_bytes: 16_384,
    });
    store
        .write(&TrustStoreDocument {
            workspace: ws,
            workspace_enabled: true,
            tool_defaults: Vec::new(),
            category_defaults: Vec::new(),
            global_default: crate::policy::FallbackEffect::Confirm,
            rules: vec![rule],
        })
        .expect("seed store");

    let script = base_script().emit(crate::tests::agent_bridge::write_text_file(
        103,
        "s1",
        &target.display().to_string(),
        secret,
    ));
    let (mut app, fake) = crate::tests::agent_bridge::agents_app_in(&temp, script);
    app.agents.test_trust_store_base = Some(state_dir.clone());
    open_pane_and_wait_ready(&mut app);
    wait_until(&mut app, "secret-bearing write completed and audited", |app| {
        fake.agent().response_with_id(103).is_some()
            && app
                .agents_action_log()
                .iter()
                .any(|entry| matches!(entry, crate::app::ActionLogEntry::TrustDecision { .. }))
    });
    assert!(fs::read_to_string(&target).unwrap().contains("FIXTURE_API_TOKEN"));

    let store_text = fs::read_to_string(store.path()).unwrap();
    assert!(!store_text.contains("super-secret-7"), "secret leaked into the store");
    let schema = crate::config::config_schema_json().unwrap();
    assert!(!schema.contains("super-secret-7"), "secret leaked into the schema");
    let rendered = format!("{:?}", app.agents_action_log());
    assert!(!rendered.contains("super-secret-7"), "secret leaked into audit entries");
    // The thread transcript (status surface) shows the trust notice and
    // the pre-existing write notice, but never the value.
    let thread = app.agents.threads.iter().find(|thread| thread.session_id == "s1").unwrap();
    assert!(
        !format!("{:?}", thread.system_notices()).contains("super-secret-7"),
        "secret leaked into the transcript"
    );
}
