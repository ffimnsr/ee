use std::path::PathBuf;
use std::time::Duration;

use ee_agent_protocol::{CreateTerminalRequest, SessionId, TerminalId, WaitForTerminalExitRequest};

use super::pty_test_support::*;
use super::*;

fn owner(agent_id: &str, session_id: &str) -> TerminalOwner {
    TerminalOwner { agent_id: agent_id.to_owned(), session_id: session_id.to_owned() }
}

#[test]
fn pty_cap_is_enforced_per_owner() {
    let harness = TestTerminals::new();
    let cap_owner = owner("agent", "s-cap");

    for _ in 0..MAX_TERMINALS_PER_OWNER {
        let terminal_id = open_program(&harness, "s-cap", Some("agent"), "/bin/sleep", &["30"]);
        assert!(!terminal_id.is_empty());
    }
    assert_eq!(harness.list_owned(&cap_owner, 64).len(), MAX_TERMINALS_PER_OWNER);

    let error =
        error_message(open_program_result(&harness, "s-cap", Some("agent"), "/bin/sleep", &["30"]));
    assert!(error.contains("terminal_limit_reached"), "unexpected error: {error}");
    assert_eq!(harness.list_owned(&cap_owner, 64).len(), MAX_TERMINALS_PER_OWNER);

    let other = open_program(&harness, "s-cap-other", Some("agent"), "/bin/sleep", &["30"]);
    assert!(!other.is_empty());
    assert_eq!(harness.list_owned(&owner("agent", "s-cap-other"), 64).len(), 1);
}

#[tokio::test]
async fn exited_command_terminals_are_reaped_before_limit() {
    let harness = TestTerminals::new();
    let session = SessionId::new("s-reap");
    for _ in 0..(MAX_TERMINALS_PER_OWNER + 4) {
        let response = harness
            .spawn(&CreateTerminalRequest::new(session.clone(), "true"), Some("agent"))
            .expect("completed command terminal is reaped before the cap");
        let wait = WaitForTerminalExitRequest::new(session.clone(), response.terminal_id);
        harness.wait_for_exit(&wait).await.expect("command exits");
    }
    let summaries = harness.list_owned(&owner("agent", "s-reap"), 64);
    assert!(
        summaries.len() < MAX_TERMINALS_PER_OWNER,
        "completed command terminals must not accumulate to the cap"
    );
}

#[tokio::test]
async fn repeated_create_release_cycles_exceed_old_limit() {
    let harness = TestTerminals::new();
    let session = SessionId::new("s-cycles");
    for _ in 0..12 {
        let response = harness
            .spawn(&CreateTerminalRequest::new(session.clone(), "true"), Some("agent"))
            .expect("create/release cycles must not hit the old limit of 8");
        let terminal_id = response.terminal_id.0.to_string();
        let wait = WaitForTerminalExitRequest::new(session.clone(), response.terminal_id);
        harness.wait_for_exit(&wait).await.expect("command exits");
        harness.release(&release_request("s-cycles", &terminal_id)).expect("release terminal");
    }
    assert!(harness.list_owned(&owner("agent", "s-cycles"), 64).is_empty());
}

#[test]
fn pty_operations_enforce_owner_and_kind_checks() {
    let harness = TestTerminals::new();
    let terminal_id = open_program(&harness, "s-owner", Some("agent"), "/bin/cat", &[]);
    let foreign = "s-owner-foreign";

    for error in [
        error_message(harness.input(&input_request(foreign, &terminal_id, b"x"))),
        error_message(harness.resize(&resize_request(foreign, &terminal_id, 80, 24))),
        error_message(harness.screen(&screen_request(foreign, &terminal_id))),
        error_message(harness.output(&output_request(foreign, &terminal_id))),
        error_message(harness.output_snapshot(&output_request(foreign, &terminal_id))),
        error_message(harness.output_since(&output_request(foreign, &terminal_id), 0)),
        error_message(harness.kill(&kill_request(foreign, &terminal_id))),
        error_message(harness.release(&release_request(foreign, &terminal_id))),
    ] {
        assert!(error.contains("terminal_not_owned"), "unexpected error: {error}");
    }

    let missing = error_message(harness.screen(&screen_request("s-owner", "missing")));
    assert!(missing.contains("terminal_not_found"), "unexpected error: {missing}");

    assert!(harness.list_owned(&owner("other-agent", "s-owner"), 64).is_empty());
    assert_eq!(harness.list_owned(&owner("agent", "s-owner"), 64).len(), 1);

    let command = harness
        .spawn(
            &CreateTerminalRequest::new(SessionId::new("s-owner"), "sleep")
                .args(vec![String::from("30")]),
            Some("agent"),
        )
        .expect("command terminal spawns");
    let command_id = command.terminal_id.0.to_string();
    for error in [
        error_message(harness.input(&input_request("s-owner", &command_id, b"x"))),
        error_message(harness.resize(&resize_request("s-owner", &command_id, 80, 24))),
        error_message(harness.screen(&screen_request("s-owner", &command_id))),
    ] {
        assert!(error.contains("terminal_kind_mismatch"), "unexpected error: {error}");
    }
    assert!(harness.output(&output_request("s-owner", &command_id)).is_ok());

    let owner = owner("agent", "s-owner");
    let summaries = harness.list_owned(&owner, 64);
    assert_eq!(summaries.len(), 2);
    assert_eq!(summaries.iter().filter(|summary| summary.kind == TerminalKind::Pty).count(), 1);
    assert_eq!(summaries.iter().filter(|summary| summary.kind == TerminalKind::Command).count(), 1);
}

#[tokio::test]
async fn pty_async_operations_enforce_owner_and_missing_checks() {
    let harness = TestTerminals::new();
    let terminal_id = open_program(&harness, "s-async-owner", Some("agent"), "/bin/sleep", &["30"]);
    let foreign = SessionId::new("s-async-foreign");

    let wait_error = error_message(
        harness.wait_activity(&wait_activity_request("s-async-foreign", &terminal_id, 1_000)).await,
    );
    assert!(wait_error.contains("terminal_not_owned"), "unexpected error: {wait_error}");

    let exit_request =
        WaitForTerminalExitRequest::new(foreign, TerminalId::new(terminal_id.clone()));
    let exit_error = error_message(harness.wait_for_exit(&exit_request).await);
    assert!(exit_error.contains("terminal_not_owned"), "unexpected error: {exit_error}");

    let missing_request = WaitForTerminalExitRequest::new(
        SessionId::new("s-async-owner"),
        TerminalId::new(String::from("missing")),
    );
    let missing_error = error_message(harness.wait_for_exit(&missing_request).await);
    assert!(missing_error.contains("terminal_not_found"), "unexpected error: {missing_error}");
}

#[test]
fn pty_sessions_have_independent_output_screen_and_list_metadata() {
    let harness = TestTerminals::new();
    let mut alpha_request = open_program_request(
        "s-multi",
        "/bin/sh",
        &["-c", "printf 'ALPHA_%s\\n' MARKER; sleep 30"],
    );
    alpha_request.name = Some(String::from("alpha"));
    alpha_request.cols = Some(80);
    alpha_request.rows = Some(24);
    let alpha = harness.open_pty(&alpha_request, Some("agent"), None).expect("alpha opens");

    let mut beta_request =
        open_program_request("s-multi", "/bin/sh", &["-c", "printf 'BETA_%s\\n' MARKER; sleep 30"]);
    beta_request.name = Some(String::from("beta"));
    let beta = harness.open_pty(&beta_request, Some("agent"), None).expect("beta opens");

    let alpha_screen = screen_request("s-multi", &alpha);
    let beta_screen = screen_request("s-multi", &beta);
    wait_screen_contains(&harness, &alpha_screen, "ALPHA_MARKER");
    wait_screen_contains(&harness, &beta_screen, "BETA_MARKER");
    let alpha_view = harness.screen(&alpha_screen).expect("alpha screen");
    let beta_view = harness.screen(&beta_screen).expect("beta screen");
    assert!(!alpha_view.text.contains("BETA_MARKER"));
    assert!(!beta_view.text.contains("ALPHA_MARKER"));
    assert_eq!((alpha_view.cols, alpha_view.rows), (80, 24));

    let owner = owner("agent", "s-multi");
    let summaries = harness.list_owned(&owner, 64);
    assert_eq!(summaries.len(), 2);
    let alpha_summary = summaries
        .iter()
        .find(|summary| summary.name.as_deref() == Some("alpha"))
        .expect("alpha summary");
    assert_eq!(alpha_summary.kind, TerminalKind::Pty);
    assert_eq!(alpha_summary.command, "/bin/sh");
    assert_eq!(alpha_summary.args.len(), 2);
    assert_eq!(alpha_summary.cwd, None);
    assert_eq!((alpha_summary.cols, alpha_summary.rows), (80, 24));
    assert!(alpha_summary.running);
    assert!(alpha_summary.exit_status.is_none());
    assert!(alpha_summary.output_revision >= 1);
    assert!(alpha_summary.output_total_bytes > 0);
    assert!(alpha_summary.output_tail.contains("ALPHA_MARKER"));
    assert!(alpha_summary.output_tail.len() <= 64 + 7);
    assert!(alpha_summary.elapsed_ms < 10_000);
    assert!(alpha_summary.last_activity_ms < 10_000);

    harness.kill(&kill_request("s-multi", &alpha)).expect("kill alpha");
    wait_exit(&harness, "s-multi", &alpha);
    let beta_snapshot = harness
        .output_snapshot(&output_request("s-multi", &beta))
        .expect("beta survives alpha kill");
    assert!(beta_snapshot.running);
    assert!(beta_snapshot.combined_output.contains("BETA_MARKER"));
}

#[test]
fn pty_output_cap_and_output_since_filter_chunks() {
    let harness = TestTerminals::new();
    let mut capped_request =
        open_program_request("s-out-cap", "/bin/sh", &["-c", "printf 'ABCDEFGHIJ'"]);
    capped_request.output_byte_limit = Some(5);
    let capped = harness.open_pty(&capped_request, Some("agent"), None).expect("capped PTY");
    let capped_output = output_request("s-out-cap", &capped);
    let capped_snapshot = wait_until("capped PTY output", Duration::from_secs(10), || {
        let snapshot = harness.output_snapshot(&capped_output).ok()?;
        (snapshot.exit_status.is_some() && snapshot.total_bytes == 10).then_some(snapshot)
    });
    assert!(capped_snapshot.truncated);
    assert_eq!(capped_snapshot.combined_output, "FGHIJ");
    assert!(!capped_snapshot.chunks.is_empty());

    let since_terminal = open_program(&harness, "s-since", Some("agent"), "/bin/sh", &[]);
    let since_screen = screen_request("s-since", &since_terminal);
    wait_until("sh prompt before output_since", Duration::from_secs(10), || {
        let screen = harness.screen(&since_screen).ok()?;
        (!screen.text.trim().is_empty()).then_some(())
    });
    let since_output = output_request("s-since", &since_terminal);
    let before = harness.output_snapshot(&since_output).expect("before output snapshot");
    let last_sequence = before.chunks.last().map_or(0, |chunk| chunk.sequence);
    harness
        .input(&input_request("s-since", &since_terminal, b"printf 'SECOND_%s\\n' MARKER\n"))
        .expect("input for output_since");
    let filtered = wait_until("output_since marker", Duration::from_secs(10), || {
        let snapshot = harness.output_since(&since_output, last_sequence).ok()?;
        snapshot.combined_output.contains("SECOND_MARKER").then_some(snapshot)
    });
    assert!(filtered.chunks.iter().all(|chunk| chunk.sequence > last_sequence));
    assert!(filtered.combined_output.contains("SECOND_MARKER"));
    let sequences = filtered.chunks.iter().map(|chunk| chunk.sequence).collect::<Vec<_>>();
    assert!(sequences.windows(2).all(|pair| pair[0] < pair[1]));
}

#[test]
fn pty_open_validates_env_cwd_and_command() {
    let harness = TestTerminals::new();

    let mut request = base_open_request("s-validate");
    request.command = Some(String::from("/bin/sh"));
    request.env = vec![(String::from("BAD;NAME"), String::from("1"))];
    let invalid_name = error_message(harness.open_pty(&request, Some("agent"), None));
    assert!(invalid_name.contains("valid shell identifier"), "{invalid_name}");

    request.env = vec![(String::from("EE_WORKSPACE_TRUSTED"), String::from("1"))];
    let reserved = error_message(harness.open_pty(&request, Some("agent"), None));
    assert!(reserved.contains("reserved"), "{reserved}");

    request.env.clear();
    request.cwd = Some(PathBuf::from("relative/path"));
    let cwd_error = error_message(harness.open_pty(&request, Some("agent"), None));
    assert!(cwd_error.contains("absolute"), "{cwd_error}");

    request.cwd = None;
    request.command = Some(String::from("   "));
    let empty = error_message(harness.open_pty(&request, Some("agent"), None));
    assert!(empty.contains("must not be empty"), "{empty}");
    assert_eq!(harness.tracked_count(), 0);

    let mut valid =
        open_program_request("s-env", "/bin/sh", &["-c", "printf 'ENV_%s\\n' \"$PTY_TEST\""]);
    valid.env = vec![(String::from("PTY_TEST"), String::from("OK"))];
    let terminal_id = harness.open_pty(&valid, Some("agent"), None).expect("valid env PTY");
    wait_screen_contains(&harness, &screen_request("s-env", &terminal_id), "ENV_OK");
}

#[tokio::test]
async fn command_terminal_wait_activity_reports_exit() {
    let harness = TestTerminals::new();
    let created = harness
        .spawn(
            &CreateTerminalRequest::new(SessionId::new("s-cmd-wait"), "/bin/sh")
                .args(vec![String::from("-c"), String::from("exit 4")]),
            Some("agent"),
        )
        .expect("command terminal spawns");
    let terminal_id = created.terminal_id.0.to_string();
    let result = harness
        .wait_activity(&wait_activity_request("s-cmd-wait", &terminal_id, 5_000))
        .await
        .expect("command wait_activity");
    assert_eq!(result.activity, TerminalActivityKind::Exit);
    assert!(!result.running);
    assert_eq!(result.exit_status.and_then(|status| status.exit_code), Some(4));
}

#[tokio::test]
async fn pty_wait_for_exit_reports_exit_code_and_resolves_on_kill() {
    let harness = TestTerminals::new();
    let terminal_id =
        open_program(&harness, "s-wfe", Some("agent"), "/bin/sh", &["-c", "printf DONE; exit 3"]);
    let exit_request = WaitForTerminalExitRequest::new(
        SessionId::new("s-wfe"),
        TerminalId::new(terminal_id.clone()),
    );
    let response =
        tokio::time::timeout(Duration::from_secs(5), harness.wait_for_exit(&exit_request))
            .await
            .expect("wait_for_exit timed out")
            .expect("wait_for_exit");
    assert_eq!(response.exit_status.exit_code, Some(3));
    assert_eq!(response.exit_status.signal, None);
    let snapshot = harness
        .output_snapshot(&output_request("s-wfe", &terminal_id))
        .expect("post-exit output snapshot");
    assert!(
        snapshot.combined_output.contains("DONE"),
        "final output must be visible when wait_for_exit returns: {:?}",
        snapshot.combined_output
    );

    let sleep_id = open_program(&harness, "s-wfe", Some("agent"), "/bin/sleep", &["30"]);
    let sleep_request =
        WaitForTerminalExitRequest::new(SessionId::new("s-wfe"), TerminalId::new(sleep_id.clone()));
    let terminals = harness.handle();
    let waiting = tokio::spawn(async move { terminals.wait_for_exit(&sleep_request).await });
    tokio::task::yield_now().await;
    harness.kill(&kill_request("s-wfe", &sleep_id)).expect("kill sleeping PTY");
    let response = tokio::time::timeout(Duration::from_secs(5), waiting)
        .await
        .expect("wait_for_exit task timed out")
        .expect("wait_for_exit task panicked")
        .expect("wait_for_exit after kill");
    assert!(
        response.exit_status.signal.as_deref().is_some_and(|signal| !signal.is_empty()),
        "killed PTY should report signal: {:?}",
        response.exit_status
    );
}

#[test]
fn pty_attach_seed_and_screen_watch_follow_revision_and_exact_owner() {
    let harness = TestTerminals::new();
    // Use a silent process so asynchronous shell prompt / SIGWINCH output
    // cannot race with the exact resize revision assertions below.
    let terminal_id = open_program(&harness, "s-attach", Some("agent"), "/bin/sleep", &["30"]);
    let pty_owner = owner("agent", "s-attach");
    let mut attach = harness.attach_owned(&pty_owner, &terminal_id).expect("attach seed");
    assert_eq!(attach.summary.terminal_id, terminal_id);
    assert_eq!(attach.summary.kind, TerminalKind::Pty);
    assert!(attach.summary.running);
    assert!(!attach.screen_rx.has_changed().expect("screen watch open"));
    assert!(!attach.exit_rx.has_changed().expect("exit watch open"));

    let resized = harness
        .resize(&resize_request("s-attach", &terminal_id, 100, 40))
        .expect("resize attached PTY");
    assert!(attach.screen_rx.has_changed().expect("screen watch changed"));
    attach.screen_rx.borrow_and_update();
    assert_eq!(*attach.screen_rx.borrow(), resized.revision);
    assert!(!attach.screen_rx.has_changed().expect("screen watch consumed"));
    let refreshed = harness.screen_owned(&pty_owner, &terminal_id).expect("owned screen");
    assert_eq!((refreshed.cols, refreshed.rows), (100, 40));
    assert_eq!(refreshed.revision, resized.revision);

    let foreign = owner("other-agent", "s-attach");
    for error in [
        error_message(harness.attach_owned(&foreign, &terminal_id)),
        error_message(harness.screen_owned(&foreign, &terminal_id)),
    ] {
        assert!(error.contains("terminal_not_owned"), "unexpected error: {error}");
    }

    let created = harness
        .spawn(
            &CreateTerminalRequest::new(SessionId::new("s-attach"), "/bin/sleep")
                .args(vec![String::from("30")]),
            Some("agent"),
        )
        .expect("command terminal spawns");
    let command_id = created.terminal_id.0.to_string();
    for error in [
        error_message(harness.attach_owned(&pty_owner, &command_id)),
        error_message(harness.screen_owned(&pty_owner, &command_id)),
    ] {
        assert!(error.contains("terminal_kind_mismatch"), "unexpected error: {error}");
    }
    assert!(
        error_message(harness.attach_owned(&pty_owner, "missing")).contains("terminal_not_found")
    );
}

#[test]
fn pty_owned_input_and_resize_are_exact_owner_and_reject_closed() {
    let harness = TestTerminals::new();
    let terminal_id = open_program(&harness, "s-exact", Some("agent"), "/bin/cat", &[]);
    let exact = owner("agent", "s-exact");
    let foreign_agent = owner("other-agent", "s-exact");
    for error in [
        error_message(harness.input_owned(&foreign_agent, &terminal_id, b"x")),
        error_message(harness.resize_owned(&foreign_agent, &terminal_id, 80, 24)),
    ] {
        assert!(error.contains("terminal_not_owned"), "unexpected error: {error}");
    }

    let input =
        harness.input_owned(&exact, &terminal_id, b"EXACT_INPUT\n").expect("exact owner input");
    assert_eq!(input.bytes_written, 12);
    wait_output_contains(&harness, &output_request("s-exact", &terminal_id), "EXACT_INPUT");
    let resized = harness.resize_owned(&exact, &terminal_id, 100, 40).expect("exact owner resize");
    assert_eq!((resized.cols, resized.rows), (100, 40));
    let summary = harness
        .list_owned(&exact, 0)
        .into_iter()
        .find(|summary| summary.terminal_id == terminal_id)
        .expect("owned summary");
    assert_eq!((summary.cols, summary.rows), (100, 40));

    let created = harness
        .spawn(
            &CreateTerminalRequest::new(SessionId::new("s-exact"), "/bin/sleep")
                .args(vec![String::from("30")]),
            Some("agent"),
        )
        .expect("command terminal spawns");
    let command_id = created.terminal_id.0.to_string();
    for error in [
        error_message(harness.input_owned(&exact, &command_id, b"x")),
        error_message(harness.resize_owned(&exact, &command_id, 80, 24)),
    ] {
        assert!(error.contains("terminal_kind_mismatch"), "unexpected error: {error}");
    }

    harness.kill(&kill_request("s-exact", &terminal_id)).expect("kill PTY");
    for error in [
        error_message(harness.input_owned(&exact, &terminal_id, b"x")),
        error_message(harness.resize_owned(&exact, &terminal_id, 80, 24)),
    ] {
        assert!(error.contains("not running"), "unexpected error: {error}");
    }
}
