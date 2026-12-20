use std::time::Duration;

use ee_sandbox::SandboxSpec;

use super::pty::{ensure_pty_term, resolve_pty_shell};
use super::pty_test_support::*;
use super::*;

fn has_shell_prompt(text: &str) -> bool {
    text.contains('$') || text.contains('#') || text.contains('%')
}

fn parse_pid_after(text: &str, marker: &str) -> u32 {
    let start =
        text.find(marker).unwrap_or_else(|| panic!("missing marker {marker:?} in output {text:?}"))
            + marker.len();
    let digits = text[start..].chars().take_while(char::is_ascii_digit).collect::<String>();
    digits.parse().unwrap_or_else(|error| panic!("invalid pid after {marker:?}: {error}"))
}

#[test]
fn shell_resolution_uses_valid_shell_and_falls_back() {
    let temp = tempfile::tempdir().expect("tempdir");
    let shell = temp.path().join("custom-shell");
    std::fs::write(&shell, "#!/bin/sh\n").expect("write shell");
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&shell, std::fs::Permissions::from_mode(0o755))
        .expect("make shell executable");
    let shell_text = shell.to_str().expect("utf8 shell path");

    assert_eq!(resolve_pty_shell(Some(shell_text)), shell_text);
    let non_executable = temp.path().join("not-executable");
    std::fs::write(&non_executable, "#!/bin/sh\n").expect("write non-executable shell");
    std::fs::set_permissions(&non_executable, std::fs::Permissions::from_mode(0o644))
        .expect("remove execute bits");
    assert_eq!(resolve_pty_shell(non_executable.to_str()), "/bin/sh");
    assert_eq!(resolve_pty_shell(None), "/bin/sh");
    assert_eq!(resolve_pty_shell(Some("")), "/bin/sh");
    assert_eq!(resolve_pty_shell(Some("sh")), "/bin/sh");
    assert_eq!(resolve_pty_shell(Some("/definitely/missing/shell")), "/bin/sh");
    assert_eq!(resolve_pty_shell(Some(temp.path().to_str().expect("temp path"))), "/bin/sh");
}

#[test]
fn pty_geometry_defaults_and_clamps() {
    assert_eq!(clamp_pty_size(None, None), (120, 30));
    assert_eq!(clamp_pty_size(Some(1), Some(1)), (20, 5));
    assert_eq!(clamp_pty_size(Some(999), Some(999)), (400, 200));
    assert_eq!(clamp_pty_size(Some(100), Some(40)), (100, 40));
    assert_eq!(TerminalKind::Command.as_str(), "command");
    assert_eq!(TerminalKind::Pty.as_str(), "pty");
}

#[test]
fn pty_term_defaults_only_when_missing() {
    let mut env = vec![(String::from("PATH"), String::from("/bin"))];
    ensure_pty_term(&mut env);
    assert!(env.contains(&(String::from("TERM"), String::from("xterm-256color"))));

    ensure_pty_term(&mut env);
    assert_eq!(env.iter().filter(|(name, _)| name == "TERM").count(), 1);

    let custom = vec![(String::from("TERM"), String::from("custom"))];
    let mut env = custom.clone();
    ensure_pty_term(&mut env);
    assert_eq!(env, custom);
}

#[test]
fn default_shell_spawns_and_accepts_input() {
    let harness = TestTerminals::new();
    let terminal_id = open_default_shell(&harness, "s-default", Some("agent"));
    let screen_request = screen_request("s-default", &terminal_id);

    wait_until("default shell startup", Duration::from_secs(10), || {
        let screen = harness.screen(&screen_request).ok()?;
        (!screen.text.trim().is_empty()).then_some(())
    });

    let command = b"printf 'DEFAULT_%s\\n' SHELL\n";
    let result = harness
        .input(&input_request("s-default", &terminal_id, command))
        .expect("input to default shell");
    assert_eq!(result.bytes_written, command.len());
    wait_screen_contains(&harness, &screen_request, "DEFAULT_SHELL");
}

#[test]
fn sh_shell_renders_prompt_and_command_output() {
    let harness = TestTerminals::new();
    let terminal_id = open_program(&harness, "s-sh", Some("agent"), "/bin/sh", &[]);
    let screen_request = screen_request("s-sh", &terminal_id);

    wait_until("sh prompt", Duration::from_secs(10), || {
        let screen = harness.screen(&screen_request).ok()?;
        has_shell_prompt(&screen.text).then_some(())
    });

    harness
        .input(&input_request("s-sh", &terminal_id, b"printf 'ECHO_%s\\n' INPUT\n"))
        .expect("input to sh");
    let screen = wait_screen_contains(&harness, &screen_request, "ECHO_INPUT");
    assert!(has_shell_prompt(&screen.text), "prompt should follow output: {:?}", screen.text);
    wait_output_contains(&harness, &output_request("s-sh", &terminal_id), "ECHO_INPUT");
}

#[test]
fn pty_input_echoes_through_terminal() {
    let harness = TestTerminals::new();
    let terminal_id = open_program(&harness, "s-echo", Some("agent"), "/bin/cat", &[]);
    let screen_request = screen_request("s-echo", &terminal_id);

    harness.input(&input_request("s-echo", &terminal_id, b"ECHO_ME\n")).expect("input to cat");
    wait_screen_contains(&harness, &screen_request, "ECHO_ME");
    wait_output_contains(&harness, &output_request("s-echo", &terminal_id), "ECHO_ME");
}

#[test]
fn pty_screen_renders_ansi_and_utf8() {
    let harness = TestTerminals::new();
    let terminal_id = open_program(
        &harness,
        "s-ansi",
        Some("agent"),
        "/bin/sh",
        &["-c", "printf '\\033[31mRED\\033[0m café\\n'"],
    );
    wait_exit(&harness, "s-ansi", &terminal_id);
    let screen = wait_screen_contains(&harness, &screen_request("s-ansi", &terminal_id), "café");
    assert!(screen.text.contains("RED"), "rendered screen: {:?}", screen.text);
    assert!(!screen.text.contains('\u{1b}'), "escape sequences must be rendered away");
    assert_eq!((screen.cols, screen.rows), (120, 30));
    assert!(!screen.running);
    assert_eq!(screen.exit_status.and_then(|status| status.exit_code), Some(0));
    assert!(screen.output_revision >= 1);
}

#[test]
fn pty_screen_is_visible_and_bounded() {
    let harness = TestTerminals::new();
    let script = "i=0; while [ \"$i\" -lt 40 ]; do printf 'ROW_%s\\n' \"$i\"; i=$((i+1)); done";
    let terminal_id =
        open_program(&harness, "s-bounded", Some("agent"), "/bin/sh", &["-c", script]);
    wait_exit(&harness, "s-bounded", &terminal_id);
    let screen =
        wait_screen_contains(&harness, &screen_request("s-bounded", &terminal_id), "ROW_39");
    assert!(!screen.text.contains("ROW_0"), "old rows must scroll off the visible screen");
    assert!(screen.text.lines().count() <= usize::from(screen.rows));
    assert!(screen.text.lines().all(|line| line.chars().count() <= usize::from(screen.cols)));
}

#[test]
fn pty_alternate_screen_toggles_and_restores() {
    let harness = TestTerminals::new();
    let terminal_id = open_program(
        &harness,
        "s-alt",
        Some("agent"),
        "/bin/sh",
        &["-c", "printf '\\033[?1049hALT-VIEW'; read x; printf '\\033[?1049lMAIN-VIEW'"],
    );
    let screen_request = screen_request("s-alt", &terminal_id);

    let alt = wait_screen_contains(&harness, &screen_request, "ALT-VIEW");
    assert!(alt.alternate_screen, "alternate screen should be active");

    harness.input(&input_request("s-alt", &terminal_id, b"x\n")).expect("input to read");
    wait_exit(&harness, "s-alt", &terminal_id);
    let main = wait_screen_contains(&harness, &screen_request, "MAIN-VIEW");
    assert!(!main.alternate_screen, "alternate screen should be restored");
}

#[test]
fn pty_resize_updates_pty_and_parser_geometry() {
    let harness = TestTerminals::new();
    let terminal_id = open_program(&harness, "s-resize", Some("agent"), "/bin/sh", &[]);
    let screen_request = screen_request("s-resize", &terminal_id);
    wait_until("sh prompt before resize", Duration::from_secs(10), || {
        let screen = harness.screen(&screen_request).ok()?;
        (!screen.text.trim().is_empty()).then_some(())
    });

    let before = harness.screen(&screen_request).expect("initial screen");
    let resized =
        harness.resize(&resize_request("s-resize", &terminal_id, 100, 40)).expect("resize PTY");
    assert_eq!((resized.cols, resized.rows), (100, 40));
    assert!(resized.revision > before.revision);

    let screen = harness.screen(&screen_request).expect("resized screen");
    assert_eq!((screen.cols, screen.rows), (100, 40));
    assert!(screen.revision >= resized.revision);

    harness.input(&input_request("s-resize", &terminal_id, b"stty size\n")).expect("stty size");
    wait_screen_contains(&harness, &screen_request, "40 100");

    let clamped =
        harness.resize(&resize_request("s-resize", &terminal_id, 1, 999)).expect("clamped resize");
    assert_eq!((clamped.cols, clamped.rows), (20, 200));
    let clamped_screen = harness.screen(&screen_request).expect("clamped screen");
    assert_eq!((clamped_screen.cols, clamped_screen.rows), (20, 200));
}

#[test]
fn pty_resize_rejects_exited_session() {
    let harness = TestTerminals::new();
    let terminal_id =
        open_program(&harness, "s-resize-exit", Some("agent"), "/bin/sh", &["-c", "exit 3"]);
    wait_exit(&harness, "s-resize-exit", &terminal_id);
    let error =
        error_message(harness.resize(&resize_request("s-resize-exit", &terminal_id, 80, 24)));
    assert!(error.contains("not running"), "unexpected error: {error}");
}

#[test]
fn pty_input_rejects_invalid_utf8_and_oversize_payloads() {
    let harness = TestTerminals::new();
    let terminal_id = open_program(&harness, "s-input", Some("agent"), "/bin/cat", &[]);

    let invalid =
        error_message(harness.input(&input_request("s-input", &terminal_id, &[0xff, 0xfe])));
    assert!(invalid.contains("UTF-8"), "unexpected error: {invalid}");

    let oversize = vec![b'a'; MAX_PTY_INPUT_BYTES + 1];
    let too_large =
        error_message(harness.input(&input_request("s-input", &terminal_id, &oversize)));
    assert!(too_large.contains("cap"), "unexpected error: {too_large}");

    let valid = b"VALID_INPUT\n";
    let result =
        harness.input(&input_request("s-input", &terminal_id, valid)).expect("valid input");
    assert_eq!(result.bytes_written, valid.len());
    wait_output_contains(&harness, &output_request("s-input", &terminal_id), "VALID_INPUT");
}

#[test]
fn pty_input_write_times_out_when_fd_blocks() {
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};

    let mut fds = [-1; 2];
    assert_eq!(unsafe { libc::pipe(fds.as_mut_ptr()) }, 0, "pipe creation failed");
    let read_fd = unsafe { OwnedFd::from_raw_fd(fds[0]) };
    let write_fd = unsafe { OwnedFd::from_raw_fd(fds[1]) };
    let fd = write_fd.as_raw_fd();
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    assert!(flags >= 0, "fcntl F_GETFL failed");
    assert_eq!(unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) }, 0);

    let fill = [b'x'; 4096];
    loop {
        let count = unsafe { libc::write(fd, fill.as_ptr().cast::<libc::c_void>(), fill.len()) };
        if count >= 0 {
            continue;
        }
        let error = std::io::Error::last_os_error();
        assert_eq!(error.kind(), std::io::ErrorKind::WouldBlock, "fill pipe: {error}");
        break;
    }

    let error = super::pty::write_fd_bounded(fd, b"blocked", Duration::from_millis(50))
        .expect_err("write to full pipe must time out");
    assert!(error.to_string().contains("timed out"), "unexpected error: {error}");

    drop(read_fd);
    drop(write_fd);
}

#[test]
fn pty_input_reports_closed_terminal() {
    let harness = TestTerminals::new();
    let terminal_id = open_program(&harness, "s-closed", Some("agent"), "/bin/cat", &[]);
    harness.kill(&kill_request("s-closed", &terminal_id)).expect("kill cat");

    let closed = error_message(harness.input(&input_request("s-closed", &terminal_id, b"x")));
    assert!(closed.contains("not running"), "unexpected error: {closed}");
}

#[tokio::test]
async fn pty_wait_activity_times_out_without_events() {
    let harness = TestTerminals::new();
    let terminal_id =
        open_program(&harness, "s-wait-timeout", Some("agent"), "/bin/sleep", &["30"]);

    let result = harness
        .wait_activity(&wait_activity_request("s-wait-timeout", &terminal_id, 80))
        .await
        .expect("wait timeout");
    assert_eq!(result.activity, TerminalActivityKind::Timeout);
    assert!(result.running);
    assert!(result.elapsed_ms >= 40, "elapsed_ms: {}", result.elapsed_ms);
}

#[tokio::test]
async fn pty_wait_activity_reports_output_advance() {
    let harness = TestTerminals::new();
    let terminal_id = open_program(
        &harness,
        "s-wait-output",
        Some("agent"),
        "/bin/sh",
        &["-c", "sleep 0.15; printf WAKE; sleep 30"],
    );

    let result = harness
        .wait_activity(&wait_activity_request("s-wait-output", &terminal_id, 5_000))
        .await
        .expect("wait output");
    assert_eq!(result.activity, TerminalActivityKind::Output);
    assert!(result.running);
    assert!(result.output_sequence > 0);
    wait_screen_contains(&harness, &screen_request("s-wait-output", &terminal_id), "WAKE");
}

#[tokio::test]
async fn pty_wait_activity_reports_screen_revision_advance() {
    let harness = TestTerminals::new();
    let terminal_id = open_program(&harness, "s-wait-screen", Some("agent"), "/bin/sleep", &["30"]);
    let initial =
        harness.screen(&screen_request("s-wait-screen", &terminal_id)).expect("initial screen");
    let mut request = wait_activity_request("s-wait-screen", &terminal_id, 2_000);
    request.after_screen_revision = Some(initial.revision);

    let terminals = harness.handle();
    let task = tokio::spawn(async move { terminals.wait_activity(&request).await });
    tokio::task::yield_now().await;
    harness
        .resize(&resize_request("s-wait-screen", &terminal_id, 100, 40))
        .expect("resize for screen activity");

    let result = tokio::time::timeout(Duration::from_secs(5), task)
        .await
        .expect("wait_activity task timed out")
        .expect("wait_activity task panicked")
        .expect("screen activity");
    assert_eq!(result.activity, TerminalActivityKind::Screen);
    assert_eq!(result.output_sequence, initial.output_revision);
    assert!(result.screen_revision > initial.revision);
    assert!(result.running);
}

#[tokio::test]
async fn pty_wait_activity_reports_exit_status() {
    let harness = TestTerminals::new();
    let terminal_id =
        open_program(&harness, "s-wait-exit", Some("agent"), "/bin/sh", &["-c", "exit 7"]);

    let result = harness
        .wait_activity(&wait_activity_request("s-wait-exit", &terminal_id, 5_000))
        .await
        .expect("wait exit");
    assert_eq!(result.activity, TerminalActivityKind::Exit);
    assert!(!result.running);
    let status = result.exit_status.expect("exit status");
    assert_eq!(status.exit_code, Some(7));
    assert_eq!(status.signal, None);
}

#[test]
fn pty_ctrl_c_interrupts_command_and_shell_stays_usable() {
    let harness = TestTerminals::new();
    let terminal_id = open_program(&harness, "s-int", Some("agent"), "/bin/sh", &[]);
    let screen_request = screen_request("s-int", &terminal_id);
    wait_until("sh prompt before interrupt", Duration::from_secs(10), || {
        let screen = harness.screen(&screen_request).ok()?;
        has_shell_prompt(&screen.text).then_some(())
    });

    harness
        .input(&input_request("s-int", &terminal_id, b"printf 'BEFORE_%s\\n' CTRL_C; sleep 30\n"))
        .expect("start sleep");
    wait_screen_contains(&harness, &screen_request, "BEFORE_CTRL_C");

    harness.input(&input_request("s-int", &terminal_id, &[0x03])).expect("send Ctrl-C");
    harness
        .input(&input_request("s-int", &terminal_id, b"printf 'AFTER_%s\\n' CTRL_C\n"))
        .expect("command after Ctrl-C");
    wait_screen_contains(&harness, &screen_request, "AFTER_CTRL_C");
    let output = harness
        .output_snapshot(&output_request("s-int", &terminal_id))
        .expect("output after Ctrl-C");
    assert!(output.running, "shell must survive Ctrl-C");
}

#[test]
fn pty_kill_reaps_shell_and_session_children() {
    let harness = TestTerminals::new();
    let terminal_id = open_program(
        &harness,
        "s-kill",
        Some("agent"),
        "/bin/sh",
        &["-c", "sleep 30 & printf 'CHILD_%s\\n' \"$!\"; wait"],
    );
    let output_request = output_request("s-kill", &terminal_id);
    let snapshot = wait_output_contains(&harness, &output_request, "CHILD_");
    let child_pid = parse_pid_after(&snapshot.combined_output, "CHILD_");
    let shell_pid = harness.pty_pid_for_test(&terminal_id).expect("shell pid");
    assert!(process_alive(shell_pid), "shell should be running");
    assert!(process_alive(child_pid), "child should be running");

    harness.kill(&kill_request("s-kill", &terminal_id)).expect("kill PTY session");
    wait_process_gone(shell_pid);
    wait_process_gone(child_pid);

    let snapshot = harness.output_snapshot(&output_request).expect("post-kill snapshot");
    assert!(!snapshot.running);
    let status = snapshot.exit_status.expect("exit status after kill");
    assert!(
        status.signal.as_deref().is_some_and(|signal| !signal.is_empty()),
        "kill should record terminating signal: {status:?}"
    );
}

#[test]
fn pty_release_kills_background_child_after_shell_exit() {
    let harness = TestTerminals::new();
    let terminal_id = open_program(
        &harness,
        "s-bg",
        Some("agent"),
        "/bin/sh",
        &["-c", "trap '' HUP; sleep 30 & printf 'BG_%s\\n' \"$!\"; exit 0"],
    );
    let output_request = output_request("s-bg", &terminal_id);
    let snapshot = wait_output_contains(&harness, &output_request, "BG_");
    let child_pid = parse_pid_after(&snapshot.combined_output, "BG_");
    let shell_pid = harness.pty_pid_for_test(&terminal_id).expect("shell pid");
    wait_process_gone(shell_pid);
    assert!(process_alive(child_pid), "background child should outlive the shell");

    harness.release(&release_request("s-bg", &terminal_id)).expect("release PTY");
    wait_process_gone(child_pid);
    assert_eq!(harness.tracked_count(), 0);
}

#[test]
fn pty_release_kills_process_and_drops_retained_output() {
    let harness = TestTerminals::new();
    let terminal_id = open_program(&harness, "s-release", Some("agent"), "/bin/cat", &[]);
    let pid = harness.pty_pid_for_test(&terminal_id).expect("cat pid");
    harness
        .input(&input_request("s-release", &terminal_id, b"RELEASE_MARKER\n"))
        .expect("input before release");
    wait_output_contains(&harness, &output_request("s-release", &terminal_id), "RELEASE_MARKER");

    harness.release(&release_request("s-release", &terminal_id)).expect("release PTY");
    wait_process_gone(pid);

    let output_error = error_message(harness.output(&output_request("s-release", &terminal_id)));
    assert!(output_error.contains("terminal_not_found"), "unexpected error: {output_error}");
    let screen_error = error_message(harness.screen(&screen_request("s-release", &terminal_id)));
    assert!(screen_error.contains("terminal_not_found"), "unexpected error: {screen_error}");
    assert!(harness.display_output(&terminal_id).is_none(), "released PTY output must drop");
    let owner =
        TerminalOwner { agent_id: String::from("agent"), session_id: String::from("s-release") };
    assert!(harness.list_owned(&owner, 128).is_empty());
}

#[test]
fn dropping_last_terminal_manager_reaps_pty_and_session_children() {
    let terminals = AgentTerminals::default();
    let request = open_program_request(
        "s-drop-manager",
        "/bin/sh",
        &["-c", "sleep 30 & printf 'DROP_%s\\n' \"$!\"; wait"],
    );
    let terminal_id =
        terminals.open_pty(&request, Some("agent"), None).expect("open PTY for drop test");
    let output_request = output_request("s-drop-manager", &terminal_id);
    let snapshot = wait_until("drop test child output", Duration::from_secs(10), || {
        let snapshot = terminals.output_snapshot(&output_request).ok()?;
        snapshot.combined_output.contains("DROP_").then_some(snapshot)
    });
    let child_pid = parse_pid_after(&snapshot.combined_output, "DROP_");
    let shell_pid = terminals.pty_pid_for_test(&terminal_id).expect("shell pid");
    assert!(process_alive(shell_pid), "shell should be running");
    assert!(process_alive(child_pid), "child should be running");

    drop(terminals);

    wait_process_gone(shell_pid);
    wait_process_gone(child_pid);
}

#[test]
fn dropping_one_manager_clone_keeps_pty_until_last_clone_closes() {
    let terminals = AgentTerminals::default();
    let request = open_program_request("s-drop-clones", "/bin/cat", &[]);
    let terminal_id =
        terminals.open_pty(&request, Some("agent"), None).expect("open PTY for clone drop test");
    let pid = terminals.pty_pid_for_test(&terminal_id).expect("pid");
    let peer = terminals.clone();

    drop(terminals);
    assert!(process_alive(pid), "PTY must remain owned while another manager clone lives");

    drop(peer);
    wait_process_gone(pid);
}

#[test]
fn dropping_last_terminal_manager_reaps_sandboxed_pty() {
    if !ee_sandbox::cached_probe().available {
        return;
    }
    let temp = tempfile::tempdir().expect("tempdir");
    let spec = SandboxSpec::new(temp.path(), temp.path()).expect("sandbox spec");
    let terminals = AgentTerminals::default();
    let mut request = open_program_request("s-drop-sandbox", "/bin/sh", &["-c", "sleep 30"]);
    request.cwd = Some(temp.path().to_path_buf());
    let terminal_id = terminals
        .open_pty(&request, Some("agent"), Some(&spec))
        .expect("open sandboxed PTY for drop test");
    let pid = terminals.pty_pid_for_test(&terminal_id).expect("sandbox leader pid");
    assert!(process_alive(pid), "sandboxed PTY leader should be running");

    drop(terminals);

    wait_process_gone(pid);
}

#[test]
fn pty_direct_argv_keeps_arguments_literal() {
    let harness = TestTerminals::new();
    let terminal_id =
        open_program(&harness, "s-argv", Some("agent"), "/bin/echo", &["$(printf INJECTED)"]);
    let screen = wait_screen_contains(
        &harness,
        &screen_request("s-argv", &terminal_id),
        "$(printf INJECTED)",
    );
    assert!(screen.text.contains("$(printf INJECTED)"), "screen: {:?}", screen.text);
}

#[test]
fn pty_sandbox_failure_fails_closed_without_unsandboxed_fallback() {
    let temp = tempfile::tempdir().expect("tempdir");
    let spec = SandboxSpec::new(temp.path(), temp.path()).expect("sandbox spec");
    std::fs::remove_dir_all(temp.path()).expect("remove sandbox workspace");

    let harness = TestTerminals::new();
    let request = open_program_request("s-sandbox", "/bin/sh", &["-c", "exit 0"]);
    let error = error_message(harness.open_pty(&request, Some("agent"), Some(&spec)));
    assert!(error.contains("terminal sandbox"), "unexpected sandbox error: {error}");

    let owner =
        TerminalOwner { agent_id: String::from("agent"), session_id: String::from("s-sandbox") };
    assert!(harness.list_owned(&owner, 128).is_empty());
    assert_eq!(harness.tracked_count(), 0);
}
