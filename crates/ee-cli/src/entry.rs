use std::ffi::OsString;
#[cfg(feature = "agents")]
use std::fs::{self, OpenOptions};
use std::io::{self, Stdout, Write};
use std::path::{Path, PathBuf};
#[cfg(feature = "agents")]
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime};

use clap::Parser;
use clap::error::ErrorKind;
use crossterm::event::{
    self, DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture,
    Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, KeyboardEnhancementFlags, MouseEventKind,
    PopKeyboardEnhancementFlags, PushKeyboardEnhancementFlags,
};
use crossterm::execute;
use crossterm::terminal::{
    EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
};
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;

use crate::app;
use crate::app::App;
use crate::args::Cli;
use crate::config;
use crate::dispatch::{self, DispatchOutcome};
use crate::logs;
use crate::picker;
use crate::session;
use crate::ui::{self, ui};
use crate::workspace_trust;
use crate::{INPUT_POLL_TIMEOUT, MAX_INPUT_EVENTS_PER_TICK};

const ARROW_PRESS_BURST_THRESHOLD: usize = 3;
const MOUSE_SCROLL_BURST_THRESHOLD: usize = 4;
const MOUSE_SCROLL_BURST_KEEP: usize = 2;
const BACKEND_REPLY_WAIT_AFTER_INPUT: Duration = Duration::from_millis(4);
const IDLE_POLL_TIMEOUT: Duration = Duration::from_millis(50);
const EXTERNAL_CHANGE_CHECK_INTERVAL: Duration = Duration::from_secs(1);

fn is_nav_motion_key(key: &KeyEvent) -> bool {
    matches!(
        key.code,
        KeyCode::Up
            | KeyCode::Down
            | KeyCode::Left
            | KeyCode::Right
            | KeyCode::PageUp
            | KeyCode::PageDown
    ) && !key.modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SUPER)
}

fn is_hjkl_motion_key(key: &KeyEvent) -> bool {
    matches!(key.code, KeyCode::Char('h' | 'j' | 'k' | 'l'))
        && !key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SUPER)
}

fn is_repeated_motion(event: &Event, include_hjkl: bool) -> bool {
    let Event::Key(key) = event else { return false };
    key.kind == KeyEventKind::Repeat
        && (is_nav_motion_key(key) || (include_hjkl && is_hjkl_motion_key(key)))
}

fn motion_code(event: &Event, include_hjkl: bool) -> Option<KeyCode> {
    let Event::Key(key) = event else { return None };
    let is_motion = is_nav_motion_key(key) || (include_hjkl && is_hjkl_motion_key(key));
    (matches!(key.kind, KeyEventKind::Press | KeyEventKind::Repeat) && is_motion)
        .then_some(key.code)
}

/// Detect held-key motion auto-repeat bursts on terminals that report repeats
/// as `KeyEventKind::Press` (without Kitty `REPORT_EVENT_TYPES`). Short manual
/// taps (`[Up, Down]` or `[Right, Right]`) stay intact.
fn has_motion_press_burst(events: &[Event], include_hjkl: bool) -> bool {
    let mut last_code: Option<KeyCode> = None;
    let mut run = 0usize;
    for event in events {
        match motion_code(event, include_hjkl) {
            Some(code) if Some(code) == last_code => {
                run += 1;
                if run >= ARROW_PRESS_BURST_THRESHOLD {
                    return true;
                }
            }
            Some(code) => {
                last_code = Some(code);
                run = 1;
            }
            None => {
                last_code = None;
                run = 0;
            }
        }
    }
    false
}

fn mouse_scroll_dir(event: &Event) -> Option<bool> {
    let Event::Mouse(mouse) = event else { return None };
    match mouse.kind {
        MouseEventKind::ScrollUp => Some(true),
        MouseEventKind::ScrollDown => Some(false),
        _ => None,
    }
}

/// Collapse trackpad/wheel scroll bursts (4+ scroll events in a single poll
/// tick) down to at most `MOUSE_SCROLL_BURST_KEEP` events in the final
/// direction so rapid wheel flicks stay responsive without queuing dozens of
/// stale renders.
fn coalesce_mouse_scroll_events(events: Vec<Event>) -> Vec<Event> {
    let scroll_count = events.iter().filter(|ev| mouse_scroll_dir(ev).is_some()).count();
    if scroll_count < MOUSE_SCROLL_BURST_THRESHOLD {
        return events;
    }
    let last_dir = events.iter().rev().find_map(mouse_scroll_dir);
    let mut kept_tail = 0usize;
    let mut keep_flags = vec![true; events.len()];
    for (idx, event) in events.iter().enumerate().rev() {
        if let Some(dir) = mouse_scroll_dir(event) {
            if Some(dir) == last_dir && kept_tail < MOUSE_SCROLL_BURST_KEEP {
                kept_tail += 1;
            } else {
                keep_flags[idx] = false;
            }
        }
    }
    events.into_iter().zip(keep_flags).filter_map(|(ev, keep)| keep.then_some(ev)).collect()
}

#[cfg(test)]
pub(crate) fn coalesce_input_events(events: Vec<Event>) -> Vec<Event> {
    coalesce_input_events_for_mode(events, false)
}

/// Coalesce stale repeated navigation keys (arrows, PageUp/PageDown, and
/// optionally Normal-mode `h/j/k/l` when the batch contains only motion keys)
/// plus high-frequency mouse wheel bursts.
pub(crate) fn coalesce_input_events_for_mode(
    events: Vec<Event>,
    coalesce_hjkl: bool,
) -> Vec<Event> {
    let events = coalesce_mouse_scroll_events(events);
    // Only include `h/j/k/l` when every key event in the batch is a pure
    // motion key AND at least one explicit `KeyEventKind::Repeat` is present.
    // Deliberate `Press` runs (e.g. `jjjj` or scripted `b"j".repeat(n)`) must
    // never be dropped.
    let include_hjkl = coalesce_hjkl
        && events.iter().all(|ev| match ev {
            Event::Key(key) => is_nav_motion_key(key) || is_hjkl_motion_key(key),
            _ => true,
        })
        && events.iter().any(|ev| is_repeated_motion(ev, true));

    let has_nav_burst = events.iter().any(|ev| is_repeated_motion(ev, false))
        || has_motion_press_burst(&events, false);
    if !include_hjkl && !has_nav_burst {
        return events;
    }

    let last_motion = events.iter().rposition(|event| {
        matches!(
            event,
            Event::Key(key) if is_nav_motion_key(key) || (include_hjkl && is_hjkl_motion_key(key))
        )
    });

    events
        .into_iter()
        .enumerate()
        .filter_map(|(idx, event)| {
            let is_stale_motion = matches!(
                &event,
                Event::Key(key) if is_nav_motion_key(key) || (include_hjkl && is_hjkl_motion_key(key))
            ) && Some(idx) != last_motion;
            (!is_stale_motion).then_some(event)
        })
        .collect()
}

fn can_coalesce_normal_hjkl(app: &App) -> bool {
    app.mode == app::Mode::Normal
        && app.macro_register.is_none()
        && !app.quickfix_focused
        && !app.location_list_focused
        && app.input_state.pending_operator.is_none()
        && app.input_state.pending_find.is_none()
        && app.input_state.prefix.is_none()
        && app.input_state.count_digits.is_empty()
        && !app.input_state.awaiting_register
        && !app.input_state.awaiting_register_insert
        && !app.input_state.awaiting_mark_set
        && app.input_state.awaiting_mark_jump.is_none()
        && !app.input_state.awaiting_macro_record
        && !app.input_state.awaiting_macro_replay
        && !app.input_state.awaiting_window_cmd
        && !app.input_state.awaiting_replace_char
}

fn has_live_background_ui(app: &App) -> bool {
    if app.startup_deferred_work_pending
        || app.picker.is_some()
        || app.tabs.focused_kind() != crate::app::TabKind::Editor
        || app.backend.active().pending_vlf_tail_jump
        || app.backend.active().pending_line_request
    {
        return true;
    }
    #[cfg(feature = "agents")]
    if app.agents_layout() != crate::app::AgentPaneLayout::Closed {
        return true;
    }
    false
}

#[derive(Debug, Clone)]
pub(crate) struct StartupLaunch {
    initial_path: Option<PathBuf>,
    additional_paths: Vec<PathBuf>,
    picker_root: Option<PathBuf>,
}
// ── Panic hook ────────────────────────────────────────────────────────────────

/// Install a panic hook that restores the terminal to a sane state before
/// printing the panic message. Without this a panic in raw/alternate-screen
/// mode leaves the terminal unusable.
fn install_panic_hook() {
    let original = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let _ = disable_raw_mode();
        let _ = execute!(
            io::stderr(),
            DisableBracketedPaste,
            DisableMouseCapture,
            PopKeyboardEnhancementFlags,
            LeaveAlternateScreen
        );
        let _ = logs::append_editor_log_line(&format!("panic: {info}"));
        original(info);
    }));
}
pub(crate) fn resolve_startup_launch(files: &[PathBuf]) -> io::Result<StartupLaunch> {
    let Some(first) = files.first().cloned() else {
        return Ok(StartupLaunch {
            initial_path: None,
            additional_paths: Vec::new(),
            picker_root: None,
        });
    };

    if first.is_dir() {
        let picker_root = std::fs::canonicalize(&first)?;
        std::env::set_current_dir(&picker_root)?;
        return Ok(StartupLaunch {
            initial_path: None,
            additional_paths: files.iter().skip(1).cloned().collect(),
            picker_root: Some(picker_root),
        });
    }

    Ok(StartupLaunch {
        initial_path: Some(first),
        additional_paths: files.iter().skip(1).cloned().collect(),
        picker_root: None,
    })
}

pub(crate) fn build_startup_app(launch: StartupLaunch) -> io::Result<(App, Vec<PathBuf>)> {
    let mut app = App::from_path(launch.initial_path)?;
    if let Some(picker_root) = launch.picker_root {
        app.open_picker(picker::PickerState::new_files(picker_root));
    }
    Ok((app, launch.additional_paths))
}

// ── Editor entry point ────────────────────────────────────────────────────────

/// Runs the CLI and converts a failed result into one friendly stderr line and
/// a nonzero exit status. Errors raised inside a subcommand are already
/// rendered by that handler; this covers failures returned through `run_cli`.
pub fn run_cli_checked() -> std::process::ExitCode {
    match run_cli() {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{}", crate::render_cli_error(&error));
            std::process::ExitCode::FAILURE
        }
    }
}

/// Parse CLI arguments, returning clap's error and an optional CWD collision tip.
///
/// The tip only fires after clap has already rejected a bare subcommand that
/// requires nested arguments, never during normal argument resolution.
pub(crate) fn parse_cli_with_collision_tip(
    args: &[OsString],
    cwd: &Path,
) -> Result<Cli, (clap::Error, Option<String>)> {
    match Cli::try_parse_from(args) {
        Ok(cli) => Ok(cli),
        Err(error) => {
            let tip = collision_tip(&error, args, cwd);
            Err((error, tip))
        }
    }
}

fn collision_tip(error: &clap::Error, args: &[OsString], cwd: &Path) -> Option<String> {
    if !matches!(
        error.kind(),
        ErrorKind::DisplayHelpOnMissingArgumentOrSubcommand | ErrorKind::MissingSubcommand
    ) {
        return None;
    }
    if args.len() != 2 {
        return None;
    }
    let name = args[1].to_string_lossy();
    if !cwd.join(Path::new(&args[1])).exists() {
        return None;
    }
    Some(format!(
        "tip: './{name}' exists here — open it in the editor with 'ee ./{name}' or 'ee -- {name}'"
    ))
}

pub fn run_cli() -> io::Result<()> {
    let args: Vec<OsString> = std::env::args_os().collect();
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let mut cli = match parse_cli_with_collision_tip(&args, &cwd) {
        Ok(cli) => cli,
        Err((error, Some(tip))) => {
            let _ = error.print();
            eprintln!("{tip}");
            std::process::exit(error.exit_code());
        }
        Err((error, None)) => error.exit(),
    };
    let command = cli.command.take();

    // Apply --working-dir before any file or utility command resolution.
    if let Some(ref dir) = cli.working_dir {
        std::env::set_current_dir(dir).map_err(|e| {
            io::Error::new(e.kind(), format!("cannot change directory to {dir:?}: {e}"))
        })?;
    }

    // One process-wide override so every `load_config` call (editor startup,
    // serve, agent/MCP commands, config show) honors the same explicit file.
    config::set_config_override(cli.config.as_deref())
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error))?;

    // Hidden proxy mode: `ee --mcp-proxy` speaks the standard MCP revisions
    // over stdio on behalf of the editor's proxy listener (agents feature).
    // The socket path and token arrive through the environment set by the
    // forwarded
    // `mcpServers` config.
    #[cfg(feature = "agents")]
    if cli.mcp_proxy {
        let socket = std::env::var("EE_MCP_PROXY_SOCKET").map_err(|_| {
            io::Error::new(io::ErrorKind::InvalidInput, "EE_MCP_PROXY_SOCKET is not set")
        })?;
        let token = std::env::var("EE_MCP_PROXY_TOKEN").map_err(|_| {
            io::Error::new(io::ErrorKind::InvalidInput, "EE_MCP_PROXY_TOKEN is not set")
        })?;
        return app::agents_mcp::run_proxy_stdio(PathBuf::from(socket), token);
    }

    let launch_agent_shell = match dispatch::run(&cli, command)? {
        DispatchOutcome::Exit => return Ok(()),
        DispatchOutcome::LaunchEditor { open_agent_shell } => open_agent_shell,
        DispatchOutcome::Diff(args) => return crate::diff_cli::run(args),
        DispatchOutcome::Merge(args) => return crate::merge_cli::run(args),
    };

    install_panic_hook();
    let _ = logs::append_editor_log_line("ee startup");

    // Atomic flag set by SIGTERM and SIGINT handlers so the main loop can
    // exit cleanly instead of being killed mid-draw.
    let shutdown = Arc::new(AtomicBool::new(false));
    signal_hook::flag::register(signal_hook::consts::SIGTERM, Arc::clone(&shutdown))
        .map_err(io::Error::other)?;
    signal_hook::flag::register(signal_hook::consts::SIGINT, Arc::clone(&shutdown))
        .map_err(io::Error::other)?;

    let saved_session = if cli.restore_session && cli.files.is_empty() {
        match session::SessionState::load() {
            Ok(state) => state,
            Err(err) => {
                eprintln!("ee: warning: failed to load session: {err}");
                None
            }
        }
    } else {
        None
    };
    let launch = resolve_startup_launch(&cli.files)?;
    let (mut app, additional_paths) = build_startup_app(launch)?;

    if let Some(state) = saved_session.as_ref()
        && let Err(err) = state.restore(&mut app)
    {
        eprintln!("ee: warning: failed to restore session: {err}");
    }

    // Workspace trust is decided inline by the agents pane: startup never
    // blocks on stdin. Evaluate it before opening the pane so `ee -a` / `ee
    // agent` sees the undecided state and routes through the inline [y]es /
    // [n]o / [s]ession gate instead of starting a gated session first.
    match workspace_trust::startup_trust_notice(&app.config, &app.current_workspace_root()) {
        Ok(Some(notice)) => {
            app.agents.workspace_trust_undecided = true;
            app.backend.status_message = Some(notice.clone());
            app.agents.startup_trust_notice = Some(notice);
        }
        Ok(None) => {}
        Err(err) => eprintln!("ee: warning: {err}"),
    }

    if launch_agent_shell {
        app.open_agents_shell();
    }

    // Open any additional files as extra buffers.
    for path in additional_paths {
        let _ = app.backend.open_buffer(Some(path));
    }

    // The prompt may have just recorded a decision, and the editor core was
    // built before it ran. Push the effective decision so workspace plugins
    // and runtime grammar overrides apply in this session, not only after the
    // first agent-pane pump. This sync is not agent-gated: plugins and grammar
    // overrides exist in every build.
    {
        let root = app.current_workspace_root();
        let trusted = workspace_trust::runtime_workspace_trusted(Some(&root));
        if let Err(error) = app.backend.set_workspace_trust(trusted, Some(root)) {
            eprintln!("ee: warning: workspace trust update failed: {error}");
        }
        if let Err(error) = crate::config::configure_runtime_loader_for_file(
            app.backend.active().path.as_deref(),
            trusted,
        ) {
            eprintln!("ee: warning: runtime grammar trust update failed: {error}");
        }
    }

    run(&mut app, shutdown, true)?;
    if app.exit_code != 0 {
        std::process::exit(app.exit_code);
    }
    Ok(())
}

/// Runs a pre-configured app (standalone `ee diff` / `ee merge`) in the TUI
/// without persisting the interactive editor session.
pub(crate) fn run_command_tui(mut app: App) -> io::Result<()> {
    install_panic_hook();
    let _ = logs::append_editor_log_line("ee tool startup");
    let shutdown = Arc::new(AtomicBool::new(false));
    signal_hook::flag::register(signal_hook::consts::SIGTERM, Arc::clone(&shutdown))
        .map_err(io::Error::other)?;
    signal_hook::flag::register(signal_hook::consts::SIGINT, Arc::clone(&shutdown))
        .map_err(io::Error::other)?;
    run(&mut app, shutdown, false)?;
    if app.exit_code != 0 {
        std::process::exit(app.exit_code);
    }
    Ok(())
}

fn run(app: &mut App, shutdown: Arc<AtomicBool>, persist_session: bool) -> io::Result<()> {
    enable_raw_mode()?;
    // Keep process stderr out of the alternate screen: warnings, panics, and
    // stray diagnostics land in the editor log and are restored on exit.
    #[cfg(unix)]
    let _stderr_log = logs::redirect_tui_stderr();
    let mut stdout = io::stdout();
    execute!(
        stdout,
        EnterAlternateScreen,
        EnableMouseCapture,
        EnableBracketedPaste,
        // Ask for kitty-style CSI-u key encoding so modified keys (notably
        // Ctrl+Enter in the prompt editor) arrive as distinct key events.
        // Terminals without support silently ignore the request and keep
        // legacy encoding, where Ctrl+Enter is indistinguishable from Enter.
        PushKeyboardEnhancementFlags(KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES)
    )?;
    let mut terminal = Terminal::new(CrosstermBackend::new(stdout))?;
    terminal.clear()?;

    let result = run_app(&mut terminal, app, shutdown);

    if persist_session && let Err(err) = session::SessionState::save(app) {
        eprintln!("ee: warning: failed to save session: {err}");
        let _ = logs::append_editor_log_line(&format!("warning: failed to save session: {err}"));
    }

    disable_raw_mode()?;
    execute!(
        terminal.backend_mut(),
        DisableBracketedPaste,
        DisableMouseCapture,
        PopKeyboardEnhancementFlags,
        LeaveAlternateScreen
    )?;
    terminal.show_cursor()?;

    // Stop the clipboard worker last, after the terminal is restored: with
    // `clipboard_wait_on_exit` the worker re-asserts the last value and can
    // block for its bounded window, and that must not freeze the alternate
    // screen. Dropping the `arboard` handle here also runs its clipboard-manager
    // handover, which is what saves the selection on X11.
    app.registers.clipboard().shutdown();

    if let Err(err) = &result {
        let _ = logs::append_editor_log_line(&format!("io error: {err}"));
    } else {
        let _ = logs::append_editor_log_line("ee shutdown");
    }
    result
}

#[cfg(feature = "agents")]
fn external_editor_command() -> Result<String, String> {
    let value = std::env::var("VISUAL")
        .ok()
        .or_else(|| std::env::var("EDITOR").ok())
        .ok_or_else(|| String::from("set VISUAL or EDITOR to a single executable name"))?;
    let command = value.trim();
    if command.is_empty()
        || command.chars().any(char::is_whitespace)
        || command.contains([';', '|', '&', '>', '<', '`', '$'])
    {
        return Err(String::from(
            "VISUAL/EDITOR must be one executable name without shell arguments",
        ));
    }
    Ok(command.to_string())
}

#[cfg(feature = "agents")]
fn external_draft_path() -> PathBuf {
    let nonce = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or_default();
    std::env::temp_dir().join(format!("ee-agent-draft-{}-{nonce}.md", std::process::id()))
}

/// Runs user-configured external editor only while EE TUI has released its
/// foreground terminal. No shell is involved; return text remains local until
/// user explicitly submits composer.
#[cfg(feature = "agents")]
fn edit_agent_draft_externally(
    terminal: &mut Terminal<CrosstermBackend<Stdout>>,
    draft: &str,
) -> Result<String, String> {
    const MAX_DRAFT_EDITOR_BYTES: usize = 256 * 1024;
    if draft.len() > MAX_DRAFT_EDITOR_BYTES {
        return Err(format!(
            "draft exceeds external-editor limit ({MAX_DRAFT_EDITOR_BYTES} bytes)"
        ));
    }
    let command = external_editor_command()?;
    let path = external_draft_path();
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    let mut file = options
        .open(&path)
        .map_err(|error| format!("cannot create private draft file: {error}"))?;
    if let Err(error) = file.write_all(draft.as_bytes()) {
        let _ = fs::remove_file(&path);
        return Err(format!("cannot write private draft file: {error}"));
    }
    if let Err(error) = file.sync_all() {
        let _ = fs::remove_file(&path);
        return Err(format!("cannot prepare private draft file: {error}"));
    }
    drop(file);

    let suspend = (|| -> io::Result<()> {
        terminal.show_cursor()?;
        disable_raw_mode()?;
        execute!(
            terminal.backend_mut(),
            DisableBracketedPaste,
            DisableMouseCapture,
            PopKeyboardEnhancementFlags,
            LeaveAlternateScreen
        )?;
        Ok(())
    })();
    if let Err(error) = suspend {
        // Best-effort restore even when halfway through terminal suspension.
        let _ = execute!(
            terminal.backend_mut(),
            EnterAlternateScreen,
            EnableMouseCapture,
            EnableBracketedPaste,
            PushKeyboardEnhancementFlags(KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES)
        );
        let _ = enable_raw_mode();
        let _ = terminal.clear();
        let _ = fs::remove_file(&path);
        return Err(format!("cannot release terminal for editor: {error}"));
    }

    let editor_result = Command::new(&command).arg(&path).status();
    let content_result = match &editor_result {
        Ok(status) if status.success() => fs::read(&path)
            .map_err(|error| format!("cannot read edited draft: {error}"))
            .and_then(|bytes| {
                if bytes.len() > MAX_DRAFT_EDITOR_BYTES {
                    Err(format!("edited draft exceeds limit ({MAX_DRAFT_EDITOR_BYTES} bytes)"))
                } else {
                    String::from_utf8(bytes)
                        .map_err(|_| String::from("edited draft is not valid UTF-8"))
                }
            }),
        Ok(status) => Err(format!("external editor exited with {status}")),
        Err(error) => Err(format!("cannot launch `{command}`: {error}")),
    };
    let _ = fs::remove_file(&path);

    let restore = (|| -> io::Result<()> {
        execute!(
            terminal.backend_mut(),
            EnterAlternateScreen,
            EnableMouseCapture,
            EnableBracketedPaste,
            PushKeyboardEnhancementFlags(KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES)
        )?;
        enable_raw_mode()?;
        terminal.clear()?;
        Ok(())
    })();
    if let Err(error) = restore {
        return Err(format!("external editor finished, but terminal restore failed: {error}"));
    }
    content_result
}

fn run_app(
    terminal: &mut Terminal<CrosstermBackend<Stdout>>,
    app: &mut App,
    shutdown: Arc<AtomicBool>,
) -> io::Result<()> {
    // Report the initial size so the backend can word-wrap at the real width
    // (core wraps at width 0 = every word on its own line).
    if let Ok(size) = terminal.size() {
        app.last_terminal_size = (size.width as usize, size.height as usize);
        app.sync_backend_viewport_size();
    }
    let mut needs_redraw = true;
    let mut last_drawn_size = (0u16, 0u16);
    let mut last_toast_visible = false;
    let mut last_status_message: Option<String> = None;
    let mut last_key_hint_visible = false;
    let mut last_external_check = Instant::now() - EXTERNAL_CHANGE_CHECK_INTERVAL;

    while !app.should_quit && !shutdown.load(Ordering::Relaxed) {
        if app.backend.drain_events_counted()? > 0 {
            needs_redraw = true;
        }
        app.handle_pending_ui_actions();
        // Pump agents host events into the pane state (feature `agents`).
        #[cfg(feature = "agents")]
        app.pump_agents();
        app.expire_key_sequence_if_idle();
        // Dispatch pending location results (definition, references, …) to the
        // quickfix list before drawing so the panel opens in the same frame.
        app.handle_pending_locations();
        // Dispatch pending symbol results (document/workspace symbols) to picker.
        app.handle_pending_symbols();
        app.pump_picker_background();
        if !app.startup_deferred_work_pending && app.input_idle_for(Duration::from_millis(250)) {
            app.refresh_source_control();
        }
        // Periodically check for external file changes (1 Hz instead of 60 Hz).
        if last_external_check.elapsed() >= EXTERNAL_CHANGE_CHECK_INTERVAL {
            last_external_check = Instant::now();
            if app.backend.check_external_changes() {
                needs_redraw = true;
                for buf in app.backend.all_bufs() {
                    if buf.externally_modified {
                        let title = buf.title();
                        app.backend.status_message = Some(format!(
                            "'{title}' changed on disk — use :e! to reload or continue editing"
                        ));
                        // Only show one warning per check; the flag stays set until reload.
                        break;
                    }
                }
            }
        }
        // Write crash-recovery artifacts every ~30 s for modified buffers.
        app.write_recovery_if_due();

        let edits_before = app.backend.sent_edit_count();
        let poll_timeout =
            if needs_redraw || has_live_background_ui(app) || app.toast_message().is_some() {
                INPUT_POLL_TIMEOUT
            } else {
                IDLE_POLL_TIMEOUT
            };
        if event::poll(poll_timeout)? {
            let mut events = Vec::new();
            loop {
                events.push(event::read()?);
                if app.should_quit
                    || shutdown.load(Ordering::Relaxed)
                    || events.len() >= MAX_INPUT_EVENTS_PER_TICK
                    || !event::poll(Duration::ZERO)?
                {
                    break;
                }
            }
            if !events.is_empty() {
                needs_redraw = true;
            }

            let coalesce_hjkl = can_coalesce_normal_hjkl(app);
            for event in coalesce_input_events_for_mode(events, coalesce_hjkl) {
                match event {
                    // SIGWINCH arrives as Event::Resize from crossterm; force a
                    // full redraw and keep the backend wrap width and editable
                    // terminal attach viewport in sync.
                    Event::Resize(cols, rows) => {
                        app.handle_terminal_resize(cols, rows);
                        terminal.clear()?;
                    }
                    ev => app.handle_event(ev),
                }
                if app.should_quit || shutdown.load(Ordering::Relaxed) {
                    break;
                }
            }
        }

        // Interactive external editor must run in terminal-owning loop, after
        // all input dispatch but before next draw. It never submits prompt.
        #[cfg(feature = "agents")]
        if let Some(request) = app.take_agent_external_editor_request() {
            let result = edit_agent_draft_externally(terminal, &request.draft);
            app.apply_agent_external_editor_result(request, result);
            terminal.clear()?;
            needs_redraw = true;
        }

        // Apply backend responses from just-handled input before drawing. When
        // this tick dispatched edits to xi-core, wait briefly for the reply so
        // cursor motion lands in the same frame instead of waiting another poll
        // interval.
        let drained_after = if app.backend.sent_edit_count() != edits_before {
            app.backend.drain_events_waiting_counted(BACKEND_REPLY_WAIT_AFTER_INPUT)?
        } else {
            app.backend.drain_events_counted()?
        };
        if drained_after > 0 {
            needs_redraw = true;
        }
        app.pump_diff_workspace();
        app.pump_merge_workspace();
        // Complete deferred saves after format/code-action results settled.
        app.pump_format_on_save();
        // Surface any clipboard failure the worker reported this frame.
        app.poll_clipboard_status();
        app.sync_status_toast();

        let size = terminal.size()?;
        if (size.width, size.height) != last_drawn_size {
            needs_redraw = true;
        }
        let toast_visible = app.toast_message().is_some();
        let key_hint_visible = app.active_key_hint_entries().is_some();
        if toast_visible != last_toast_visible
            || key_hint_visible != last_key_hint_visible
            || app.backend.status_message != last_status_message
            || app.redraw_requested
            || has_live_background_ui(app)
        {
            needs_redraw = true;
        }

        if !needs_redraw {
            continue;
        }

        if app.redraw_requested {
            terminal.clear()?;
            app.redraw_requested = false;
        }

        if size.width > 0 && size.height > 0 {
            app.last_terminal_size = (size.width as usize, size.height as usize);
        }
        let term_rect =
            ratatui::layout::Rect { x: 0, y: 0, width: size.width, height: size.height };
        let editor_height = ui::compute_editor_height(term_rect, app);
        let editor_width = ui::compute_editor_width(term_rect, app);
        app.last_editor_width = editor_width;
        app.last_editor_height = editor_height;
        // Keep the backend wrap width at the real text width (word wrap uses
        // the viewport size reported via `resize`).  Deduped: only sends when
        // the width actually changed.
        if app.config.wrap_lines {
            app.sync_backend_viewport_size();
        }
        if app.tabs.focused_kind() != crate::app::TabKind::Diff
            && app.tabs.focused_kind() != crate::app::TabKind::Merge
        {
            app.scroll_into_view(editor_height, editor_width);
            let active = app.backend.active();
            let viewport_range = app.folds.line_range_for_rendered_rows(
                active.id,
                app.viewport.top_line,
                editor_height,
                active.line_count(),
            );
            if active.is_vlf {
                if !active.pending_vlf_tail_jump {
                    let total = active.line_count();
                    let guard_margin = (editor_height / 2).max(1);
                    let guard_start = viewport_range.0.saturating_sub(guard_margin);
                    let guard_end = viewport_range.1.saturating_add(guard_margin).min(total);
                    let window_covers_guard = active.last_scroll.is_some()
                        && (guard_start..guard_end).all(|li| {
                            matches!(active.line_slot(li), Some(crate::backend::LineSlot::Known(_)))
                        });
                    if !window_covers_guard {
                        let overscan = editor_height.max(1);
                        let fetch_start = viewport_range.0.saturating_sub(overscan);
                        let fetch_end =
                            viewport_range.1.saturating_add(overscan).min(total).max(fetch_start);
                        let prev_scroll = active.last_scroll;
                        app.backend.notify_scroll(fetch_start, fetch_end)?;
                        if prev_scroll != app.backend.active().last_scroll {
                            app.backend
                                .drain_events_waiting_counted(BACKEND_REPLY_WAIT_AFTER_INPUT)?;
                        }
                    }
                }
            } else {
                app.backend.notify_scroll(viewport_range.0, viewport_range.1)?;
            }
        }

        terminal.draw(|frame| ui(frame, app))?;
        app.render_metrics.record_render();
        last_drawn_size = (size.width, size.height);
        last_toast_visible = app.toast_message().is_some();
        last_status_message = app.backend.status_message.clone();
        last_key_hint_visible = app.active_key_hint_entries().is_some();
        needs_redraw = false;

        if app.startup_deferred_work_pending {
            app.startup_deferred_work_pending = false;
            app.refresh_source_control();
            needs_redraw = true;
        }
    }

    // Phase 7 shutdown orchestration: cancel agent turns, resolve pending
    // approvals/elicitations, kill agent terminals, stop MCP servers and
    // agent subprocesses before the process exits.
    #[cfg(feature = "agents")]
    app.shutdown_agents();
    Ok(())
}
