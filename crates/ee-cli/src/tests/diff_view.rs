use std::fs;
use std::time::{Duration, Instant};

use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
use ratatui::Terminal;
use ratatui::backend::TestBackend;

use crate::app::{App, Mode};
use crate::theme::syntax;
use crate::theme::ui as theme;
use crate::ui::diff_view::DIFF_RE_DIFF_DEBOUNCE;
use crate::ui::ui;

use super::helpers::{
    init_test_git_repo, render_editor_screen, run_ex, run_git, tree_sitter_test_lock,
};

/// Pumps backend events and the diff worker until the focused workspace has
/// loaded its file and sidebar status.
pub(crate) fn wait_diff_ready(app: &mut App) {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let _ = app.backend.sync_pending_events();
        app.pump_diff_workspace();
        let ready = app
            .tabs
            .focused_diff_workspace()
            .is_some_and(|workspace| !workspace.loading && !workspace.status_in_flight);
        if ready {
            break;
        }
        assert!(Instant::now() < deadline, "diff workspace did not finish loading");
        std::thread::sleep(Duration::from_millis(2));
    }
    settle_reference_buffers(app);
}

/// Lets reference buffer updates (line cache + syntax spans) settle.
pub(crate) fn settle_reference_buffers(app: &mut App) {
    for _ in 0..30 {
        let _ = app.backend.sync_pending_events();
        app.pump_diff_workspace();
        std::thread::sleep(Duration::from_millis(1));
    }
    app.pump_diff_workspace();
}

pub(crate) fn wait_diff_until(app: &mut App, label: &str, predicate: impl Fn(&App) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let _ = app.backend.sync_pending_events();
        app.pump_diff_workspace();
        if predicate(app) {
            return;
        }
        assert!(Instant::now() < deadline, "diff condition timed out: {label}");
        std::thread::sleep(Duration::from_millis(2));
    }
}

fn open_diff(initial: &str, updated: &str) -> (tempfile::TempDir, App) {
    let temp = tempfile::tempdir().expect("temp repo");
    init_test_git_repo(temp.path());
    let path = temp.path().join("sample.rs");
    fs::write(&path, initial).expect("write initial");
    run_git(temp.path(), &["add", "sample.rs"]);
    run_git(temp.path(), &["commit", "-m", "initial"]);
    fs::write(&path, updated).expect("write updated");
    let mut app = App::from_path(Some(path)).expect("open app");
    app.backend
        .pump_until(|state| state.is_fully_cached() && state.line_count() >= 2)
        .expect("buffer loaded");
    run_ex(&mut app, "diffview");
    assert_eq!(app.tabs.focused_kind(), crate::window::TabKind::Diff);
    assert_eq!(app.mode, Mode::Diff);
    app.last_editor_height = 12;
    wait_diff_ready(&mut app);
    (temp, app)
}

fn press(app: &mut App, code: KeyCode) {
    app.handle_event(Event::Key(KeyEvent::new(code, KeyModifiers::NONE)));
}

fn press_char(app: &mut App, ch: char) {
    press(app, KeyCode::Char(ch));
}

#[test]
fn diff_view_untracked_file_starts_from_empty_left() {
    let temp = tempfile::tempdir().expect("temp repo");
    init_test_git_repo(temp.path());
    let path = temp.path().join("fresh.rs");
    fs::write(&path, "fresh\n").expect("write untracked file");
    let mut app = App::from_path(Some(path)).expect("open app");
    app.backend
        .pump_until(|state| state.is_fully_cached() && state.line_count() >= 2)
        .expect("buffer loaded");
    run_ex(&mut app, "diffview");
    wait_diff_ready(&mut app);
    let workspace = app.tabs.focused_diff_workspace().expect("diff workspace");
    assert!(workspace.diff.left_lines().is_empty());
    assert!(
        workspace
            .diff
            .rows()
            .iter()
            .all(|row| matches!(row, ee_diff::AlignedRow::RightOnly { .. })),
        "untracked file should render as all-added rows"
    );
}

const INITIAL: &str = "fn main() {\n    let answer = 42;\n    let name = \"old\";\n}\n";
const UPDATED: &str =
    "fn main() {\n    let answer = 43;\n    let name = \"new\";\n    let extra = true;\n}\n";

#[test]
fn diff_view_side_by_side_snapshot() {
    let (_temp, app) = open_diff(INITIAL, UPDATED);
    let grid = render_editor_screen(&app, 120, 14);
    insta::assert_snapshot!(grid);
}

#[test]
fn diff_view_unified_snapshot() {
    let (_temp, mut app) = open_diff(INITIAL, UPDATED);
    press_char(&mut app, 'v');
    assert!(!app.tabs.focused_diff_workspace().expect("diff workspace").side_by_side);
    let grid = render_editor_screen(&app, 120, 16);
    insta::assert_snapshot!(grid);
}

#[test]
fn diff_view_narrow_width_falls_back_to_unified() {
    let (_temp, app) = open_diff(INITIAL, UPDATED);
    let grid = render_editor_screen(&app, 90, 14);
    assert!(grid.contains("UNIFIED"), "narrow render should be unified:\n{grid}");
    assert!(!grid.contains("WORKTREE"), "narrow render must not be side-by-side:\n{grid}");
}

#[test]
fn diff_view_navigation_folds_and_toggles() {
    let initial: String = (0..20).map(|index| format!("line {index}\n")).collect();
    let mut updated_lines: Vec<String> = (0..20).map(|index| format!("line {index}")).collect();
    updated_lines[5] = String::from("changed 5");
    updated_lines[15] = String::from("changed 15");
    let mut updated = updated_lines.join("\n");
    updated.push('\n');
    let (_temp, mut app) = open_diff(&initial, &updated);
    let workspace = app.tabs.focused_diff_workspace().expect("diff workspace");
    assert!(
        workspace
            .diff
            .rows()
            .iter()
            .any(|row| matches!(row, ee_diff::AlignedRow::ContextFold { .. })),
        "fixture should produce context folds"
    );
    let folded_rows = workspace.diff.rows().len();
    assert!(matches!(workspace.diff.rows().first(), Some(ee_diff::AlignedRow::ContextFold { .. })));
    press_char(&mut app, 'z');
    press_char(&mut app, 'a');
    assert!(
        app.tabs.focused_diff_workspace().expect("workspace").diff.rows().len() > folded_rows,
        "za should expand the fold at the cursor"
    );
    press_char(&mut app, 'z');
    press_char(&mut app, 'M');
    assert_eq!(
        app.tabs.focused_diff_workspace().expect("workspace").diff.rows().len(),
        folded_rows
    );

    press_char(&mut app, ']');
    press_char(&mut app, 'c');
    let first = app.tabs.focused_diff_workspace().expect("workspace").cursor_row;
    assert!(first > 0);
    press_char(&mut app, ']');
    press_char(&mut app, 'c');
    let second = app.tabs.focused_diff_workspace().expect("workspace").cursor_row;
    assert!(second > first);
    press_char(&mut app, '[');
    press_char(&mut app, 'c');
    assert_eq!(app.tabs.focused_diff_workspace().expect("workspace").cursor_row, first);

    press_char(&mut app, 'z');
    press_char(&mut app, 'R');
    let workspace = app.tabs.focused_diff_workspace().expect("workspace");
    assert_eq!(workspace.diff.rows(), workspace.diff.full_rows());
    press_char(&mut app, 'z');
    press_char(&mut app, 'M');
    let workspace = app.tabs.focused_diff_workspace().expect("workspace");
    assert!(
        workspace
            .diff
            .rows()
            .iter()
            .any(|row| matches!(row, ee_diff::AlignedRow::ContextFold { .. }))
    );

    press_char(&mut app, 'z');
    press_char(&mut app, 'a');
    let start = app.tabs.focused_diff_workspace().expect("workspace").cursor_row;
    press_char(&mut app, 'j');
    let after_down = app.tabs.focused_diff_workspace().expect("workspace").cursor_row;
    assert_eq!(after_down, start + 1);
    press_char(&mut app, 'k');
    let after_up = app.tabs.focused_diff_workspace().expect("workspace").cursor_row;
    assert_eq!(after_up, start);

    let before_inline = app.tabs.focused_diff_workspace().expect("workspace").show_inline;
    press_char(&mut app, 'H');
    assert_ne!(app.tabs.focused_diff_workspace().expect("workspace").show_inline, before_inline);
    press_char(&mut app, 'v');
    assert!(!app.tabs.focused_diff_workspace().expect("workspace").side_by_side);
}

#[test]
fn diff_view_whitespace_cycle_rediffs() {
    let (_temp, mut app) = open_diff("let value = 1;\n", "let   value = 1;\n");
    assert_eq!(app.tabs.focused_diff_workspace().expect("workspace").diff.hunks().len(), 1);
    press_char(&mut app, 'w');
    wait_diff_until(&mut app, "IgnoreChanges hides hunk", |app| {
        app.tabs.focused_diff_workspace().is_some_and(|ws| ws.diff.hunks().is_empty())
    });
    press_char(&mut app, 'w');
    wait_diff_until(&mut app, "IgnoreAll hides hunk", |app| {
        app.tabs
            .focused_diff_workspace()
            .is_some_and(|ws| !ws.align_in_flight && ws.diff.hunks().is_empty())
    });
    press_char(&mut app, 'w');
    wait_diff_until(&mut app, "Exact restores hunk", |app| {
        app.tabs
            .focused_diff_workspace()
            .is_some_and(|ws| !ws.align_in_flight && ws.diff.hunks().len() == 1)
    });
}

#[test]
fn diff_view_insert_mode_live_debounced_rediff() {
    let (_temp, mut app) = open_diff("alpha\nbeta\n", "alpha\nbeta\n");
    assert!(app.tabs.focused_diff_workspace().expect("workspace").diff.hunks().is_empty());

    press_char(&mut app, 'i');
    assert_eq!(app.mode, Mode::Insert);
    press_char(&mut app, 'X');
    app.backend
        .pump_until(|state| state.lines.first().is_some_and(|line| line.starts_with('X')))
        .expect("insert applied");
    let live_grid = render_editor_screen(&app, 90, 14);
    assert!(
        live_grid.contains("Xalpha"),
        "insert mode should render live right text:\n{live_grid}"
    );
    press(&mut app, KeyCode::Esc);
    assert_eq!(app.mode, Mode::Diff);

    let t0 = Instant::now();
    app.pump_diff_workspace_at(t0);
    assert!(
        app.tabs.focused_diff_workspace().expect("workspace").diff.hunks().is_empty(),
        "re-diff must wait for the debounce window"
    );
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let _ = app.backend.sync_pending_events();
        app.pump_diff_workspace_at(t0 + DIFF_RE_DIFF_DEBOUNCE + Duration::from_millis(1));
        let done = app
            .tabs
            .focused_diff_workspace()
            .is_some_and(|ws| !ws.align_in_flight && !ws.diff.hunks().is_empty());
        if done {
            break;
        }
        assert!(Instant::now() < deadline, "debounced re-align did not complete");
        std::thread::sleep(Duration::from_millis(2));
    }
    let workspace = app.tabs.focused_diff_workspace().expect("workspace");
    assert_eq!(workspace.diff.right_lines()[0], "Xalpha");
}

#[test]
fn diff_view_search_jumps_to_matching_row() {
    let (_temp, mut app) = open_diff("one\ntwo\nthree\n", "one\ntwo\nthree\nneedle\n");
    press_char(&mut app, '/');
    assert_eq!(app.mode, Mode::Search);
    for ch in "needle".chars() {
        press_char(&mut app, ch);
    }
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.mode, Mode::Diff);
    let workspace = app.tabs.focused_diff_workspace().expect("workspace");
    let selected = workspace.selected_right_line().expect("selected line");
    assert!(workspace.diff.right_lines()[selected].contains("needle"));
}

#[test]
fn diff_view_renders_backend_syntax_foregrounds() {
    let _lock = tree_sitter_test_lock().lock().unwrap();
    let (_temp, app) = open_diff(INITIAL, UPDATED);
    let backend = TestBackend::new(120, 14);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|frame| ui(frame, &app)).unwrap();
    let buffer = terminal.backend().buffer();
    let mut found_left_number = false;
    let mut found_right_number = false;
    let mut found_diff_bg = false;
    // Sidebar takes 30 columns; content spans 90 columns split into 44/1/45.
    let content_x = 30u16;
    let divider_x = content_x + (120 - content_x - 1) / 2;
    for y in 0..14 {
        for x in 0..120 {
            let cell = buffer.cell((x, y)).unwrap();
            if cell.fg == syntax::FG_NUMBER {
                if (content_x..divider_x).contains(&x) {
                    found_left_number = true;
                } else if x > divider_x {
                    found_right_number = true;
                }
            }
            if cell.bg == theme::BG_DIFF_DEL || cell.bg == theme::BG_DIFF_ADD {
                found_diff_bg = true;
            }
        }
    }
    assert!(found_left_number, "left reference view should keep tree-sitter numeric foreground");
    assert!(found_right_number, "right live view should keep tree-sitter numeric foreground");
    assert!(found_diff_bg, "diff view should tint changed lines");
}
