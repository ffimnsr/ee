//! Read-only `/terminal attach` UI, scrolling, cleanup, and PTY refresh tests.

use super::*;
use crossterm::event::{MouseEvent, MouseEventKind};
use ee_agent_protocol::{CreateTerminalRequest, SessionId, TerminalExitStatus};
use ratatui::layout::Rect;
use tokio::sync::watch;

use crate::app::agent_pane::TerminalAttachView;
use crate::app::{AgentTerminals, TerminalInputRequest, TerminalOpenRequest, TerminalOwner};

fn render_text(app: &App, width: u16, height: u16) -> String {
    let backend = TestBackend::new(width, height);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|frame| ui(frame, app)).unwrap();
    let buffer = terminal.backend().buffer();
    let mut text = String::new();
    for y in 0..height {
        for x in 0..width {
            text.push_str(buffer.cell((x, y)).unwrap().symbol());
        }
        text.push('\n');
    }
    text
}

fn fake_attach_view(
    running: bool,
    exit_code: Option<u32>,
) -> (TerminalAttachView, watch::Sender<u64>, watch::Sender<bool>) {
    let (screen_tx, screen_rx) = watch::channel(1u64);
    let (exit_tx, exit_rx) = watch::channel(!running);
    let exit_status = exit_code.map(|code| TerminalExitStatus::new().exit_code(Some(code)));
    let text =
        (0..40).map(|index| format!("SCREEN_ROW_{index:02}_MARKER")).collect::<Vec<_>>().join("\n");
    let view = TerminalAttachView {
        owner: TerminalOwner { agent_id: String::from("fake"), session_id: String::from("s1") },
        terminal_id: String::from("term-fake"),
        name: Some(String::from("demo")),
        kind: String::from("pty"),
        cols: 80,
        rows: 40,
        cursor_row: 3,
        cursor_col: 5,
        alternate_screen: false,
        running,
        exit_status,
        revision: 7,
        text,
        scroll_row: 0,
        scroll_col: 0,
        unavailable: false,
        note: None,
        screen_rx,
        exit_rx,
    };
    (view, screen_tx, exit_tx)
}

struct KillGuard(AgentTerminals);

impl Drop for KillGuard {
    fn drop(&mut self) {
        self.0.kill_all();
    }
}

#[test]
fn terminal_attach_renders_scratch_snapshot_scrolls_and_detaches_cleanly() {
    let (mut app, _temp, fake) = fake_agents_app(base_script());
    open_pane_and_wait_ready(&mut app);
    let (view, _screen_tx, _exit_tx) = fake_attach_view(true, None);
    app.agents.terminal_attach.view = Some(view);
    assert!(app.agents.terminal_attach.is_open());
    assert!(app.agents_modal_blocked());

    let rendered = render_text(&app, 120, 36);
    assert!(rendered.contains("term-fake"), "{rendered}");
    assert!(rendered.contains("demo"), "{rendered}");
    assert!(rendered.contains("pty"), "{rendered}");
    assert!(rendered.contains("running"), "{rendered}");
    assert!(rendered.contains("cursor 3,5"), "{rendered}");
    assert!(rendered.contains("80x40"), "{rendered}");
    assert!(rendered.contains("SCREEN_ROW_00_MARKER"), "{rendered}");

    type_text(&mut app, "not-a-prompt");
    press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    assert!(app.agents.threads[0].draft.is_empty());
    assert!(fake.agent().requests_by_method("session/prompt").is_empty());
    let view = app.agents.terminal_attach.view.as_ref().expect("attach stays open");
    assert_eq!(view.terminal_id, "term-fake");
    assert!(!view.text.contains("not-a-prompt"), "keys must not reach the fake screen");

    press(&mut app, KeyCode::End, KeyModifiers::NONE);
    let view = app.agents.terminal_attach.view.as_ref().expect("attach open");
    assert_eq!(view.scroll_row, 39);
    let rendered = render_text(&app, 120, 36);
    assert!(rendered.contains("SCREEN_ROW_39_MARKER"), "{rendered}");

    let area = Rect::new(0, 0, 120, 36);
    app.handle_mouse_event_in_area(
        MouseEvent {
            kind: MouseEventKind::ScrollUp,
            column: 5,
            row: 5,
            modifiers: KeyModifiers::NONE,
        },
        area,
    );
    assert_eq!(app.agents.terminal_attach.view.as_ref().expect("attach open").scroll_row, 38);

    press(&mut app, KeyCode::Esc, KeyModifiers::NONE);
    assert!(!app.agents.terminal_attach.is_open());
    assert!(!app.agents_modal_blocked());
    assert_eq!(app.backend.status_message.as_deref(), Some("terminal attach closed"));
    assert!(app.agents.threads[0].draft.is_empty());
    assert!(!render_text(&app, 120, 36).contains("term-fake"));
    app.shutdown_agents();
}

#[test]
fn terminal_attach_renders_exited_and_unavailable_last_snapshot() {
    let (mut app, _temp, _fake) = fake_agents_app(base_script());
    open_pane_and_wait_ready(&mut app);
    let (view, _screen_tx, _exit_tx) = fake_attach_view(false, Some(7));
    app.agents.terminal_attach.view = Some(view);
    let rendered = render_text(&app, 120, 36);
    assert!(rendered.contains("exited (code 7)"), "{rendered}");

    let view = app.agents.terminal_attach.view.as_mut().expect("attach open");
    view.unavailable = true;
    view.note = Some(String::from("terminal released"));
    let rendered = render_text(&app, 120, 36);
    assert!(rendered.contains("unavailable"), "{rendered}");
    assert!(rendered.contains("terminal released"), "{rendered}");
    assert!(rendered.contains("SCREEN_ROW_00_MARKER"), "{rendered}");
    assert!(rendered.contains("last snapshot"), "{rendered}");

    press(&mut app, KeyCode::Char('q'), KeyModifiers::NONE);
    assert!(!app.agents.terminal_attach.is_open());
    app.shutdown_agents();
}

#[cfg(unix)]
#[test]
fn terminal_attach_refreshes_on_screen_revision_and_never_forwards_input() {
    let (mut app, _temp, fake) = fake_agents_app(base_script());
    open_pane_and_wait_ready(&mut app);
    let _guard = KillGuard(app.agents.terminals.clone());
    let mut request = TerminalOpenRequest::new(SessionId::new("s1"));
    request.command = Some(String::from("/bin/sh"));
    request.args = vec![
        String::from("-c"),
        String::from(
            "printf 'ATTACH_READY\\n'; IFS= read -r line; printf 'ATTACH_ECHO:%s\\n' \"$line\"; sleep 30",
        ),
    ];
    request.name = Some(String::from("attach-live"));
    request.cols = Some(80);
    request.rows = Some(24);
    let id = app.agents.terminals.open_pty(&request, Some("fake"), None).expect("open attach PTY");

    run_agent_slash(&mut app, &format!("/terminal attach {id}"));
    wait_until(&mut app, "attach initial screen", |app| {
        app.agents
            .terminal_attach
            .view
            .as_ref()
            .is_some_and(|view| view.terminal_id == id && view.text.contains("ATTACH_READY"))
    });
    let view = app.agents.terminal_attach.view.as_ref().expect("attach open");
    assert_eq!(view.owner.agent_id, "fake");
    assert_eq!(view.owner.session_id, "s1");
    assert_eq!(view.display_name(), "attach-live");
    assert!(view.running);

    // Keys while attached are consumed by the read-only modal, never written to
    // the PTY and never forwarded as a prompt.
    type_text(&mut app, "FROM_UI");
    press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    app.pump_agents();
    assert!(app.agents.threads[0].draft.is_empty());
    assert!(fake.agent().requests_by_method("session/prompt").is_empty());
    let view = app.agents.terminal_attach.view.as_ref().expect("attach open");
    assert!(view.text.contains("ATTACH_READY"));
    assert!(!view.text.contains("FROM_UI"), "UI keys must not reach the PTY: {:?}", view.text);

    // A direct agent-side write changes the PTY screen revision; the UI pump
    // refreshes once from the watch notification without blocking on the child.
    app.agents
        .terminals
        .input(&TerminalInputRequest {
            session_id: SessionId::new("s1"),
            terminal_id: id.clone(),
            bytes: b"agent-line\n".to_vec(),
        })
        .expect("direct PTY input");
    wait_until(&mut app, "attach screen refreshed", |app| {
        app.agents
            .terminal_attach
            .view
            .as_ref()
            .is_some_and(|view| view.text.contains("ATTACH_ECHO:agent-line"))
    });
    let rendered = render_text(&app, 120, 36);
    assert!(rendered.contains("attach-live"), "{rendered}");
    assert!(rendered.contains("ATTACH_ECHO:agent-line"), "{rendered}");

    press(&mut app, KeyCode::Esc, KeyModifiers::NONE);
    assert!(!app.agents.terminal_attach.is_open());
    assert_eq!(app.backend.status_message.as_deref(), Some("terminal attach closed"));
    assert_eq!(app.agents.terminals.tracked_count(), 1, "detach must not kill the PTY");
    app.shutdown_agents();
    assert_eq!(app.agents.terminals.tracked_count(), 0);
}

#[cfg(unix)]
#[test]
fn terminal_attach_handles_exited_and_released_sessions_gracefully() {
    let (mut app, _temp, _fake) = fake_agents_app(base_script());
    open_pane_and_wait_ready(&mut app);
    let _guard = KillGuard(app.agents.terminals.clone());
    let mut request = TerminalOpenRequest::new(SessionId::new("s1"));
    request.command = Some(String::from("/bin/sh"));
    request.args = vec![String::from("-c"), String::from("printf 'EXIT_READY\\n'; exit 7")];
    request.name = Some(String::from("exit-pty"));
    let id = app.agents.terminals.open_pty(&request, Some("fake"), None).expect("open exiting PTY");

    run_agent_slash(&mut app, &format!("/terminal {id}"));
    wait_until(&mut app, "attach observes exit and output", |app| {
        app.agents.terminal_attach.view.as_ref().is_some_and(|view| {
            view.text.contains("EXIT_READY")
                && !view.running
                && view.exit_status.as_ref().and_then(|status| status.exit_code) == Some(7)
        })
    });
    let rendered = render_text(&app, 120, 36);
    assert!(rendered.contains("exited (code 7)"), "{rendered}");
    assert!(rendered.contains("exit-pty"), "{rendered}");

    app.agents.terminals.force_release(&id);
    app.pump_agents();
    let view = app.agents.terminal_attach.view.as_ref().expect("last snapshot kept");
    assert!(view.unavailable, "released terminal must mark attach unavailable");
    assert!(
        view.note.as_deref().is_some_and(|note| note.contains("released")),
        "unexpected note: {:?}",
        view.note
    );
    assert!(view.text.contains("EXIT_READY"));
    let rendered = render_text(&app, 120, 36);
    assert!(rendered.contains("unavailable"), "{rendered}");
    assert!(rendered.contains("last snapshot"), "{rendered}");
    assert!(
        app.backend
            .status_message
            .as_deref()
            .is_some_and(|message| message.contains("terminal released")),
        "unexpected status: {:?}",
        app.backend.status_message
    );

    press(&mut app, KeyCode::Esc, KeyModifiers::NONE);
    assert!(!app.agents.terminal_attach.is_open());
    assert_eq!(app.agents.terminals.tracked_count(), 0);
    app.shutdown_agents();
}

#[cfg(unix)]
#[test]
fn terminal_command_lists_kinds_and_rejects_foreign_or_non_pty_attach() {
    let (mut app, _temp, _fake) = fake_agents_app(base_script());
    open_pane_and_wait_ready(&mut app);
    let _guard = KillGuard(app.agents.terminals.clone());

    let created = app
        .agents
        .terminals
        .spawn(
            &CreateTerminalRequest::new(SessionId::new("s1"), "sleep")
                .args(vec![String::from("30")]),
            Some("fake"),
        )
        .expect("command terminal spawns");
    let command_id = created.terminal_id.0.to_string();

    let mut pty_request = TerminalOpenRequest::new(SessionId::new("s1"));
    pty_request.command = Some(String::from("/bin/sleep"));
    pty_request.args = vec![String::from("30")];
    pty_request.name = Some(String::from("named-pty"));
    pty_request.cols = Some(90);
    pty_request.rows = Some(28);
    let pty_id =
        app.agents.terminals.open_pty(&pty_request, Some("fake"), None).expect("named PTY opens");

    let mut foreign_request = TerminalOpenRequest::new(SessionId::new("s1"));
    foreign_request.command = Some(String::from("/bin/sleep"));
    foreign_request.args = vec![String::from("30")];
    let foreign_id = app
        .agents
        .terminals
        .open_pty(&foreign_request, Some("other-agent"), None)
        .expect("foreign PTY opens");

    run_agent_slash(&mut app, "/terminal");
    assert_eq!(
        app.backend.status_message.as_deref(),
        Some("usage: /terminal <id>|attach <id>|list|detach")
    );

    run_agent_slash(&mut app, "/terminal list");
    let status = app.backend.status_message.clone().unwrap_or_default();
    assert!(status.contains(&command_id), "{status}");
    assert!(status.contains(&pty_id), "{status}");
    assert!(status.contains("[command]"), "{status}");
    assert!(status.contains("[pty]"), "{status}");
    assert!(status.contains("name:named-pty"), "{status}");
    assert!(status.contains("name:(unnamed)"), "{status}");
    assert!(status.contains("running"), "{status}");
    assert!(status.contains("90x28"), "{status}");
    assert!(status.contains("elapsed:"), "{status}");
    assert!(status.contains("output:"), "{status}");
    assert!(status.contains("cwd:"), "{status}");
    assert!(!status.contains(&foreign_id), "foreign owner must not list: {status}");

    run_agent_slash(&mut app, &format!("/terminal attach {command_id}"));
    assert!(
        app.backend
            .status_message
            .as_deref()
            .is_some_and(|message| message.contains("terminal_kind_mismatch")),
        "non-PTY attach must fail closed: {:?}",
        app.backend.status_message
    );
    assert!(!app.agents.terminal_attach.is_open());

    run_agent_slash(&mut app, &format!("/terminal {foreign_id}"));
    assert!(
        app.backend
            .status_message
            .as_deref()
            .is_some_and(|message| message.contains("terminal_not_owned")),
        "foreign owner attach must fail closed: {:?}",
        app.backend.status_message
    );
    assert!(!app.agents.terminal_attach.is_open());

    run_agent_slash(&mut app, &format!("/terminal attach {pty_id}"));
    let view = app.agents.terminal_attach.view.as_ref().expect("named PTY attached");
    assert_eq!(view.terminal_id, pty_id);
    assert_eq!(
        view.owner,
        TerminalOwner { agent_id: String::from("fake"), session_id: String::from("s1") }
    );
    assert_eq!(view.display_name(), "named-pty");
    assert_eq!((view.cols, view.rows), (90, 28));

    press(&mut app, KeyCode::Esc, KeyModifiers::NONE);
    run_agent_slash(&mut app, "/terminal detach");
    assert_eq!(app.backend.status_message.as_deref(), Some("no terminal attached"));
    assert_eq!(app.agents.terminals.tracked_count(), 3);

    app.shutdown_agents();
    assert_eq!(app.agents.terminals.tracked_count(), 0);
}

#[cfg(unix)]
#[test]
fn terminal_listing_reports_exited_command_status() {
    let (mut app, _temp, _fake) = fake_agents_app(base_script());
    open_pane_and_wait_ready(&mut app);
    let _guard = KillGuard(app.agents.terminals.clone());
    let created = app
        .agents
        .terminals
        .spawn(
            &CreateTerminalRequest::new(SessionId::new("s1"), "/bin/sh")
                .args(vec![String::from("-c"), String::from("exit 4")]),
            Some("fake"),
        )
        .expect("exiting command terminal spawns");
    let id = created.terminal_id.0.to_string();
    let owner = TerminalOwner { agent_id: String::from("fake"), session_id: String::from("s1") };
    wait_until(&mut app, "command terminal exits", |app| {
        app.agents
            .terminals
            .list_owned(&owner, 0)
            .into_iter()
            .any(|summary| summary.terminal_id == id && !summary.running)
    });
    run_agent_slash(&mut app, "/terminals");
    let status = app.backend.status_message.clone().unwrap_or_default();
    assert!(status.contains(&id), "{status}");
    assert!(status.contains("[command]"), "{status}");
    assert!(status.contains("exited (code 4)"), "{status}");
    app.shutdown_agents();
}
