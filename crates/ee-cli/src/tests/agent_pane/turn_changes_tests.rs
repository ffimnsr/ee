//! `/changes` dialog, read-only diff overlay, and hover stats integration tests.

use super::*;
use crossterm::event::{MouseEvent, MouseEventKind};

fn summary_response() -> Value {
    json!({
        "sessionId": "s1",
        "turn": 7,
        "files": [
            {
                "path": "src/a.rs",
                "change": "modified",
                "additions": 3,
                "deletions": 1,
                "binary": false,
                "truncated": false
            },
            {
                "path": "src/b.rs",
                "change": "added",
                "additions": 5,
                "deletions": 0,
                "binary": false
            }
        ],
        "truncated": false
    })
}

fn patch_response() -> Value {
    json!({
        "sessionId": "s1",
        "turn": 7,
        "files": [{
            "path": "src/b.rs",
            "change": "added",
            "additions": 5,
            "deletions": 0,
            "patch": "@@ -0,0 +1,2 @@\n+one\n+two\n",
            "patchTruncated": false
        }],
        "truncated": false
    })
}

fn advertise_turn_diff(app: &mut App) {
    app.agents.threads[0]
        .available_commands
        .push(ee_agent_protocol::AvailableCommand::new("turn-diff", "per-turn diff"));
}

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

#[test]
fn changes_command_opens_scrollable_dialog_and_selected_file_diff_overlay() {
    let script = base_script()
        .wait_for("session/turn_diff")
        .respond(summary_response())
        .wait_for("session/turn_diff")
        .respond(patch_response());
    let (mut app, _temp, fake) = fake_agents_app(script);
    open_pane_and_wait_ready(&mut app);
    advertise_turn_diff(&mut app);

    type_text(&mut app, "/changes");
    press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    wait_until(&mut app, "changes dialog opens", |app| app.agents.turn_changes.dialog.is_some());
    let dialog = app.agents.turn_changes.dialog.as_ref().expect("dialog");
    assert_eq!(dialog.cache.turn, 7);
    assert_eq!(dialog.cache.file_count, 2);
    assert_eq!(dialog.cache.response.files[0].path, "src/a.rs");
    assert_eq!(dialog.cache.response.files[1].path, "src/b.rs");
    assert!(fake.agent().requests_by_method("session/prompt").is_empty());

    let first_request = &fake.agent().requests_by_method("session/turn_diff")[0];
    assert_eq!(first_request["params"]["includePatches"], false);
    assert!(first_request["params"].get("path").is_none());

    let rendered = render_text(&app, 120, 24);
    assert!(rendered.contains("src/a.rs"), "{rendered}");
    assert!(rendered.contains("src/b.rs"), "{rendered}");
    assert!(rendered.contains("+3 -1"), "{rendered}");
    assert!(rendered.contains("+5 -0"), "{rendered}");

    press(&mut app, KeyCode::Down, KeyModifiers::NONE);
    assert_eq!(app.agents.turn_changes.dialog.as_ref().expect("dialog").selected, 1);
    press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    wait_until(&mut app, "diff overlay opens", |app| app.agents.turn_changes.diff.is_some());
    let overlay = app.agents.turn_changes.diff.as_ref().expect("overlay");
    assert_eq!(overlay.path, "src/b.rs");
    assert_eq!(overlay.change, ee_agent_protocol::SessionTurnDiffChange::Added);
    assert!(overlay.lines.iter().any(|line| line.text == "+one"));
    assert!(
        overlay
            .lines
            .iter()
            .any(|line| { line.kind == crate::app::agent_pane::TurnDiffLineKind::Add })
    );

    let requests = fake.agent().requests_by_method("session/turn_diff");
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[1]["params"]["includePatches"], true);
    assert_eq!(requests[1]["params"]["turn"], 7);
    assert_eq!(requests[1]["params"]["path"], "src/b.rs");

    let backend = TestBackend::new(120, 24);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|frame| ui(frame, &app)).unwrap();
    let buffer = terminal.backend().buffer();
    let mut rendered = String::new();
    for y in 0..24 {
        for x in 0..120 {
            rendered.push_str(buffer.cell((x, y)).unwrap().symbol());
        }
        rendered.push('\n');
    }
    assert!(rendered.contains("+one"), "{rendered}");
    let mut found_add_color = false;
    for y in 0..24 {
        let row: String = (0..120).map(|x| buffer.cell((x, y)).unwrap().symbol()).collect();
        if let Some(byte_col) = row.find("+one") {
            use unicode_width::UnicodeWidthStr;
            let col = UnicodeWidthStr::width(&row[..byte_col]);
            found_add_color = true;
            assert_eq!(buffer.cell((col as u16, y)).unwrap().fg, crate::theme::ui::FG_SUCCESS);
        }
    }
    assert!(found_add_color, "added line rendered with success color");

    press(&mut app, KeyCode::Esc, KeyModifiers::NONE);
    assert!(app.agents.turn_changes.diff.is_none());
    assert!(app.agents.turn_changes.dialog.is_some());
    press(&mut app, KeyCode::Esc, KeyModifiers::NONE);
    assert!(app.agents.turn_changes.dialog.is_none());
}

#[test]
fn changes_command_reports_running_turn_without_querying() {
    let (mut app, _temp, fake) = fake_agents_app(base_script());
    open_pane_and_wait_ready(&mut app);
    advertise_turn_diff(&mut app);
    app.agents.threads[0].state = ThreadUiState::Running;

    type_text(&mut app, "/changes");
    press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    assert!(
        app.backend
            .status_message
            .as_deref()
            .is_some_and(|message| message.contains("turn in progress")),
        "{:?}",
        app.backend.status_message
    );
    assert!(app.agents.turn_changes.dialog.is_none());
    assert!(fake.agent().requests_by_method("session/turn_diff").is_empty());
}

#[test]
fn completed_turn_caches_stats_and_prompt_bar_hover_shows_them() {
    let script = base_script()
        .wait_for("session/prompt")
        .respond(json!({ "stopReason": "end_turn" }))
        .wait_for("session/turn_diff")
        .respond(summary_response());
    let (mut app, _temp, _fake) = fake_agents_app(script);
    open_pane_and_wait_ready(&mut app);
    advertise_turn_diff(&mut app);

    type_text(&mut app, "hello");
    press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    wait_until(&mut app, "turn change stats cached", |app| {
        app.agents.turn_changes.cached("s1").is_some()
    });
    let cache = app.agents.turn_changes.cached("s1").expect("cached stats");
    assert_eq!(cache.turn, 7);
    assert_eq!(cache.hover_label(), "2 files +8 -1");

    let area = ratatui::layout::Rect::new(0, 0, 120, 24);
    let pane = crate::ui::agents_pane_rect_for(area, &app).expect("agents pane");
    let rows = crate::ui::agents_pane::agents_pane_rows(&app, pane);
    let composer = rows[2];
    app.handle_mouse_event_in_area(
        MouseEvent {
            kind: MouseEventKind::Moved,
            column: composer.x.saturating_add(1),
            row: composer.y,
            modifiers: KeyModifiers::NONE,
        },
        area,
    );
    assert!(app.agents.status_bar_hovered, "prompt bar hover activates status overlay");

    let rendered = render_text(&app, 120, 24);
    assert!(rendered.contains("changes:2 files +8 -1"), "{rendered}");
}

#[test]
fn changes_command_reports_unsupported_external_agents() {
    let (mut app, _temp, fake) = fake_agents_app(base_script());
    open_pane_and_wait_ready(&mut app);

    type_text(&mut app, "/changes");
    press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    assert!(
        app.backend.status_message.as_deref().is_some_and(
            |message| message.contains("does not support per-turn workspace snapshots")
        ),
        "{:?}",
        app.backend.status_message
    );
    assert!(app.agents.turn_changes.dialog.is_none());
    assert!(fake.agent().requests_by_method("session/turn_diff").is_empty());
}

#[test]
fn changes_dialog_scrolls_long_file_lists_with_selection() {
    let files: Vec<Value> = (0..40)
        .map(|index| {
            json!({
                "path": format!("src/file-{index:02}.rs"),
                "change": "modified",
                "additions": 1,
                "deletions": 1
            })
        })
        .collect();
    let script = base_script().wait_for("session/turn_diff").respond(json!({
        "sessionId": "s1",
        "turn": 12,
        "files": files,
        "truncated": false
    }));
    let (mut app, _temp, _fake) = fake_agents_app(script);
    open_pane_and_wait_ready(&mut app);
    advertise_turn_diff(&mut app);

    type_text(&mut app, "/changes");
    press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    wait_until(&mut app, "long changes dialog opens", |app| {
        app.agents.turn_changes.dialog.as_ref().is_some_and(|dialog| dialog.cache.file_count == 40)
    });
    let rendered = render_text(&app, 120, 24);
    assert!(rendered.contains("src/file-00.rs"), "{rendered}");

    press(&mut app, KeyCode::End, KeyModifiers::NONE);
    let dialog = app.agents.turn_changes.dialog.as_ref().expect("dialog");
    assert_eq!(dialog.selected, 39);
    let rendered = render_text(&app, 120, 24);
    assert!(rendered.contains("src/file-39.rs"), "{rendered}");
    assert!(!rendered.contains("src/file-00.rs"), "{rendered}");

    press(&mut app, KeyCode::Home, KeyModifiers::NONE);
    assert_eq!(app.agents.turn_changes.dialog.as_ref().expect("dialog").selected, 0);
}

fn full_diff_patch(path: &str, patch: &str) -> Value {
    json!({
        "sessionId": "s1",
        "turn": 7,
        "files": [{
            "path": path,
            "change": "modified",
            "additions": 1,
            "deletions": 1,
            "patch": patch,
            "patchTruncated": false
        }],
        "truncated": false
    })
}

fn diff_buffer_lines(app: &App, id: crate::buffer::BufferId) -> Vec<String> {
    app.backend
        .all_bufs()
        .iter()
        .find(|buf| buf.id == id)
        .map(|buf| buf.lines.clone())
        .expect("diff side buffer should exist")
}

#[test]
fn changes_dialog_d_opens_full_diff_workspace() {
    let patch = "@@ -1,2 +1,2 @@\n-old value\n+new value\n keep\n";
    let script = base_script()
        .wait_for("session/turn_diff")
        .respond(summary_response())
        .wait_for("session/turn_diff")
        .respond(full_diff_patch("src/a.rs", patch));
    let (mut app, _temp, fake) = fake_agents_app(script);
    open_pane_and_wait_ready(&mut app);
    advertise_turn_diff(&mut app);

    type_text(&mut app, "/changes");
    press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    wait_until(&mut app, "changes dialog opens", |app| app.agents.turn_changes.dialog.is_some());
    press(&mut app, KeyCode::Char('D'), KeyModifiers::NONE);
    wait_until(&mut app, "full diff tab opens", |app| {
        app.tabs.focused_kind() == crate::window::TabKind::Diff
    });
    crate::tests::diff_view::wait_diff_ready(&mut app);

    assert_eq!(app.mode, Mode::Diff);
    assert!(app.agents.turn_changes.dialog.is_none());
    assert!(app.agents.turn_changes.diff.is_none());
    let ws = app.tabs.focused_diff_workspace().expect("diff workspace");
    match &ws.target {
        crate::diff_target::DiffTarget::TextPair {
            title,
            left,
            right,
            left_label,
            right_label,
            note,
        } => {
            assert_eq!(title, "a.rs");
            assert_eq!(left_label, "BEFORE");
            assert_eq!(right_label, "AFTER");
            assert_eq!(left, "old value\nkeep");
            assert_eq!(right, "new value\nkeep");
            assert!(note.is_none());
        }
        other => panic!("expected TextPair target, got {other:?}"),
    }
    let left_id = ws.left_buffer_id;
    let right_id = ws.right_buffer_id;
    assert_eq!(diff_buffer_lines(&app, left_id), vec!["old value", "keep"]);
    assert_eq!(diff_buffer_lines(&app, right_id), vec!["new value", "keep"]);
    assert!(!ws.diff.hunks().is_empty(), "expected a changed hunk");

    let requests = fake.agent().requests_by_method("session/turn_diff");
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[1]["params"]["includePatches"], true);
    assert_eq!(requests[1]["params"]["turn"], 7);
    assert_eq!(requests[1]["params"]["path"], "src/a.rs");
    let rendered = render_text(&app, 130, 24);
    assert!(rendered.contains("old value"), "{rendered}");
    assert!(rendered.contains("new value"), "{rendered}");
}

#[test]
fn changes_overlay_d_opens_full_diff_workspace() {
    let patch = "@@ -1 +1 @@\n-before line\n+after line\n";
    let script = base_script()
        .wait_for("session/turn_diff")
        .respond(summary_response())
        .wait_for("session/turn_diff")
        .respond(full_diff_patch("src/a.rs", patch))
        .wait_for("session/turn_diff")
        .respond(full_diff_patch("src/a.rs", patch));
    let (mut app, _temp, fake) = fake_agents_app(script);
    open_pane_and_wait_ready(&mut app);
    advertise_turn_diff(&mut app);

    type_text(&mut app, "/changes");
    press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    wait_until(&mut app, "changes dialog opens", |app| app.agents.turn_changes.dialog.is_some());
    press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    wait_until(&mut app, "diff overlay opens", |app| app.agents.turn_changes.diff.is_some());
    press(&mut app, KeyCode::Char('D'), KeyModifiers::NONE);
    wait_until(&mut app, "full diff tab opens", |app| {
        app.tabs.focused_kind() == crate::window::TabKind::Diff
    });
    crate::tests::diff_view::wait_diff_ready(&mut app);

    assert_eq!(app.mode, Mode::Diff);
    assert!(app.agents.turn_changes.dialog.is_none());
    assert!(app.agents.turn_changes.diff.is_none());
    let ws = app.tabs.focused_diff_workspace().expect("diff workspace");
    match &ws.target {
        crate::diff_target::DiffTarget::TextPair { left, right, .. } => {
            assert_eq!(left, "before line");
            assert_eq!(right, "after line");
        }
        other => panic!("expected TextPair target, got {other:?}"),
    }
    assert_eq!(fake.agent().requests_by_method("session/turn_diff").len(), 3);
}

#[test]
fn changes_full_diff_withholds_protected_paths_and_redacts_secrets() {
    let secret_patch = "@@ -1 +1 @@\n-old supersecret value\n+new supersecret value\n";
    let script = base_script()
        .wait_for("session/turn_diff")
        .respond(json!({
            "sessionId": "s1",
            "turn": 7,
            "files": [{
                "path": ".env",
                "change": "modified",
                "additions": 1,
                "deletions": 1,
                "patch": "@@ -1 +1 @@\n-SECRET=topsecret\n+SECRET=topsecret2\n",
                "patchTruncated": false
            }],
            "truncated": false
        }))
        .wait_for("session/turn_diff")
        .respond(full_diff_patch(".env", "@@ -1 +1 @@\n-SECRET=topsecret\n+SECRET=topsecret2\n"));
    let (mut app, _temp, _fake) = fake_agents_app(script);
    open_pane_and_wait_ready(&mut app);
    advertise_turn_diff(&mut app);

    type_text(&mut app, "/changes");
    press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    wait_until(&mut app, "changes dialog opens", |app| app.agents.turn_changes.dialog.is_some());
    press(&mut app, KeyCode::Char('D'), KeyModifiers::NONE);
    wait_until(&mut app, "protected path diff opens", |app| {
        app.tabs.focused_kind() == crate::window::TabKind::Diff
    });
    crate::tests::diff_view::wait_diff_ready(&mut app);
    let ws = app.tabs.focused_diff_workspace().expect("diff workspace");
    match &ws.target {
        crate::diff_target::DiffTarget::TextPair { left, right, note, .. } => {
            assert!(left.is_empty(), "protected path content must be withheld: {left}");
            assert!(right.is_empty(), "protected path content must be withheld: {right}");
            assert!(note.as_deref().is_some_and(|note| note.contains("protected path")));
        }
        other => panic!("expected TextPair target, got {other:?}"),
    }
    assert!(ws.notes.iter().any(|note| note.contains("protected path")));
    let rendered = render_text(&app, 130, 24);
    assert!(rendered.contains("protected path"), "{rendered}");
    assert!(!rendered.contains("topsecret"), "{rendered}");

    // Same handoff with an explicit secret value redacts both sides.
    let script = base_script()
        .wait_for("session/turn_diff")
        .respond(summary_response())
        .wait_for("session/turn_diff")
        .respond(full_diff_patch("src/a.rs", secret_patch));
    let (mut app, _temp, _fake) = fake_agents_app(script);
    app.agents.resolved_secret_values.push(String::from("supersecret"));
    open_pane_and_wait_ready(&mut app);
    advertise_turn_diff(&mut app);
    type_text(&mut app, "/changes");
    press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    wait_until(&mut app, "changes dialog opens", |app| app.agents.turn_changes.dialog.is_some());
    press(&mut app, KeyCode::Char('D'), KeyModifiers::NONE);
    wait_until(&mut app, "redacted diff opens", |app| {
        app.tabs.focused_kind() == crate::window::TabKind::Diff
    });
    crate::tests::diff_view::wait_diff_ready(&mut app);
    let ws = app.tabs.focused_diff_workspace().expect("diff workspace");
    match &ws.target {
        crate::diff_target::DiffTarget::TextPair { left, right, .. } => {
            assert_eq!(left, "old *** value");
            assert_eq!(right, "new *** value");
            assert!(!left.contains("supersecret"));
            assert!(!right.contains("supersecret"));
        }
        other => panic!("expected TextPair target, got {other:?}"),
    }
    let rendered = render_text(&app, 130, 24);
    assert!(rendered.contains("***"), "{rendered}");
    assert!(!rendered.contains("supersecret"), "{rendered}");
}

#[test]
fn changes_full_diff_skips_binary_files() {
    let script = base_script()
        .wait_for("session/turn_diff")
        .respond(json!({
            "sessionId": "s1",
            "turn": 7,
            "files": [{
                "path": "src/image.png",
                "change": "modified",
                "additions": 0,
                "deletions": 0,
                "binary": true
            }],
            "truncated": false
        }))
        .wait_for("session/turn_diff")
        .respond(json!({
            "sessionId": "s1",
            "turn": 7,
            "files": [{
                "path": "src/image.png",
                "change": "modified",
                "additions": 0,
                "deletions": 0,
                "binary": true
            }],
            "truncated": false
        }));
    let (mut app, _temp, _fake) = fake_agents_app(script);
    open_pane_and_wait_ready(&mut app);
    advertise_turn_diff(&mut app);

    type_text(&mut app, "/changes");
    press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    wait_until(&mut app, "changes dialog opens", |app| app.agents.turn_changes.dialog.is_some());
    press(&mut app, KeyCode::Char('D'), KeyModifiers::NONE);
    wait_until(&mut app, "binary diff status reported", |app| {
        app.backend.status_message.as_deref().is_some_and(|message| message.contains("is binary"))
    });
    assert_ne!(app.tabs.focused_kind(), crate::window::TabKind::Diff);
    assert!(
        app.backend
            .status_message
            .as_deref()
            .is_some_and(|message| message.contains("src/image.png")),
        "{:?}",
        app.backend.status_message
    );
}
