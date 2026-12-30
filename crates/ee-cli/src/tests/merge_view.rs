use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};

use crate::app::{App, Mode};
use crate::tests::helpers::{init_test_git_repo, render_editor_screen, run_ex, run_git};
use crate::window::TabKind;

fn press(app: &mut App, code: KeyCode) {
    app.handle_event(Event::Key(KeyEvent::new(code, KeyModifiers::NONE)));
}

fn press_char(app: &mut App, ch: char) {
    press(app, KeyCode::Char(ch));
}

fn press_ctrl(app: &mut App, ch: char) {
    app.handle_event(Event::Key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::CONTROL)));
}

fn run_git_expect_conflict(root: &Path, args: &[&str]) {
    let output = Command::new("git").args(args).current_dir(root).output().expect("git");
    assert!(
        !output.status.success(),
        "expected conflict for {args:?}: {}",
        String::from_utf8_lossy(&output.stdout)
    );
}

fn flush_merge(app: &mut App) {
    let _ = app.backend.sync_pending_events();
    let _ = app.backend.sync_pending_events_for_whole_document();
    app.pump_merge_workspace();
}

fn result_lines(app: &App) -> Vec<String> {
    let id = app.tabs.focused_merge_workspace().expect("merge workspace").result_buffer_id;
    app.backend.all_bufs().iter().find(|buf| buf.id == id).expect("result buffer").lines.clone()
}

fn open_merge_app(path: &Path) -> App {
    let mut app = App::from_path(Some(path.to_path_buf())).expect("app");
    app.backend.pump_until(|state| state.is_fully_cached()).expect("buffer loaded");
    app.last_editor_height = 24;
    run_ex(&mut app, "Gmerge");
    assert_eq!(app.tabs.focused_kind(), TabKind::Merge);
    assert_eq!(app.mode, Mode::Merge);
    flush_merge(&mut app);
    app
}

/// Two conflict blocks in `sample.txt` (ours vs feature).
fn setup_standard_conflict() -> (tempfile::TempDir, PathBuf) {
    let temp = tempfile::tempdir().expect("temp repo");
    init_test_git_repo(temp.path());
    let root = temp.path();
    run_git(root, &["checkout", "-b", "main"]);
    fs::write(root.join("sample.txt"), "top\nbase1\nm1\nm2\nm3\nm4\nm5\nbase2\nbottom\n")
        .expect("write base");
    run_git(root, &["add", "sample.txt"]);
    run_git(root, &["commit", "-m", "base"]);
    run_git(root, &["checkout", "-b", "feature"]);
    fs::write(root.join("sample.txt"), "top\ntheirs1\nm1\nm2\nm3\nm4\nm5\ntheirs2\nbottom\n")
        .expect("write theirs");
    run_git(root, &["commit", "-am", "theirs"]);
    run_git(root, &["checkout", "main"]);
    fs::write(root.join("sample.txt"), "top\nours1\nm1\nm2\nm3\nm4\nm5\nours2\nbottom\n")
        .expect("write ours");
    run_git(root, &["commit", "-am", "ours"]);
    run_git_expect_conflict(root, &["merge", "feature"]);
    let path = root.join("sample.txt");
    (temp, path)
}

/// One conflict block in `sample.txt`.
fn setup_single_conflict() -> (tempfile::TempDir, PathBuf) {
    let temp = tempfile::tempdir().expect("temp repo");
    init_test_git_repo(temp.path());
    let root = temp.path();
    run_git(root, &["checkout", "-b", "main"]);
    fs::write(root.join("sample.txt"), "top\nbase\nbottom\n").expect("write base");
    run_git(root, &["add", "sample.txt"]);
    run_git(root, &["commit", "-m", "base"]);
    run_git(root, &["checkout", "-b", "feature"]);
    fs::write(root.join("sample.txt"), "top\ntheirs\nbottom\n").expect("write theirs");
    run_git(root, &["commit", "-am", "theirs"]);
    run_git(root, &["checkout", "main"]);
    fs::write(root.join("sample.txt"), "top\nours\nbottom\n").expect("write ours");
    run_git(root, &["commit", "-am", "ours"]);
    run_git_expect_conflict(root, &["merge", "feature"]);
    let path = root.join("sample.txt");
    (temp, path)
}

#[test]
fn merge_resolves_conflicts_with_hotkeys_and_undo() {
    let (_temp, path) = setup_standard_conflict();
    let mut app = open_merge_app(&path);
    {
        let ws = app.tabs.focused_merge_workspace().expect("merge workspace");
        assert_eq!(ws.session.conflicts.len(), 2);
        assert!(!ws.session.all_resolved());
        assert!(ws.ours_buffer_id.is_some() && ws.base_buffer_id.is_some());
    }
    assert!(result_lines(&app).iter().any(|line| line.starts_with("<<<<<<<")));

    // Conflict navigation wraps between hunks.
    press_char(&mut app, ']');
    press_char(&mut app, 'x');
    let second_start =
        app.tabs.focused_merge_workspace().expect("ws").session.conflicts[1].result_range.start;
    assert_eq!(app.tabs.focused_merge_workspace().expect("ws").cursor_row, second_start);
    press_char(&mut app, '[');
    press_char(&mut app, 'x');
    let first_start =
        app.tabs.focused_merge_workspace().expect("ws").session.conflicts[0].result_range.start;
    assert_eq!(app.tabs.focused_merge_workspace().expect("ws").cursor_row, first_start);

    // `co` picks ours for the first conflict.
    press_char(&mut app, 'c');
    press_char(&mut app, 'o');
    flush_merge(&mut app);
    let lines = result_lines(&app);
    assert!(lines.iter().any(|line| line == "ours1"), "{lines:?}");
    assert!(!lines.iter().any(|line| line == "theirs1"), "{lines:?}");
    {
        let ws = app.tabs.focused_merge_workspace().expect("ws");
        assert_eq!(ws.session.conflicts[0].resolution, ee_diff::ConflictResolution::Ours);
        assert_eq!(ws.session.unresolved_count(), 1);
    }

    // Atomic undo reverts the pick and restores unresolved markers.
    press_char(&mut app, 'u');
    flush_merge(&mut app);
    assert!(
        result_lines(&app).iter().filter(|line| line.starts_with("<<<<<<<")).count() == 2,
        "undo should restore the marker block: {:?}",
        result_lines(&app)
    );
    assert_eq!(
        app.tabs.focused_merge_workspace().expect("ws").session.conflicts[0].resolution,
        ee_diff::ConflictResolution::Unresolved
    );

    // Redo restores the pick.
    press_ctrl(&mut app, 'r');
    flush_merge(&mut app);
    assert!(result_lines(&app).iter().any(|line| line == "ours1"));
    assert_eq!(
        app.tabs.focused_merge_workspace().expect("ws").session.conflicts[0].resolution,
        ee_diff::ConflictResolution::Ours
    );

    // Resolve the second conflict with theirs via `2`.
    press_char(&mut app, ']');
    press_char(&mut app, 'x');
    press_char(&mut app, '2');
    flush_merge(&mut app);
    let ws = app.tabs.focused_merge_workspace().expect("ws");
    assert!(ws.session.all_resolved());
    assert!(!ws.session.has_pending_conflicts());
    assert!(result_lines(&app).iter().any(|line| line == "theirs2"));

    run_ex(&mut app, "wq");
    assert!(app.should_quit, "resolved :wq should quit");
    assert_eq!(app.exit_code, 0);
    let disk = fs::read_to_string(&path).expect("read saved result");
    assert!(disk.contains("ours1") && disk.contains("theirs2"), "{disk}");
    assert!(!disk.contains("<<<<<<<") && !disk.contains("======="), "{disk}");
}

#[test]
fn merge_save_guards_block_unresolved_and_stray_markers() {
    let (temp, path) = setup_single_conflict();
    let original = fs::read_to_string(&path).expect("original conflict markers");
    let mut app = open_merge_app(&path);

    run_ex(&mut app, "w");
    assert!(
        app.backend.status_message.as_deref().unwrap_or("").contains("unresolved"),
        "status: {:?}",
        app.backend.status_message
    );
    assert_eq!(fs::read_to_string(&path).expect("disk"), original);

    run_ex(&mut app, "wq");
    assert!(!app.should_quit, ":wq must not quit while conflicts are unresolved");
    assert!(app.backend.status_message.as_deref().unwrap_or("").contains("unresolved"));
    assert_eq!(fs::read_to_string(&path).expect("disk"), original);

    run_ex(&mut app, "cq");
    assert!(app.should_quit, ":cq aborts the editor");
    assert_eq!(app.exit_code, 1);
    assert_eq!(fs::read_to_string(&path).expect("disk"), original, ":cq must not write");
    drop(temp);

    // `:wq!` forces the save even with markers.
    let (_force_temp, force_path) = setup_single_conflict();
    let mut force_app = open_merge_app(&force_path);
    run_ex(&mut force_app, "wq!");
    assert!(force_app.should_quit);
    assert_eq!(force_app.exit_code, 0);
    let forced = fs::read_to_string(&force_path).expect("forced disk");
    assert!(forced.contains("<<<<<<<"), "forced save writes markers: {forced}");

    // Stray conflict markers block saving after all initial conflicts resolve.
    let (_stray_temp, stray_path) = setup_single_conflict();
    let mut stray_app = open_merge_app(&stray_path);
    press_char(&mut stray_app, '1');
    flush_merge(&mut stray_app);
    assert!(stray_app.tabs.focused_merge_workspace().expect("ws").session.all_resolved());
    stray_app
        .backend
        .replace_line_span(0, 0, &[String::from("<<<<<<< stray marker")])
        .expect("insert stray marker");
    flush_merge(&mut stray_app);
    run_ex(&mut stray_app, "w");
    let status = stray_app.backend.status_message.clone().unwrap_or_default();
    assert!(status.contains("marker"), "stray marker guard status: {status:?}");
    let disk = fs::read_to_string(&stray_path).expect("disk after blocked save");
    assert!(!disk.contains("stray marker"), "blocked save must not write stray marker");

    // Plain `:q` on an unresolved merge records an abort exit code.
    let (_quit_temp, quit_path) = setup_single_conflict();
    let mut quit_app = open_merge_app(&quit_path);
    run_ex(&mut quit_app, "q");
    assert!(quit_app.should_quit, ":q should quit a pristine unresolved merge");
    assert_eq!(quit_app.exit_code, 1, "unresolved merge quit is an abort");
}

#[test]
fn merge_manual_edits_shift_anchors_and_mark_custom() {
    let (_temp, path) = setup_standard_conflict();
    let mut app = open_merge_app(&path);
    press_char(&mut app, '1');
    flush_merge(&mut app);
    let range_before =
        app.tabs.focused_merge_workspace().expect("ws").session.conflicts[0].result_range.clone();
    let second_before =
        app.tabs.focused_merge_workspace().expect("ws").session.conflicts[1].result_range.clone();

    app.backend.replace_line_span(0, 0, &[String::from("inserted at top")]).expect("insert line");
    flush_merge(&mut app);
    assert_eq!(result_lines(&app)[0], "inserted at top");
    let ws = app.tabs.focused_merge_workspace().expect("ws");
    assert_eq!(ws.session.conflicts[0].result_range, range_before.start + 1..range_before.end + 1);
    assert_eq!(
        ws.session.conflicts[1].result_range,
        second_before.start + 1..second_before.end + 1
    );
    assert_eq!(
        ws.session.conflicts[0].resolution,
        ee_diff::ConflictResolution::Ours,
        "an edit outside the hunk must not change its resolution"
    );

    let target = ws.session.conflicts[1].result_range.start;
    app.backend
        .replace_line_span(target, target + 1, &[String::from("edited line")])
        .expect("edit second hunk");
    flush_merge(&mut app);
    assert_eq!(result_lines(&app)[target], "edited line");
    let ws = app.tabs.focused_merge_workspace().expect("ws");
    assert_eq!(ws.session.conflicts[1].resolution, ee_diff::ConflictResolution::Custom);
}

#[test]
fn merge_add_add_and_delete_modify_conflicts() {
    // Add/add conflict: no BASE stage.
    let temp = tempfile::tempdir().expect("temp repo");
    init_test_git_repo(temp.path());
    let root = temp.path();
    run_git(root, &["checkout", "-b", "main"]);
    fs::write(root.join("base.txt"), "base\n").expect("write base");
    run_git(root, &["add", "base.txt"]);
    run_git(root, &["commit", "-m", "base"]);
    run_git(root, &["checkout", "-b", "feature"]);
    fs::write(root.join("both.txt"), "theirs version\n").expect("write theirs");
    run_git(root, &["add", "both.txt"]);
    run_git(root, &["commit", "-m", "theirs add"]);
    run_git(root, &["checkout", "main"]);
    fs::write(root.join("both.txt"), "ours version\n").expect("write ours");
    run_git(root, &["add", "both.txt"]);
    run_git(root, &["commit", "-m", "ours add"]);
    run_git_expect_conflict(root, &["merge", "feature"]);
    let both = root.join("both.txt");

    // Run `:Gmerge` from a non-conflicted buffer: repo conflict auto-discovery
    // picks the conflicted path.
    let mut app = App::from_path(Some(root.join("base.txt"))).expect("app");
    app.backend.pump_until(|state| state.is_fully_cached()).expect("buffer loaded");
    app.last_editor_height = 24;
    run_ex(&mut app, "Gmerge");
    flush_merge(&mut app);
    {
        let ws = app.tabs.focused_merge_workspace().expect("merge workspace");
        assert!(ws.relative.ends_with("both.txt"), "relative: {}", ws.relative);
        assert!(ws.session.stages.base.is_none(), "add/add must have no base stage");
        assert_eq!(ws.session.conflicts.len(), 1);
        assert!(!ws.session.conflicts[0].has_base);
    }
    press_char(&mut app, '2');
    flush_merge(&mut app);
    assert_eq!(result_lines(&app)[0], "theirs version");
    run_ex(&mut app, "wq");
    assert!(app.should_quit);
    assert_eq!(fs::read_to_string(&both).expect("saved add/add"), "theirs version\n");

    // Delete/modify conflict: THEIRS stage missing.
    let del_temp = tempfile::tempdir().expect("temp repo");
    init_test_git_repo(del_temp.path());
    let root = del_temp.path();
    run_git(root, &["checkout", "-b", "main"]);
    fs::write(root.join("keep.txt"), "base\n").expect("write base");
    run_git(root, &["add", "keep.txt"]);
    run_git(root, &["commit", "-m", "base"]);
    run_git(root, &["checkout", "-b", "feature"]);
    run_git(root, &["rm", "keep.txt"]);
    run_git(root, &["commit", "-m", "delete"]);
    run_git(root, &["checkout", "main"]);
    fs::write(root.join("keep.txt"), "ours modified\n").expect("write ours");
    run_git(root, &["commit", "-am", "modify"]);
    run_git_expect_conflict(root, &["merge", "feature"]);
    let keep = root.join("keep.txt");

    let mut del_app = App::from_path(Some(keep.clone())).expect("app");
    del_app.backend.pump_until(|state| state.is_fully_cached()).expect("buffer loaded");
    del_app.last_editor_height = 24;
    run_ex(&mut del_app, &format!("Gmerge {}", keep.display()));
    flush_merge(&mut del_app);
    {
        let ws = del_app.tabs.focused_merge_workspace().expect("merge workspace");
        assert!(ws.session.stages.base.is_some());
        assert!(ws.session.stages.ours.is_some());
        assert!(ws.session.stages.theirs.is_none(), "deleted side has no theirs stage");
        assert_eq!(ws.session.conflicts.len(), 1);
    }
    press_char(&mut del_app, '0');
    flush_merge(&mut del_app);
    assert_eq!(result_lines(&del_app)[0], "base");
    run_ex(&mut del_app, "w");
    assert!(
        !del_app.backend.status_message.as_deref().unwrap_or("").contains("unresolved"),
        "status: {:?}",
        del_app.backend.status_message
    );
    assert_eq!(fs::read_to_string(&keep).expect("saved base"), "base\n");
}

#[test]
fn merge_layout_snapshots_and_resolved_badge() {
    let (_temp, path) = setup_single_conflict();
    let mut app = open_merge_app(&path);
    let grid = render_editor_screen(&app, 120, 26);
    insta::assert_snapshot!("merge_view_three_plus_one_snapshot", grid);

    press_char(&mut app, 'V');
    let grid = render_editor_screen(&app, 120, 26);
    insta::assert_snapshot!("merge_view_two_plus_one_snapshot", grid);

    // `b` toggles BASE out of the 2+1 top row in favor of THEIRS.
    press_char(&mut app, 'b');
    let grid = render_editor_screen(&app, 120, 26);
    assert!(grid.contains("THEIRS  sample.txt"), "2+1 with BASE off should show THEIRS:\n{grid}");
    assert!(!grid.contains("BASE  sample.txt"), "BASE pane should be hidden:\n{grid}");
    press_char(&mut app, 'b');

    press_char(&mut app, 'V');
    let grid = render_editor_screen(&app, 120, 26);
    assert!(grid.contains("CONFLICT LENS"), "{grid}");
    insta::assert_snapshot!("merge_view_inline_snapshot", grid);

    // Resolving in the inline layout shows the resolved badge.
    press_char(&mut app, '1');
    flush_merge(&mut app);
    let grid = render_editor_screen(&app, 120, 26);
    assert!(grid.contains("RESOLVED"), "resolved badge missing:\n{grid}");

    press_char(&mut app, 'V');
    assert_eq!(
        app.tabs.focused_merge_workspace().expect("ws").layout,
        crate::ui::merge_view::MergeLayout::ThreePlusOne
    );
    press_char(&mut app, 'F');
    let grid = render_editor_screen(&app, 120, 26);
    assert!(grid.contains("CONFLICTS"), "drawer header missing:\n{grid}");
    insta::assert_snapshot!("merge_view_drawer_snapshot", grid);
}

#[test]
fn merge_hotkey_variants_reset_and_insert_mode() {
    let (_temp, path) = setup_single_conflict();
    let mut app = open_merge_app(&path);

    // `3` => both ours first.
    press_char(&mut app, '3');
    flush_merge(&mut app);
    let lines = result_lines(&app);
    let ours_pos = lines.iter().position(|line| line == "ours").expect("ours line");
    let theirs_pos = lines.iter().position(|line| line == "theirs").expect("theirs line");
    assert!(ours_pos < theirs_pos, "{lines:?}");

    // `r` resets the hunk back to the original marker block.
    press_char(&mut app, 'r');
    flush_merge(&mut app);
    assert!(result_lines(&app).iter().any(|line| line == "<<<<<<< HEAD"));
    assert_eq!(
        app.tabs.focused_merge_workspace().expect("ws").session.conflicts[0].resolution,
        ee_diff::ConflictResolution::Unresolved
    );

    // `4` => both theirs first.
    press_char(&mut app, '4');
    flush_merge(&mut app);
    let lines = result_lines(&app);
    let ours_pos = lines.iter().position(|line| line == "ours").expect("ours line");
    let theirs_pos = lines.iter().position(|line| line == "theirs").expect("theirs line");
    assert!(theirs_pos < ours_pos, "{lines:?}");

    // `ct` => theirs only; `ca` => base only.
    press_char(&mut app, 'c');
    press_char(&mut app, 't');
    flush_merge(&mut app);
    let lines = result_lines(&app);
    assert!(lines.iter().any(|line| line == "theirs"));
    assert!(!lines.iter().any(|line| line == "ours"));
    press_char(&mut app, 'c');
    press_char(&mut app, 'a');
    flush_merge(&mut app);
    let lines = result_lines(&app);
    assert!(
        lines == vec!["top", "bottom", ""],
        "standard markers carry no base section, so `ca` removes the block: {lines:?}"
    );

    // Pick theirs again, then `i` enters real Insert mode on the result buffer;
    // a manual edit inside the hunk marks it Custom.
    press_char(&mut app, '2');
    flush_merge(&mut app);
    press_char(&mut app, 'i');
    assert_eq!(app.mode, Mode::Insert);
    press_char(&mut app, 'X');
    let _ = app.backend.sync_pending_events();
    let _ = app.backend.sync_pending_events_for_whole_document();
    press(&mut app, KeyCode::Esc);
    assert_eq!(app.mode, Mode::Merge);
    flush_merge(&mut app);
    let lines = result_lines(&app);
    assert!(lines.iter().any(|line| line == "Xtheirs"), "{lines:?}");
    assert_eq!(
        app.tabs.focused_merge_workspace().expect("ws").session.conflicts[0].resolution,
        ee_diff::ConflictResolution::Custom
    );
}
