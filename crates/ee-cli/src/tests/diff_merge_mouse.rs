use std::fs;
use std::path::Path;

use crossterm::event::{
    Event, KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use ee_diff::{AlignedRow, ConflictResolution, WhitespaceMode};
use ratatui::layout::Rect;

use crate::app::{App, Mode};
use crate::config::{DiffLayoutSetting, MergeLayoutSetting};
use crate::tests::diff_view::{wait_diff_ready, wait_diff_until};
use crate::tests::helpers::{init_test_git_repo, render_editor_screen, run_ex, run_git};
use crate::ui::diff_view;
use crate::ui::merge_view;

fn press(app: &mut App, code: KeyCode) {
    app.handle_event(Event::Key(KeyEvent::new(code, KeyModifiers::NONE)));
}

fn press_char(app: &mut App, ch: char) {
    press(app, KeyCode::Char(ch));
}

fn mouse(app: &mut App, area: Rect, kind: MouseEventKind, column: u16, row: u16) {
    app.handle_mouse_event_in_area(
        MouseEvent { kind, column, row, modifiers: KeyModifiers::NONE },
        area,
    );
}

fn open_diff_app(path: &Path) -> App {
    let mut app = App::from_path(Some(path.to_path_buf())).expect("app");
    app.backend.pump_until(|state| !state.lines.is_empty()).expect("buffer loaded");
    app.last_editor_height = 24;
    run_ex(&mut app, "diffview");
    wait_diff_ready(&mut app);
    app
}

fn setup_modified_files() -> (tempfile::TempDir, std::path::PathBuf) {
    let temp = tempfile::tempdir().expect("temp repo");
    init_test_git_repo(temp.path());
    let a = temp.path().join("a.txt");
    let b = temp.path().join("b.txt");
    let lines: Vec<String> = (0..24).map(|index| format!("line {index}\n")).collect();
    let original: String = lines.concat();
    fs::write(&a, &original).expect("write a");
    fs::write(&b, &original).expect("write b");
    run_git(temp.path(), &["add", "a.txt", "b.txt"]);
    run_git(temp.path(), &["commit", "-m", "initial"]);
    let mut updated: Vec<String> = (0..24).map(|index| format!("line {index}")).collect();
    updated[11] = String::from("changed a");
    fs::write(&a, format!("{}\n", updated.join("\n"))).expect("modify a");
    updated[11] = String::from("changed b");
    fs::write(&b, format!("{}\n", updated.join("\n"))).expect("modify b");
    (temp, a)
}

#[test]
fn diff_mouse_sidebar_click_wheel_fold_and_border_resize() {
    let (_temp, path) = setup_modified_files();
    let mut app = open_diff_app(&path);
    let area = Rect { x: 0, y: 0, width: 120, height: 26 };
    let editor = crate::ui::editor_area_for(area, &app);
    let (sidebar, body, entries) = {
        let ws = app.tabs.focused_diff_workspace().expect("workspace");
        let areas = diff_view::layout_areas(editor, ws);
        assert!(ws.sidebar.entries.len() >= 2, "expected two sidebar entries");
        (areas.sidebar.expect("sidebar open"), areas.body, ws.sidebar.entries.clone())
    };
    assert!(entries.iter().any(|entry| entry.path == Path::new("a.txt")));
    assert!(entries.iter().any(|entry| entry.path == Path::new("b.txt")));
    // Click the second entry row: header + group row + entries.
    let second_path = entries[1].path.clone();
    let entry_row = sidebar.y + 3;
    mouse(&mut app, area, MouseEventKind::Down(MouseButton::Left), sidebar.x + 3, entry_row);
    wait_diff_until(&mut app, "sidebar click loads second file", |app| {
        app.tabs.focused_diff_workspace().is_some_and(|ws| {
            !ws.loading
                && ws.relative.as_deref() == Some(second_path.as_path())
                && ws.sidebar.selected_entry().map(|entry| entry.path.clone())
                    == Some(second_path.clone())
        })
    });

    // Synced scroll wheel moves the cursor/vscroll without hanging.
    let before_cursor = app.tabs.focused_diff_workspace().expect("workspace").cursor_row;
    mouse(&mut app, area, MouseEventKind::ScrollDown, body.x + body.width / 2, body.y + 3);
    let after = app.tabs.focused_diff_workspace().expect("workspace");
    assert!(after.cursor_row > before_cursor, "wheel should move cursor");
    assert!(after.vscroll <= after.cursor_row);

    // Fold-band click expands a context fold.
    let fold_index = {
        let ws = app.tabs.focused_diff_workspace().expect("workspace");
        ws.diff
            .rows()
            .iter()
            .position(|row| matches!(row, AlignedRow::ContextFold { .. }))
            .expect("fixture should produce a context fold")
    };
    {
        let ws = app.tabs.focused_diff_workspace_mut().expect("workspace");
        ws.vscroll = 0;
        ws.cursor_row = 0;
    }
    let rows_before = app.tabs.focused_diff_workspace().expect("workspace").diff.rows().len();
    mouse(
        &mut app,
        area,
        MouseEventKind::Down(MouseButton::Left),
        body.x + 5,
        body.y + 1 + fold_index as u16,
    );
    let rows_after = app.tabs.focused_diff_workspace().expect("workspace").diff.rows().len();
    assert!(rows_after > rows_before, "clicking fold band should expand fold");

    // Dragging the sidebar border resizes the sidebar.
    mouse(
        &mut app,
        area,
        MouseEventKind::Down(MouseButton::Left),
        sidebar.right().saturating_sub(1),
        sidebar.y + 2,
    );
    mouse(&mut app, area, MouseEventKind::Drag(MouseButton::Left), sidebar.x + 18, sidebar.y + 2);
    mouse(&mut app, area, MouseEventKind::Up(MouseButton::Left), sidebar.x + 18, sidebar.y + 2);
    let width = app.tabs.focused_diff_workspace().expect("workspace").sidebar_width;
    assert_eq!(width, 18);
}

#[test]
fn diff_breakpoints_and_config_apply() {
    let (_temp, path) = setup_modified_files();
    let app = open_diff_app(&path);
    // Breakpoints: sidebar hidden below 76 cols, unified below 110 cols.
    let narrow = render_editor_screen(&app, 75, 14);
    assert!(!narrow.contains("CHANGES"), "sidebar should hide under 76 cols:\n{narrow}");
    assert!(narrow.contains("UNIFIED"), "narrow width should use unified:\n{narrow}");
    let mid = render_editor_screen(&app, 76, 14);
    assert!(mid.contains("CHANGES"), "sidebar should show at 76 cols:\n{mid}");
    let wide = render_editor_screen(&app, 110, 14);
    assert!(wide.contains("WORKTREE"), "110 cols should use side-by-side:\n{wide}");

    // Config overrides: unified layout, closed sidebar, inline diff off, whitespace.
    let temp = tempfile::tempdir().expect("temp repo");
    init_test_git_repo(temp.path());
    let file = temp.path().join("cfg.txt");
    fs::write(&file, "let value = 1;\n").expect("write");
    run_git(temp.path(), &["add", "cfg.txt"]);
    run_git(temp.path(), &["commit", "-m", "initial"]);
    fs::write(&file, "let   value = 1;\n").expect("modify");
    let mut configured = App::from_path(Some(file)).expect("app");
    configured.backend.pump_until(|state| !state.lines.is_empty()).expect("loaded");
    configured.config.diff.layout = DiffLayoutSetting::Unified;
    configured.config.diff.sidebar_open = false;
    configured.config.diff.inline_diff = false;
    configured.config.diff.whitespace = WhitespaceMode::IgnoreChanges;
    run_ex(&mut configured, "diffview");
    wait_diff_ready(&mut configured);
    {
        let ws = configured.tabs.focused_diff_workspace().expect("workspace");
        assert!(!ws.sidebar.open);
        assert!(!ws.side_by_side);
        assert!(!ws.show_inline);
        assert_eq!(ws.options.whitespace, WhitespaceMode::IgnoreChanges);
        assert!(ws.diff.hunks().is_empty(), "ignore_changes should hide whitespace-only hunk");
    }
    let unified = render_editor_screen(&configured, 130, 14);
    assert!(unified.contains("UNIFIED"), "{unified}");

    // max_file_bytes config produces a summary card instead of an alignment.
    let mut limited = App::from_path(Some(temp.path().join("cfg.txt"))).expect("app");
    limited.backend.pump_until(|state| !state.lines.is_empty()).expect("loaded");
    limited.config.diff.max_file_bytes = 4;
    run_ex(&mut limited, "diffview");
    wait_diff_ready(&mut limited);
    let ws = limited.tabs.focused_diff_workspace().expect("workspace");
    assert!(ws.summary.as_deref().unwrap_or("").contains("4 bytes"), "summary: {:?}", ws.summary);
    assert!(ws.diff.rows().is_empty());
}

fn setup_conflict() -> (tempfile::TempDir, std::path::PathBuf) {
    let temp = tempfile::tempdir().expect("temp repo");
    init_test_git_repo(temp.path());
    let root = temp.path();
    run_git(root, &["checkout", "-b", "main"]);
    fs::write(root.join("sample.txt"), "top\nbase\nbottom\n").expect("base");
    run_git(root, &["add", "sample.txt"]);
    run_git(root, &["commit", "-m", "base"]);
    run_git(root, &["checkout", "-b", "feature"]);
    fs::write(root.join("sample.txt"), "top\ntheirs\nbottom\n").expect("theirs");
    run_git(root, &["commit", "-am", "theirs"]);
    run_git(root, &["checkout", "main"]);
    fs::write(root.join("sample.txt"), "top\nours\nbottom\n").expect("ours");
    run_git(root, &["commit", "-am", "ours"]);
    let output = std::process::Command::new("git")
        .args(["merge", "feature"])
        .current_dir(root)
        .output()
        .expect("git merge");
    assert!(!output.status.success());
    let path = root.join("sample.txt");
    (temp, path)
}

fn open_merge_app(path: &Path) -> App {
    let mut app = App::from_path(Some(path.to_path_buf())).expect("app");
    app.backend.pump_until(|state| !state.lines.is_empty()).expect("buffer loaded");
    app.last_editor_height = 24;
    run_ex(&mut app, "Gmerge");
    assert_eq!(app.mode, Mode::Merge);
    let _ = app.backend.sync_pending_events();
    let _ = app.backend.sync_pending_events_for_whole_document();
    app.pump_merge_workspace();
    app
}

fn result_lines(app: &App) -> Vec<String> {
    let id = app.tabs.focused_merge_workspace().expect("workspace").result_buffer_id;
    app.backend.all_bufs().iter().find(|buf| buf.id == id).expect("result").lines.clone()
}

#[test]
fn merge_mouse_chips_wheel_drawer_and_resize() {
    let (_temp, path) = setup_conflict();
    let mut app = open_merge_app(&path);
    let area = Rect { x: 0, y: 0, width: 120, height: 26 };
    let editor = crate::ui::editor_area_for(area, &app);
    let content = {
        let ws = app.tabs.focused_merge_workspace().expect("workspace");
        merge_view::drawer_and_content(editor, ws).1
    };
    // Scroll wheel moves the merge cursor.
    let before = app.tabs.focused_merge_workspace().expect("ws").cursor_row;
    mouse(&mut app, area, MouseEventKind::ScrollDown, content.x + 4, content.y + 4);
    let after = app.tabs.focused_merge_workspace().expect("ws").cursor_row;
    assert!(after > before, "wheel should move merge cursor ({before} -> {after})");

    // Header conflict chip click resolves the selected conflict.
    let _ = app.backend.sync_pending_events();
    let _ = app.backend.sync_pending_events_for_whole_document();
    app.pump_merge_workspace();
    let chip = {
        let ws = app.tabs.focused_merge_workspace().expect("ws");
        merge_view::header_chip_rects(content, ws)
            .into_iter()
            .find(|(resolution, _)| *resolution == ConflictResolution::Theirs)
            .map(|(_, rect)| rect)
            .expect("theirs chip")
    };
    mouse(&mut app, area, MouseEventKind::Down(MouseButton::Left), chip.x + 1, chip.y);
    let _ = app.backend.sync_pending_events();
    let _ = app.backend.sync_pending_events_for_whole_document();
    app.pump_merge_workspace();
    assert!(result_lines(&app).iter().any(|line| line == "theirs"));
    assert!(!result_lines(&app).iter().any(|line| line.starts_with("<<<<<<<")));

    // Drawer open + border drag resize.
    press_char(&mut app, 'F');
    let drawer = {
        let ws = app.tabs.focused_merge_workspace().expect("ws");
        merge_view::drawer_and_content(editor, ws).0.expect("drawer open")
    };
    mouse(
        &mut app,
        area,
        MouseEventKind::Down(MouseButton::Left),
        drawer.right().saturating_sub(1),
        drawer.y + 2,
    );
    mouse(&mut app, area, MouseEventKind::Drag(MouseButton::Left), drawer.x + 40, drawer.y + 2);
    mouse(&mut app, area, MouseEventKind::Up(MouseButton::Left), drawer.x + 40, drawer.y + 2);
    assert_eq!(app.tabs.focused_merge_workspace().expect("ws").drawer_width, 40);

    // Narrow terminal breakpoints hide the drawer and inline layout renders.
    let ws = app.tabs.focused_merge_workspace().expect("ws");
    let narrow = Rect { x: 0, y: 0, width: 77, height: 20 };
    assert!(merge_view::drawer_and_content(narrow, ws).0.is_none(), "drawer hides below 78 cols");
    let ok_width = Rect { x: 0, y: 0, width: 78, height: 20 };
    assert!(merge_view::drawer_and_content(ok_width, ws).0.is_some());
}

#[test]
fn merge_config_layout_auto_advance_and_marker_guard() {
    let (_temp, path) = setup_conflict();
    let mut app = open_merge_app(&path);
    assert_eq!(
        app.tabs.focused_merge_workspace().expect("ws").layout,
        merge_view::MergeLayout::ThreePlusOne
    );

    // Applying configured startup layout from a fresh workspace.
    let mut configured = App::from_path(Some(path.clone())).expect("app");
    configured.backend.pump_until(|state| !state.lines.is_empty()).expect("loaded");
    configured.config.merge.layout = MergeLayoutSetting::Inline;
    configured.config.merge.show_base = false;
    configured.config.merge.guard_conflict_markers = false;
    configured.last_editor_height = 24;
    run_ex(&mut configured, "Gmerge");
    let _ = configured.backend.sync_pending_events();
    let _ = configured.backend.sync_pending_events_for_whole_document();
    configured.pump_merge_workspace();
    {
        let ws = configured.tabs.focused_merge_workspace().expect("ws");
        assert_eq!(ws.layout, merge_view::MergeLayout::Inline);
        assert!(!ws.show_base);
    }
    // Stray marker allowed when guard_conflict_markers = false.
    press_char(&mut configured, '1');
    let _ = configured.backend.sync_pending_events();
    let _ = configured.backend.sync_pending_events_for_whole_document();
    configured.pump_merge_workspace();
    configured
        .backend
        .replace_line_span(0, 0, &[String::from("<<<<<<< stray marker")])
        .expect("insert stray marker");
    run_ex(&mut configured, "w");
    assert!(
        !configured.backend.status_message.as_deref().unwrap_or("").contains("marker"),
        "guard disabled should allow save with stray marker: {:?}",
        configured.backend.status_message
    );
    assert!(app.tabs.focused_merge_workspace().is_some());
    // Original app untouched: resolve and verify mode stays Merge.
    press_char(&mut app, '1');
    assert_eq!(app.mode, Mode::Merge);
}

#[test]
fn merge_auto_advance_moves_to_next_unresolved_conflict() {
    // Build a two-conflict repo.
    let temp = tempfile::tempdir().expect("temp repo");
    init_test_git_repo(temp.path());
    let root = temp.path();
    run_git(root, &["checkout", "-b", "main"]);
    fs::write(root.join("sample.txt"), "top\nbase1\nm1\nm2\nm3\nm4\nm5\nbase2\nbottom\n")
        .expect("base");
    run_git(root, &["add", "sample.txt"]);
    run_git(root, &["commit", "-m", "base"]);
    run_git(root, &["checkout", "-b", "feature"]);
    fs::write(root.join("sample.txt"), "top\ntheirs1\nm1\nm2\nm3\nm4\nm5\ntheirs2\nbottom\n")
        .expect("theirs");
    run_git(root, &["commit", "-am", "theirs"]);
    run_git(root, &["checkout", "main"]);
    fs::write(root.join("sample.txt"), "top\nours1\nm1\nm2\nm3\nm4\nm5\nours2\nbottom\n")
        .expect("ours");
    run_git(root, &["commit", "-am", "ours"]);
    let output = std::process::Command::new("git")
        .args(["merge", "feature"])
        .current_dir(root)
        .output()
        .expect("git merge");
    assert!(!output.status.success());
    let path = root.join("sample.txt");
    let mut app = App::from_path(Some(path)).expect("app");
    app.backend.pump_until(|state| !state.lines.is_empty()).expect("loaded");
    app.config.merge.auto_advance_conflict = true;
    app.last_editor_height = 24;
    run_ex(&mut app, "Gmerge");
    let _ = app.backend.sync_pending_events();
    let _ = app.backend.sync_pending_events_for_whole_document();
    app.pump_merge_workspace();
    let before_second =
        app.tabs.focused_merge_workspace().expect("ws").session.conflicts[1].result_range.start;
    press_char(&mut app, '1');
    let _ = app.backend.sync_pending_events();
    let _ = app.backend.sync_pending_events_for_whole_document();
    app.pump_merge_workspace();
    let ws = app.tabs.focused_merge_workspace().expect("ws");
    let second_start = ws.session.conflicts[1].result_range.start;
    assert!(second_start < before_second, "anchor should shift after resolving first conflict");
    assert_eq!(ws.cursor_row, second_start);
    assert_eq!(ws.selected_conflict, Some(1));
}
