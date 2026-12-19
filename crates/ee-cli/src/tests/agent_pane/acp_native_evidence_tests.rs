//! ACP-native proxy evidence attribution regression tests.
use super::*;
use ee_agent_host::{ClientRequestResponse, WriteEvidenceOutcome};

fn untrusted_fake_app_in(
    workspace: &std::path::Path,
    script: FakeAgentScript,
) -> (App, ScriptedFake) {
    fs::write(workspace.join(".ee.toml"), AGENTS_TOML).unwrap();
    let _cwd_lock = crate::config::test_cwd_lock().lock().unwrap();
    let _cwd_restore = CurrentDirGuard::capture();
    std::env::set_current_dir(workspace).unwrap();
    let mut app = App::from_path(None).unwrap();
    drop(_cwd_restore);
    drop(_cwd_lock);
    app.agents.test_config_home = Some(workspace.join(".ee-test-config"));
    app.agents.test_trust_store_base = Some(workspace.join(".ee-test-state"));
    app.config.agents.workspace_servers.clear();
    app.config.mcp.workspace_servers.clear();
    let fake = ScriptedFake::new(script);
    app.agents.test_fake_transports.insert(String::from("fake"), Arc::new(fake.clone()));
    (app, fake)
}

fn open_workspace_file(app: &mut App, path: &std::path::Path) {
    let id = app.backend.open_buffer(Some(path.to_path_buf())).unwrap();
    app.backend.switch_to_id(id).unwrap();
    wait_until(app, "workspace buffer active", |app| {
        app.backend.active().path.as_deref() == Some(path)
    });
}

#[test]
fn acp_native_proxy_write_records_evidence_on_active_turn() {
    let workspace = tempfile::tempdir().unwrap();
    let target = workspace.path().join("native-write.txt");
    fs::write(&target, "before\n").unwrap();
    commit_git_baseline(workspace.path());
    let script = base_script().wait_for("session/prompt");
    let (mut app, fake) = untrusted_fake_app_in(workspace.path(), script);
    open_workspace_file(&mut app, &target);

    open_pane_and_wait_ready(&mut app);
    let turn_id = begin_fixture_turn(&mut app, &fake);

    let mut reply = app.queue_acp_native_proxy_write_approval_for_test(target.clone(), "after\n");
    wait_until(&mut app, "native write approval queued", |app| app.agents.approvals.len() == 1);
    app.confirm_bridge_approval_for_test(crate::app::ApprovalChoice::AllowOnce);
    let result = reply.try_recv().expect("native write reply").expect("native write succeeds");
    assert!(matches!(result, ClientRequestResponse::ProxyValue(_)));
    assert_eq!(fs::read_to_string(&target).unwrap(), "after\n");

    wait_until(&mut app, "native write evidence on active turn", |app| {
        app.agents.threads[0].host.turn_evidence(turn_id).is_some_and(|evidence| {
            let records = evidence.records();
            records.iter().any(|record| {
                matches!(
                    record.observation(),
                    TurnObservation::Write { outcome: WriteEvidenceOutcome::Applied, .. }
                )
            }) && records
                .iter()
                .any(|record| matches!(record.observation(), TurnObservation::ChangedFiles { .. }))
        })
    });

    // A denied terminal prompt must also reach the same turn's evidence.
    let mut terminal_reply = app.queue_acp_native_terminal_approval_for_test();
    wait_until(&mut app, "native terminal approval queued", |app| app.agents.approvals.len() == 1);
    app.confirm_bridge_approval_for_test(crate::app::ApprovalChoice::DenyOnce);
    let terminal_error = terminal_reply
        .try_recv()
        .expect("terminal denial reply")
        .expect_err("denied terminal must error");
    assert!(terminal_error.to_string().contains("denied"), "error: {terminal_error}");
    wait_until(&mut app, "denied terminal evidence on active turn", |app| {
        app.agents.threads[0].host.turn_evidence(turn_id).is_some_and(|evidence| {
            evidence.records().iter().any(|record| {
                matches!(
                    record.observation(),
                    TurnObservation::ValidationRecord { record, .. }
                        if record.outcome == EvidenceCheck::Denied
                )
            })
        })
    });
    assert_eq!(app.agents.terminals.tracked_count(), 0);

    app.shutdown_agents();
}

#[test]
fn acp_native_denied_write_records_denial_on_active_turn() {
    let workspace = tempfile::tempdir().unwrap();
    let target = workspace.path().join("native-denied.txt");
    fs::write(&target, "before\n").unwrap();
    let script = base_script().wait_for("session/prompt");
    let (mut app, fake) = untrusted_fake_app_in(workspace.path(), script);
    open_workspace_file(&mut app, &target);

    open_pane_and_wait_ready(&mut app);
    let turn_id = begin_fixture_turn(&mut app, &fake);

    let mut reply = app.queue_acp_native_proxy_write_approval_for_test(target.clone(), "after\n");
    wait_until(&mut app, "native deny approval queued", |app| app.agents.approvals.len() == 1);
    app.confirm_bridge_approval_for_test(crate::app::ApprovalChoice::DenyOnce);
    let error =
        reply.try_recv().expect("native deny reply").expect_err("denied native write must error");
    assert!(error.to_string().contains("denied"), "error: {error}");
    assert_eq!(fs::read_to_string(&target).unwrap(), "before\n");

    wait_until(&mut app, "native denial evidence on active turn", |app| {
        app.agents.threads[0].host.turn_evidence(turn_id).is_some_and(|evidence| {
            evidence.records().iter().any(|record| {
                matches!(
                    record.observation(),
                    TurnObservation::Write { outcome: WriteEvidenceOutcome::Denied, .. }
                )
            })
        })
    });

    app.shutdown_agents();
}

#[test]
fn acp_native_proxy_write_stays_unattributed_with_two_active_turns() {
    let temp = tempfile::tempdir().unwrap();
    let target = temp.path().join("ambiguous-turn.txt");
    fs::write(&target, "before\n").unwrap();
    commit_git_baseline(temp.path());
    let script = two_session_script().wait_for("session/prompt").wait_for("session/prompt");
    let (mut app, fake) = untrusted_fake_app_in(temp.path(), script);
    open_pane_and_wait_ready(&mut app);
    open_second_thread(&mut app);

    app.focus_thread(0);
    type_text(&mut app, "turn zero");
    press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    wait_until(&mut app, "first turn active", |app| {
        app.agents.threads[0].host.active_turn_key().is_some()
            && fake.agent().requests_by_method("session/prompt").len() == 1
    });
    app.focus_thread(1);
    type_text(&mut app, "turn one");
    press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    wait_until(&mut app, "second turn active", |app| {
        app.agents.threads[1].host.active_turn_key().is_some()
            && fake.agent().requests_by_method("session/prompt").len() == 2
    });
    let first_turn = app.agents.threads[0].host.active_turn_key().expect("first turn").turn_id();
    let second_turn = app.agents.threads[1].host.active_turn_key().expect("second turn").turn_id();

    let mut reply = app.queue_acp_native_proxy_write_approval_for_test(target.clone(), "after\n");
    wait_until(&mut app, "native approval queued", |app| app.agents.approvals.len() == 1);
    app.confirm_bridge_approval_for_test(crate::app::ApprovalChoice::AllowOnce);
    reply.try_recv().expect("native write reply").expect("native write succeeds");
    assert_eq!(fs::read_to_string(&target).unwrap(), "after\n");

    for (index, turn_id) in [(0, first_turn), (1, second_turn)] {
        if let Some(evidence) = app.agents.threads[index].host.turn_evidence(turn_id) {
            assert!(
                !evidence.records().iter().any(|record| {
                    matches!(record.observation(), TurnObservation::Write { .. })
                }),
                "ambiguous proxy write must not attach to thread {index}"
            );
        }
    }

    app.shutdown_agents();
}
