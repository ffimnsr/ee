use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
use git2::Repository;

use crate::app::{App, Mode};
use crate::diff_target::DiffTarget;
use crate::picker::PickerKind;
use crate::tests::diff_view::{wait_diff_ready, wait_diff_until};
use crate::tests::helpers::{init_test_git_repo, render_editor_screen, run_ex, run_git};
use crate::ui::diff_sidebar::SidebarGroup;

fn press(app: &mut App, code: KeyCode) {
    app.handle_event(Event::Key(KeyEvent::new(code, KeyModifiers::NONE)));
}

fn press_char(app: &mut App, ch: char) {
    press(app, KeyCode::Char(ch));
}

fn press_prefix(app: &mut App, first: char, second: char) {
    press_char(app, first);
    press_char(app, second);
}

fn has_line(text: &str, line: &str) -> bool {
    text.lines().any(|candidate| candidate == line)
}

fn numbered_lines(count: usize) -> String {
    (0..count).map(|index| format!("line {index}\n")).collect()
}

fn index_blob_text(root: &Path, relative: &str) -> Option<String> {
    let repo = Repository::open(root).ok()?;
    let index = repo.index().ok()?;
    let entry = index.get_path(Path::new(relative), 0)?;
    let blob = repo.find_blob(entry.id).ok()?;
    Some(String::from_utf8_lossy(blob.content()).into_owned())
}

fn setup_repo_with_file(content: &str) -> (tempfile::TempDir, std::path::PathBuf) {
    let temp = tempfile::tempdir().expect("temp repo");
    init_test_git_repo(temp.path());
    let path = temp.path().join("sample.txt");
    fs::write(&path, content).expect("write initial");
    run_git(temp.path(), &["add", "sample.txt"]);
    run_git(temp.path(), &["commit", "-m", "initial"]);
    (temp, path)
}

fn open_app(path: &Path) -> App {
    let mut app = App::from_path(Some(path.to_path_buf())).expect("app");
    app.backend.pump_until(|state| !state.lines.is_empty()).expect("buffer loaded");
    app.last_editor_height = 24;
    app
}

fn open_app_and_diff(path: &Path) -> App {
    let mut app = open_app(path);
    run_ex(&mut app, "diffview");
    wait_diff_ready(&mut app);
    app
}

fn wait_backend_line(app: &mut App, label: &str, predicate: impl Fn(&str) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let _ = app.backend.sync_pending_events();
        let _ = app.backend.sync_pending_events_for_whole_document();
        if app.backend.active().lines.iter().any(|line| predicate(line)) {
            return;
        }
        assert!(Instant::now() < deadline, "backend line timeout: {label}");
        std::thread::sleep(Duration::from_millis(2));
    }
}

#[test]
fn diff_range_renders_lines_beyond_the_default_line_request_window() {
    let temp = tempfile::tempdir().expect("temp repo");
    init_test_git_repo(temp.path());
    let path = temp.path().join("big.txt");
    let original: String = (0..450).map(|index| format!("line {index} original\n")).collect();
    fs::write(&path, &original).expect("write initial");
    run_git(temp.path(), &["add", "big.txt"]);
    run_git(temp.path(), &["commit", "-m", "base"]);
    let mut updated: Vec<String> = (0..450).map(|index| format!("line {index} original")).collect();
    updated[419] = String::from("line 419 CHANGED");
    fs::write(&path, format!("{}\n", updated.join("\n"))).expect("write modified");
    run_git(temp.path(), &["commit", "-qam", "modify late line"]);

    let mut app = open_app(&path);
    run_ex(&mut app, "Gdiff HEAD~1..HEAD");
    wait_diff_ready(&mut app);
    let (left_id, right_id) = {
        let ws = app.tabs.focused_diff_workspace().expect("workspace");
        (ws.left_buffer_id, ws.right_buffer_id)
    };
    for (side, id) in [("left", left_id), ("right", right_id)] {
        let loaded = app.backend.all_bufs().iter().find(|buf| buf.id == id).is_some_and(|buf| {
            matches!(buf.line_slot(419), Some(crate::backend::LineSlot::Known(_)))
        });
        assert!(loaded, "{side} reference buffer should load visible line 419");
    }
    let grid = render_editor_screen(&app, 120, 20);
    assert!(grid.contains("line 419 CHANGED"), "{grid}");
    assert!(grid.contains("line 418 original"), "{grid}");
}

#[test]
fn diff_staging_hunks_visual_ranges_and_file_roundtrip() {
    let (temp, path) = setup_repo_with_file(&numbered_lines(16));
    let root = temp.path().to_path_buf();
    let mut updated: Vec<String> = (0..16).map(|index| format!("line {index}")).collect();
    updated[1] = String::from("CHANGED 1");
    updated[10] = String::from("CHANGED 10");
    updated[11] = String::from("CHANGED 11");
    let mut updated_text = updated.join("\n");
    updated_text.push('\n');
    fs::write(&path, &updated_text).expect("modify");
    let mut app = open_app_and_diff(&path);

    let (hunk0_row, hunk1_row) = {
        let ws = app.tabs.focused_diff_workspace().expect("workspace");
        assert_eq!(ws.diff.hunks().len(), 2, "fixture should produce two hunks");
        (ws.diff.hunks()[0].row_start, ws.diff.hunks()[1].row_start)
    };
    app.tabs.focused_diff_workspace_mut().expect("workspace").cursor_row = hunk0_row;
    press_char(&mut app, 's');
    let staged = index_blob_text(&root, "sample.txt").expect("index blob");
    assert!(has_line(&staged, "CHANGED 1"), "{staged}");
    assert!(!has_line(&staged, "CHANGED 10"), "only first hunk staged: {staged}");
    wait_diff_until(&mut app, "staged sidebar group", |app| {
        app.tabs.focused_diff_workspace().is_some_and(|ws| {
            ws.sidebar.entries.iter().any(|entry| entry.group == SidebarGroup::Staged)
        })
    });

    let (row_start, row_end) = {
        let ws = app.tabs.focused_diff_workspace().expect("workspace");
        let hunk = ws.diff.hunks().last().expect("second hunk");
        (hunk.row_start, hunk.row_end)
    };
    app.tabs.focused_diff_workspace_mut().expect("workspace").cursor_row = row_start;
    press_char(&mut app, 'V');
    for _ in row_start..row_end.saturating_sub(1) {
        press_char(&mut app, 'j');
    }
    press_char(&mut app, 's');
    let staged = index_blob_text(&root, "sample.txt").expect("index blob");
    assert_eq!(staged, updated_text, "visual selection should stage remaining hunk");

    press_char(&mut app, 'U');
    assert_eq!(
        index_blob_text(&root, "sample.txt").expect("index blob"),
        numbered_lines(16),
        "U should unstage the whole file"
    );

    press_char(&mut app, 'S');
    assert_eq!(
        index_blob_text(&root, "sample.txt").expect("index blob"),
        updated_text,
        "S should stage the live worktree buffer"
    );

    let hunk0_row = app.tabs.focused_diff_workspace().expect("workspace").diff.hunks()[0].row_start;
    app.tabs.focused_diff_workspace_mut().expect("workspace").cursor_row = hunk0_row;
    press_char(&mut app, 'u');
    let unstaged = index_blob_text(&root, "sample.txt").expect("index blob");
    assert!(has_line(&unstaged, "line 1") && !has_line(&unstaged, "CHANGED 1"), "{unstaged}");
    assert!(
        has_line(&unstaged, "CHANGED 10") && has_line(&unstaged, "CHANGED 11"),
        "second hunk should remain staged: {unstaged}"
    );
    let _ = hunk1_row;
}

#[test]
fn diff_staged_target_unstage_hunk_and_read_only_guard() {
    let (temp, path) = setup_repo_with_file(&numbered_lines(16));
    let root = temp.path().to_path_buf();
    let mut updated: Vec<String> = (0..16).map(|index| format!("line {index}")).collect();
    updated[1] = String::from("STAGED 1");
    updated[10] = String::from("STAGED 10");
    let mut updated_text = updated.join("\n");
    updated_text.push('\n');
    fs::write(&path, &updated_text).expect("modify");
    run_git(temp.path(), &["add", "sample.txt"]);

    let mut app = open_app(&path);
    run_ex(&mut app, "Gdiff --staged");
    wait_diff_ready(&mut app);
    let ws = app.tabs.focused_diff_workspace().expect("workspace");
    assert_eq!(ws.target, DiffTarget::Staged);
    assert!(!ws.right_editable);
    assert!(ws.diff.hunks().len() >= 2);

    press_char(&mut app, 'i');
    assert_eq!(app.mode, Mode::Diff);
    assert!(
        app.backend.status_message.as_deref().unwrap_or("").contains("read-only"),
        "status: {:?}",
        app.backend.status_message
    );

    let first_row = app.tabs.focused_diff_workspace().expect("workspace").diff.hunks()[0].row_start;
    app.tabs.focused_diff_workspace_mut().expect("workspace").cursor_row = first_row;
    press_char(&mut app, 'u');
    let staged = index_blob_text(&root, "sample.txt").expect("index blob");
    assert!(has_line(&staged, "line 1") && !has_line(&staged, "STAGED 1"), "{staged}");
    assert!(has_line(&staged, "STAGED 10"), "{staged}");
}

#[test]
fn diff_revert_hunk_edits_live_buffer_and_undo_restores() {
    let (_temp, path) = setup_repo_with_file("a\nb\nc\n");
    fs::write(&path, "a\nB\nc\n").expect("modify");
    let mut app = open_app_and_diff(&path);
    let hunk_row = app.tabs.focused_diff_workspace().expect("workspace").diff.hunks()[0].row_start;
    app.tabs.focused_diff_workspace_mut().expect("workspace").cursor_row = hunk_row;
    press_char(&mut app, 'X');
    wait_backend_line(&mut app, "revert applied", |line| line == "b");
    wait_diff_until(&mut app, "revert realign", |app| {
        app.tabs
            .focused_diff_workspace()
            .is_some_and(|ws| !ws.align_in_flight && ws.diff.hunks().is_empty())
    });

    run_ex(&mut app, "undo");
    wait_backend_line(&mut app, "undo restored", |line| line == "B");
    wait_diff_until(&mut app, "undo realign", |app| {
        app.tabs
            .focused_diff_workspace()
            .is_some_and(|ws| !ws.align_in_flight && !ws.diff.hunks().is_empty())
    });
}

#[test]
fn diff_two_file_binary_summary_disables_staging() {
    let temp = tempfile::tempdir().expect("temp repo");
    init_test_git_repo(temp.path());
    let left = temp.path().join("left.bin");
    let right = temp.path().join("right.bin");
    fs::write(&left, b"a\x00b").expect("write left");
    fs::write(&right, b"a\x00c").expect("write right");
    let txt = temp.path().join("note.txt");
    fs::write(&txt, "note\n").expect("write note");
    let mut app = open_app(&txt);
    app.open_diff_workspace_target(DiffTarget::TwoFiles { left, right }, None);
    wait_diff_ready(&mut app);
    let ws = app.tabs.focused_diff_workspace().expect("workspace");
    assert!(
        ws.summary.as_deref().unwrap_or("").contains("Binary file"),
        "summary: {:?}",
        ws.summary
    );
    assert!(!ws.staging_enabled);
    assert!(!ws.right_editable);

    // Non-UTF-8 content (no NUL bytes) fails closed to a lossy preview too.
    let bad_left = temp.path().join("bad_left.txt");
    let bad_right = temp.path().join("bad_right.txt");
    fs::write(&bad_left, b"ok\n\xff\xfe\n").expect("write bad left");
    fs::write(&bad_right, b"ok\n\xff\xfd\n").expect("write bad right");
    app.open_diff_workspace_target(DiffTarget::TwoFiles { left: bad_left, right: bad_right }, None);
    wait_diff_ready(&mut app);
    let ws = app.tabs.focused_diff_workspace().expect("workspace");
    assert!(ws.summary.as_deref().unwrap_or("").contains("Non-UTF-8"), "summary: {:?}", ws.summary);
    assert!(!ws.staging_enabled);
    assert!(!ws.right_editable);
}

#[test]
fn diff_notes_report_rename_mode_and_line_ending_mismatch() {
    let temp = tempfile::tempdir().expect("temp repo");
    init_test_git_repo(temp.path());
    let old = temp.path().join("old.txt");
    fs::write(&old, "hello\n").expect("write old");
    run_git(temp.path(), &["add", "old.txt"]);
    run_git(temp.path(), &["commit", "-m", "initial"]);
    run_git(temp.path(), &["mv", "old.txt", "new.txt"]);
    let new = temp.path().join("new.txt");
    fs::write(&new, "hello\nworld\n").expect("modify renamed file");
    let mut app = open_app(&new);
    run_ex(&mut app, "diffview");
    wait_diff_ready(&mut app);
    let ws = app.tabs.focused_diff_workspace().expect("workspace");
    assert!(
        ws.notes.iter().any(|note| note == "renamed file"),
        "rename note missing: {:?}",
        ws.notes
    );

    // Mode change note (unix executable bit).
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode_temp = tempfile::tempdir().expect("temp repo");
        init_test_git_repo(mode_temp.path());
        let script = mode_temp.path().join("run.sh");
        fs::write(&script, "echo hi\n").expect("write script");
        run_git(mode_temp.path(), &["add", "run.sh"]);
        run_git(mode_temp.path(), &["commit", "-m", "initial"]);
        let mut permissions = fs::metadata(&script).expect("meta").permissions();
        permissions.set_mode(0o755);
        fs::set_permissions(&script, permissions).expect("chmod");
        let mut mode_app = open_app(&script);
        run_ex(&mut mode_app, "diffview");
        wait_diff_ready(&mut mode_app);
        let ws = mode_app.tabs.focused_diff_workspace().expect("workspace");
        assert!(
            ws.notes.iter().any(|note| note.starts_with("mode 100644 → 100755")),
            "mode note missing: {:?}",
            ws.notes
        );
    }

    // Line-ending mismatch note (HEAD CRLF vs worktree LF).
    let crlf_temp = tempfile::tempdir().expect("temp repo");
    init_test_git_repo(crlf_temp.path());
    let eol = crlf_temp.path().join("eol.txt");
    fs::write(&eol, "a\r\nb\r\n").expect("write crlf");
    run_git(crlf_temp.path(), &["add", "eol.txt"]);
    run_git(crlf_temp.path(), &["commit", "-m", "initial"]);
    fs::write(&eol, "a\nB\n").expect("write lf worktree");
    let mut eol_app = open_app(&eol);
    run_ex(&mut eol_app, "diffview");
    wait_diff_ready(&mut eol_app);
    let ws = eol_app.tabs.focused_diff_workspace().expect("workspace");
    assert!(
        ws.notes.iter().any(|note| note == "line endings differ: CRLF vs LF"),
        "ending note missing: {:?}",
        ws.notes
    );

    // Matching CRLF endings must not report a mismatch.
    let crlf_ok = tempfile::tempdir().expect("temp repo");
    init_test_git_repo(crlf_ok.path());
    let crlf_path = crlf_ok.path().join("win.txt");
    fs::write(&crlf_path, "a\r\nb\r\n").expect("write");
    run_git(crlf_ok.path(), &["add", "win.txt"]);
    run_git(crlf_ok.path(), &["commit", "-m", "initial"]);
    fs::write(&crlf_path, "a\r\nB\r\n").expect("write same ending");
    let mut crlf_app = open_app(&crlf_path);
    run_ex(&mut crlf_app, "diffview");
    wait_diff_ready(&mut crlf_app);
    let ws = crlf_app.tabs.focused_diff_workspace().expect("workspace");
    assert!(
        !ws.notes.iter().any(|note| note.contains("line endings differ")),
        "CRLF worktree must not report mismatch: {:?}",
        ws.notes
    );
}

#[test]
fn diff_commands_rev_ranges_staged_and_target_picker() {
    let temp = tempfile::tempdir().expect("temp repo");
    init_test_git_repo(temp.path());
    let path = temp.path().join("file.txt");
    fs::write(&path, "one\ntwo\n").expect("write c1");
    run_git(temp.path(), &["add", "file.txt"]);
    run_git(temp.path(), &["commit", "-m", "c1"]);
    fs::write(&path, "one\nTWO\nthree\n").expect("write c2");
    run_git(temp.path(), &["add", "file.txt"]);
    run_git(temp.path(), &["commit", "-m", "c2"]);
    fs::write(&path, "one\nTWO\nthree\nfour\n").expect("write worktree");
    let head = Repository::open(temp.path())
        .expect("open repo")
        .head()
        .expect("head")
        .target()
        .expect("target")
        .to_string();

    let mut app = open_app(&path);
    run_ex(&mut app, "Gdiff HEAD~1..HEAD");
    wait_diff_ready(&mut app);
    let ws = app.tabs.focused_diff_workspace().expect("workspace");
    assert_eq!(
        ws.target,
        DiffTarget::RevRange { left: String::from("HEAD~1"), right: Some(String::from("HEAD")) }
    );
    assert!(ws.diff.left_lines().iter().any(|line| line == "two"));
    assert!(ws.diff.right_lines().iter().any(|line| line == "TWO"));
    assert!(!ws.right_editable);

    // Target picker: choose Staged (second entry).
    press_char(&mut app, 'T');
    {
        let picker = app.picker.as_ref().expect("target picker");
        assert_eq!(picker.kind, PickerKind::DiffTarget);
        assert_eq!(picker.title, "Diff Target");
        let labels = picker.visible_items_range(0, picker.visible_count());
        assert!(labels.iter().any(|label| label == "Staged"), "{labels:?}");
        assert!(labels.iter().any(|label| label == "Commit log…"), "{labels:?}");
    }
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Enter);
    assert!(app.picker.is_none());
    wait_diff_ready(&mut app);
    let ws = app.tabs.focused_diff_workspace().expect("workspace");
    assert_eq!(ws.target, DiffTarget::Staged);
    assert!(ws.diff.hunks().is_empty(), "worktree changes are not staged");

    // Target picker: merge-base entry (index 4).
    press_char(&mut app, 'T');
    for _ in 0..4 {
        press(&mut app, KeyCode::Down);
    }
    press(&mut app, KeyCode::Enter);
    wait_diff_ready(&mut app);
    let ws = app.tabs.focused_diff_workspace().expect("workspace");
    assert_eq!(
        ws.target,
        DiffTarget::MergeBase { branch: String::from("main"), head: String::from("HEAD") }
    );
    assert!(ws.diff.hunks().is_empty(), "main...HEAD merge-base has no diff");

    // Target picker: Commit log flow picks HEAD commit.
    press_char(&mut app, 'T');
    assert_eq!(app.picker.as_ref().map(|picker| picker.kind), Some(PickerKind::DiffTarget));
    for _ in 0..5 {
        press(&mut app, KeyCode::Down);
    }
    press(&mut app, KeyCode::Enter);
    {
        let picker = app.picker.as_ref().expect("commit picker");
        assert_eq!(picker.kind, PickerKind::DiffLog);
    }
    press(&mut app, KeyCode::Enter);
    wait_diff_ready(&mut app);
    let ws = app.tabs.focused_diff_workspace().expect("workspace");
    assert_eq!(ws.target, DiffTarget::Commit { rev: head });
    assert!(ws.diff.left_lines().iter().any(|line| line == "two"));
    assert!(ws.diff.right_lines().iter().any(|line| line == "TWO"));
    assert!(
        ws.sidebar.entries.iter().any(
            |entry| entry.group == SidebarGroup::Changed && entry.path == Path::new("file.txt")
        ),
        "commit sidebar entries: {:?}",
        ws.sidebar.entries
    );
}

#[test]
fn diff_range_sidebar_lists_revision_files_and_navigates() {
    let temp = tempfile::tempdir().expect("temp repo");
    init_test_git_repo(temp.path());
    fs::write(temp.path().join("a.txt"), "a1\na2\n").expect("write a");
    fs::write(temp.path().join("b.txt"), "b1\nb2\n").expect("write b");
    run_git(temp.path(), &["add", "a.txt", "b.txt"]);
    run_git(temp.path(), &["commit", "-m", "base"]);
    fs::write(temp.path().join("a.txt"), "a1\nA2\n").expect("modify a");
    fs::write(temp.path().join("b.txt"), "b1\nB2\n").expect("modify b");
    fs::write(temp.path().join("c.txt"), "c1\n").expect("add c");
    run_git(temp.path(), &["add", "a.txt", "b.txt", "c.txt"]);
    run_git(temp.path(), &["commit", "-m", "second"]);

    let path = temp.path().join("a.txt");
    let mut app = open_app(&path);
    run_ex(&mut app, "Gdiff HEAD~1..HEAD");
    wait_diff_ready(&mut app);
    wait_diff_until(&mut app, "revision sidebar entries", |app| {
        app.tabs.focused_diff_workspace().is_some_and(|ws| {
            ws.sidebar.entries.iter().any(|entry| entry.group == SidebarGroup::Changed)
                && !ws.status_in_flight
        })
    });
    {
        let ws = app.tabs.focused_diff_workspace().expect("workspace");
        assert_eq!(ws.sidebar.branch.as_deref(), Some("HEAD~1..HEAD"));
        let entries = &ws.sidebar.entries;
        assert_eq!(entries.len(), 3, "entries: {entries:?}");
        assert!(
            entries.iter().any(|entry| entry.group == SidebarGroup::Changed
                && entry.path == Path::new("a.txt")
                && entry.status == 'M'
                && entry.additions == 1
                && entry.deletions == 1),
            "a entry: {entries:?}"
        );
        assert!(
            entries.iter().any(|entry| entry.group == SidebarGroup::Changed
                && entry.path == Path::new("c.txt")
                && entry.status == 'A'
                && entry.additions == 1
                && entry.deletions == 0),
            "c entry: {entries:?}"
        );
        assert_eq!(
            ws.sidebar.selected_entry().map(|entry| entry.path.clone()),
            Some(PathBuf::from("a.txt"))
        );
    }

    press_prefix(&mut app, ']', 'f');
    wait_diff_until(&mut app, "revision sidebar selects b.txt", |app| {
        app.tabs.focused_diff_workspace().is_some_and(|ws| {
            !ws.loading
                && ws.relative.as_deref() == Some(Path::new("b.txt"))
                && ws.sidebar.selected_entry().map(|entry| entry.path.as_path())
                    == Some(Path::new("b.txt"))
                && !ws.status_in_flight
        })
    });
    let ws = app.tabs.focused_diff_workspace().expect("workspace");
    assert!(ws.diff.right_lines().iter().any(|line| line == "B2"), "b.txt should render");

    press_prefix(&mut app, '[', 'f');
    wait_diff_until(&mut app, "revision sidebar selects a.txt", |app| {
        app.tabs
            .focused_diff_workspace()
            .is_some_and(|ws| !ws.loading && ws.relative.as_deref() == Some(Path::new("a.txt")))
    });
}

#[test]
fn diff_gdiff_raw_opens_unified_scratch_diff() {
    let (temp, path) = setup_repo_with_file("one\ntwo\n");
    fs::write(&path, "one\nTWO\n").expect("modify");
    let mut app = open_app(&path);
    run_ex(&mut app, "Gdiff --raw");
    app.backend
        .pump_until(|state| state.lines.iter().any(|line| line.contains("diff --git")))
        .expect("raw diff rendered");
    assert_eq!(app.backend.status_message.as_deref(), Some("git diff --raw"));
    let _ = temp;
}

#[test]
fn diff_gstatus_sidebar_groups_and_file_navigation() {
    let temp = tempfile::tempdir().expect("temp repo");
    init_test_git_repo(temp.path());
    fs::write(temp.path().join("a.txt"), "a1\na2\n").expect("write a");
    fs::write(temp.path().join("b.txt"), "b1\nb2\n").expect("write b");
    run_git(temp.path(), &["add", "a.txt", "b.txt"]);
    run_git(temp.path(), &["commit", "-m", "initial"]);
    fs::write(temp.path().join("a.txt"), "a1\nA2\n").expect("modify a");
    fs::write(temp.path().join("b.txt"), "b1\nB2\n").expect("modify b");
    fs::write(temp.path().join("c.txt"), "c1\n").expect("untracked c");
    let path = temp.path().join("a.txt");
    let mut app = open_app(&path);
    run_ex(&mut app, "Gstatus");
    wait_diff_ready(&mut app);
    {
        let ws = app.tabs.focused_diff_workspace().expect("workspace");
        assert_eq!(ws.target, DiffTarget::AllChanges);
        let entries = &ws.sidebar.entries;
        assert!(
            entries.iter().any(|entry| entry.group == SidebarGroup::Unstaged
                && entry.path == Path::new("a.txt")
                && entry.additions == 1
                && entry.deletions == 1),
            "entries: {entries:?}"
        );
        assert!(
            entries
                .iter()
                .any(|entry| entry.group == SidebarGroup::Unstaged
                    && entry.path == Path::new("b.txt")),
            "entries: {entries:?}"
        );
        assert!(
            entries
                .iter()
                .any(|entry| entry.group == SidebarGroup::Untracked
                    && entry.path == Path::new("c.txt")),
            "entries: {entries:?}"
        );
        assert_eq!(ws.sidebar.selected, 0);
    }

    press_char(&mut app, 'f');
    assert!(!app.tabs.focused_diff_workspace().expect("workspace").sidebar.open);
    press_char(&mut app, 'f');
    assert!(app.tabs.focused_diff_workspace().expect("workspace").sidebar.open);

    press_prefix(&mut app, ']', 'f');
    {
        // The previous snapshot and layout stay on screen while the next file
        // loads in the background; only the content changes once it arrives.
        let ws = app.tabs.focused_diff_workspace().expect("workspace");
        assert!(ws.loading, "file switch should be in flight");
        assert!(ws.has_content, "previous snapshot should still be present");
        assert!(ws.sidebar.open);
        assert_eq!(ws.title, "a.txt", "title swaps with the snapshot");
        let grid = render_editor_screen(&app, 120, 20);
        assert!(grid.contains("CHANGES"), "sidebar lost during load: {grid}");
        assert!(grid.contains("Unstaged"), "sidebar groups lost during load: {grid}");
        assert!(grid.contains("A2"), "previous content lost during load: {grid}");
        assert!(grid.contains('│'), "split layout lost during load: {grid}");
        assert!(!grid.contains("Loading diff…"), "whole pane replaced by loading: {grid}");
    }
    wait_diff_until(&mut app, "next file loaded", |app| {
        app.tabs.focused_diff_workspace().is_some_and(|ws| {
            !ws.loading && ws.path.file_name().and_then(|name| name.to_str()) == Some("b.txt")
        })
    });
    let ws = app.tabs.focused_diff_workspace().expect("workspace");
    assert_eq!(ws.title, "b.txt");
    assert!(ws.diff.right_lines().iter().any(|line| line == "B2"));

    // Edit a.txt buffer to mark it dirty, then verify rapid `[f`/`[f` ends on b.txt.
    press_prefix(&mut app, '[', 'f');
    wait_diff_until(&mut app, "back to a.txt", |app| {
        app.tabs.focused_diff_workspace().is_some_and(|ws| {
            !ws.loading && ws.path.file_name().and_then(|name| name.to_str()) == Some("a.txt")
        })
    });
    press_prefix(&mut app, ']', 'f');
    press_prefix(&mut app, '[', 'f');
    press_prefix(&mut app, ']', 'f');
    wait_diff_until(&mut app, "rapid navigation settles", |app| {
        app.tabs.focused_diff_workspace().is_some_and(|ws| {
            !ws.loading && ws.path.file_name().and_then(|name| name.to_str()) == Some("b.txt")
        })
    });
    assert_eq!(
        app.tabs
            .focused_diff_workspace()
            .expect("workspace")
            .sidebar
            .selected_entry()
            .map(|entry| entry.path.clone()),
        Some(std::path::PathBuf::from("b.txt"))
    );
}

#[test]
fn diff_worker_initial_load_is_async_and_large_file_aligns() {
    let lines: String = (0..1500).map(|index| format!("line {index}\n")).collect();
    let (temp, path) = setup_repo_with_file(&lines);
    let mut updated: Vec<String> = (0..1500).map(|index| format!("line {index}")).collect();
    for index in [10usize, 260, 510, 760, 1010, 1260] {
        updated[index] = format!("changed {index}");
    }
    let mut updated_text = updated.join("\n");
    updated_text.push('\n');
    fs::write(&path, &updated_text).expect("modify");

    let mut app = open_app(&path);
    run_ex(&mut app, "diffview");
    {
        let ws = app.tabs.focused_diff_workspace().expect("workspace");
        assert!(ws.loading, "worker result must not be applied before pumping");
        assert!(ws.diff.rows().is_empty());
        let grid = render_editor_screen(&app, 120, 20);
        assert!(grid.contains("CHANGES"), "initial loading hides sidebar: {grid}");
        assert!(grid.contains("Loading diff…"), "initial content loading marker missing: {grid}");
    }
    wait_diff_ready(&mut app);
    let ws = app.tabs.focused_diff_workspace().expect("workspace");
    assert!(!ws.loading);
    assert_eq!(ws.diff.hunks().len(), 6, "large diff should align six hunks");
    let _ = temp;
}

#[test]
fn diff_target_picker_two_files_flow() {
    let temp = tempfile::tempdir().expect("temp repo");
    init_test_git_repo(temp.path());
    fs::write(temp.path().join("one.txt"), "one\n").expect("one");
    fs::write(temp.path().join("two.txt"), "two\n").expect("two");
    run_git(temp.path(), &["add", "one.txt", "two.txt"]);
    run_git(temp.path(), &["commit", "-m", "initial"]);
    fs::write(temp.path().join("two.txt"), "two\nmore\n").expect("modify two");

    let mut app = open_app(&temp.path().join("one.txt"));
    run_ex(&mut app, "diffview");
    wait_diff_ready(&mut app);
    press_char(&mut app, 'T');
    for _ in 0..6 {
        press(&mut app, KeyCode::Down);
    }
    press(&mut app, KeyCode::Enter);
    {
        let picker = app.picker.as_ref().expect("left file picker");
        assert_eq!(picker.kind, PickerKind::DiffFile);
        assert!(picker.title.contains("pick left file"), "title: {}", picker.title);
    }
    select_picker_file(&mut app, "one.txt");
    {
        let picker = app.picker.as_ref().expect("right file picker");
        assert_eq!(picker.kind, PickerKind::DiffFile);
        assert!(picker.title.contains("pick right file"), "title: {}", picker.title);
    }
    select_picker_file(&mut app, "two.txt");
    wait_diff_ready(&mut app);
    let ws = app.tabs.focused_diff_workspace().expect("workspace");
    match &ws.target {
        DiffTarget::TwoFiles { left, right } => {
            assert!(left.ends_with("one.txt"), "left: {}", left.display());
            assert!(right.ends_with("two.txt"), "right: {}", right.display());
        }
        other => panic!("expected TwoFiles target, got {other:?}"),
    }
    assert!(ws.diff.right_lines().iter().any(|line| line == "more"));
}

fn select_picker_file(app: &mut App, name: &str) {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let picker = app.picker.as_ref().expect("picker open");
        let label = picker.selected_item().map(|item| item.label.clone()).unwrap_or_default();
        if label.ends_with(name) {
            press(app, KeyCode::Enter);
            return;
        }
        assert!(Instant::now() < deadline, "picker item {name} not found");
        press(app, KeyCode::Down);
    }
}

#[test]
fn diff_line_limit_summary_disables_diff() {
    let temp = tempfile::tempdir().expect("temp repo");
    init_test_git_repo(temp.path());
    let big_path = temp.path().join("big.txt");
    let big: String = (0..50_001).map(|index| format!("line {index}\n")).collect();
    fs::write(&big_path, big).expect("write big");
    let small_path = temp.path().join("small.txt");
    fs::write(&small_path, "small\n").expect("write small");
    let note = temp.path().join("note.txt");
    fs::write(&note, "note\n").expect("write note");
    let mut app = open_app(&note);
    app.open_diff_workspace_target(
        DiffTarget::TwoFiles { left: small_path, right: big_path },
        None,
    );
    wait_diff_ready(&mut app);
    let ws = app.tabs.focused_diff_workspace().expect("workspace");
    assert!(
        ws.summary.as_deref().unwrap_or("").contains("50000 line"),
        "summary: {:?}",
        ws.summary
    );
    assert!(ws.diff.rows().is_empty());
    assert!(!ws.staging_enabled);
}
