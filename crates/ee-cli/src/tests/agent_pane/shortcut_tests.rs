//! Agents-pane shortcut tests: file picker and thread cycling keys.

use super::*;

#[test]
fn agent_ctrl_p_default_binding_matches_editor_file_picker() {
    let bindings = crate::keymap::bindings();
    assert_eq!(
        bindings.get(&crate::keymap::BindingKey {
            mode: Mode::Agent,
            key: KeyCode::Char('p'),
            modifiers: KeyModifiers::CONTROL,
            prefix: None,
        }),
        Some(&crate::keymap::Action::FilePickerInCurrentDirectory),
    );
}

#[test]
fn agent_ctrl_p_opens_cwd_file_picker_and_enter_switches_to_editor() {
    let (mut app, temp, _fake) = fake_agents_app(base_script());
    open_pane_and_wait_ready(&mut app);
    fs::write(temp.path().join("sample.rs"), "fn main() {}\n").unwrap();

    let _cwd_lock = cwd_test_lock().lock().unwrap();
    let _cwd_guard = CurrentDirGuard::capture();
    std::env::set_current_dir(temp.path()).unwrap();

    press(&mut app, KeyCode::Char('p'), KeyModifiers::CONTROL);
    let picker = app.picker.as_ref().expect("ctrl+p should open the file picker");
    assert_eq!(picker.kind, crate::picker::PickerKind::Files);
    assert_eq!(picker.title, "Files (cwd)");
    assert_eq!(app.mode, Mode::Agent, "picker opens while the agent pane still owns focus");

    type_text(&mut app, "sample.rs");
    press(&mut app, KeyCode::Enter, KeyModifiers::NONE);

    assert!(app.picker.is_none(), "enter closes the picker");
    assert_eq!(app.mode, Mode::Normal, "confirming a file returns focus to the editor");
    assert_eq!(app.agents.layout, AgentPaneLayout::Closed, "full-screen pane closes");
    assert!(
        app.backend.active().path.as_ref().is_some_and(|path| path.ends_with("sample.rs")),
        "the selected file opens in the editor"
    );
    app.shutdown_agents();
}

#[test]
fn agent_ctrl_p_escape_keeps_agent_pane_focus() {
    let (mut app, _temp, _fake) = fake_agents_app(base_script());
    open_pane_and_wait_ready(&mut app);

    press(&mut app, KeyCode::Char('p'), KeyModifiers::CONTROL);
    assert!(app.picker.is_some());
    press(&mut app, KeyCode::Esc, KeyModifiers::NONE);

    assert!(app.picker.is_none());
    assert_eq!(app.mode, Mode::Agent);
    assert_eq!(app.agents.layout, AgentPaneLayout::Full);
    app.shutdown_agents();
}

#[test]
fn agent_thread_cycle_uses_ctrl_angle_brackets_not_ctrl_n_or_p() {
    let (mut app, _temp, _fake) = fake_agents_app(two_session_script());
    open_pane_and_wait_ready(&mut app);
    open_second_thread(&mut app);
    assert_eq!(app.agents.active_thread, Some(1));

    // Ctrl-P now opens the file picker instead of cycling to the previous thread.
    press(&mut app, KeyCode::Char('p'), KeyModifiers::CONTROL);
    assert!(app.picker.is_some());
    assert_eq!(app.agents.active_thread, Some(1));
    press(&mut app, KeyCode::Esc, KeyModifiers::NONE);

    // Ctrl-N is no longer a thread shortcut.
    press(&mut app, KeyCode::Char('n'), KeyModifiers::CONTROL);
    assert_eq!(app.agents.active_thread, Some(1));

    press(&mut app, KeyCode::Char('<'), KeyModifiers::CONTROL);
    assert_eq!(app.agents.active_thread, Some(0));
    press(&mut app, KeyCode::Char('>'), KeyModifiers::CONTROL);
    assert_eq!(app.agents.active_thread, Some(1));

    // Terminals that report the shifted punctuation as `.`/`,` with Shift.
    press(&mut app, KeyCode::Char(','), KeyModifiers::CONTROL | KeyModifiers::SHIFT);
    assert_eq!(app.agents.active_thread, Some(0));
    press(&mut app, KeyCode::Char('.'), KeyModifiers::CONTROL | KeyModifiers::SHIFT);
    assert_eq!(app.agents.active_thread, Some(1));
    app.shutdown_agents();
}
