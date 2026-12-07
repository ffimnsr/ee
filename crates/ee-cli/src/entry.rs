#[cfg(feature = "agents")]
use std::fs::{self, OpenOptions};
use std::io::{self, Stdout, Write};
use std::path::PathBuf;
#[cfg(feature = "agents")]
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime};

use clap::Parser;
use crossterm::event::{
    self, DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture,
    Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, KeyboardEnhancementFlags,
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
use crate::config;
use crate::logs;
use crate::picker;
use crate::session;
use crate::ui::{self, ui};
use crate::workspace_trust;
use crate::{INPUT_POLL_TIMEOUT, MAX_INPUT_EVENTS_PER_TICK};
#[cfg(feature = "agents")]
use crate::{harness_cmd, mcp_cmd, serve_cmd};

fn is_repeated_arrow_motion(event: &Event) -> bool {
    let Event::Key(key) = event else { return false };
    key.kind == KeyEventKind::Repeat && is_arrow_motion_key(key)
}

fn is_arrow_motion_key(key: &KeyEvent) -> bool {
    matches!(key.code, KeyCode::Up | KeyCode::Down | KeyCode::Left | KeyCode::Right)
        && !key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SUPER)
}

pub(crate) fn coalesce_input_events(events: Vec<Event>) -> Vec<Event> {
    if !events.iter().any(is_repeated_arrow_motion) {
        return events;
    }

    let last_arrow_motion = events
        .iter()
        .rposition(|event| matches!(event, Event::Key(key) if is_arrow_motion_key(key)));

    events
        .into_iter()
        .enumerate()
        .filter_map(|(idx, event)| {
            let is_stale_arrow = matches!(&event, Event::Key(key) if is_arrow_motion_key(key))
                && Some(idx) != last_arrow_motion;
            (!is_stale_arrow).then_some(event)
        })
        .collect()
}
use crate::args::{
    AgentCommands, AgentSessionsCommands, Cli, Commands, ConfigCommands, ConfigSetupCommands,
    DoCommands, FileCommands, LanguageCommands, McpTrustCommands, PluginCommands, RuntimeCommands,
    SchemaCommands, TrustCommands, WorkspaceTrustCommands,
};
use crate::config_cmd::{
    cmd_config_get, cmd_config_init, cmd_config_set, cmd_config_setup_agent, cmd_config_setup_mcp,
    cmd_config_show,
};
use crate::doctor::cmd_doctor;
use crate::file_cmd::{cmd_file_head, cmd_file_line_check, cmd_file_tail};
use crate::language_cmd::cmd_language_list;
use crate::plugins_cmd::{cmd_plugins_list, cmd_plugins_schema, cmd_plugins_validate};
use crate::runtime_cmd::{
    cmd_runtime, cmd_runtime_build, cmd_runtime_fetch, cmd_runtime_install, cmd_runtime_languages,
};
use crate::schema_cmd::{cmd_completions, cmd_schema_check, cmd_schema_generate, cmd_validate};
use crate::secrets_cmd::cmd_secrets;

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

pub fn run_cli() -> io::Result<()> {
    let cli = Cli::parse();
    let launch_agent_shell = matches!(
        &cli.command,
        Some(Commands::Do { command: DoCommands::Agent { command: AgentCommands::Shell } })
    );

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

    // Handle subcommands that don't launch the editor.
    match cli.command {
        Some(Commands::Do { command }) => {
            match command {
                DoCommands::Doctor => cmd_doctor(cli.config.as_ref()),
                DoCommands::Config { command } => match command {
                    ConfigCommands::Setup {
                        command: ConfigSetupCommands::Agent { user, local },
                    } => cmd_config_setup_agent(user || !local),
                    ConfigCommands::Setup { command: ConfigSetupCommands::Mcp { user, local } } => {
                        cmd_config_setup_mcp(user || !local)
                    }
                    ConfigCommands::Init { global } => cmd_config_init(if global {
                        config::ConfigScope::Global
                    } else {
                        config::ConfigScope::Local
                    }),
                    ConfigCommands::Show => cmd_config_show(),
                    ConfigCommands::Get { scope, key } => cmd_config_get(scope.scope(), &key),
                    ConfigCommands::Set { scope, key, value } => {
                        cmd_config_set(scope.scope(), &key, &value)
                    }
                },
                DoCommands::Agent { command: AgentCommands::Shell } => {}
                DoCommands::Agent { command: AgentCommands::Setup { user, local } } => {
                    println!(
                        "`ee do agent setup` is an alias of `ee do config setup agent`; \
                         interactive wizards live under `ee do config setup`"
                    );
                    cmd_config_setup_agent(user || !local)
                }
                DoCommands::Agent {
                    command:
                        AgentCommands::Serve {
                            stdio,
                            listen,
                            token_file,
                            static_dir,
                            static_file,
                            allow_remote,
                            allow_roots,
                            permission_mode,
                            audit_log,
                            session_log_dir,
                            headless_elicitation,
                        },
                } => {
                    #[cfg(feature = "agents")]
                    {
                        serve_cmd::run(serve_cmd::ServeOptions {
                            stdio,
                            listen,
                            token_file,
                            static_dir,
                            static_file,
                            allow_remote,
                            allow_roots,
                            permission_mode,
                            audit_log,
                            session_log_dir,
                            headless_elicitation,
                        })
                        .map_err(|error| {
                            io::Error::new(error.kind(), format!("agent serve ({error})"))
                        })?;
                    }
                    #[cfg(not(feature = "agents"))]
                    {
                        let _ = (
                            stdio,
                            listen,
                            token_file,
                            static_dir,
                            static_file,
                            allow_remote,
                            allow_roots,
                            permission_mode,
                            audit_log,
                            session_log_dir,
                            headless_elicitation,
                        );
                        eprintln!(
                            "error: agents feature is disabled in this build (rebuild ee with `--features agents`)"
                        );
                        std::process::exit(1);
                    }
                }
                DoCommands::Agent { command: AgentCommands::Memory { command } } => {
                    #[cfg(feature = "agents")]
                    {
                        crate::agent_memory_cmd::run(command)
                            .map_err(|error| io::Error::other(format!("agent memory ({error})")))?;
                    }
                    #[cfg(not(feature = "agents"))]
                    {
                        let _ = command;
                        eprintln!(
                            "error: agents feature is disabled in this build (rebuild ee with `--features agents`)"
                        );
                        std::process::exit(1);
                    }
                }
                DoCommands::Agent { command: AgentCommands::Sessions { command } } => match command
                {
                    AgentSessionsCommands::List(args) => {
                        crate::agent_sessions_cmd::list(&args).map_err(|error| {
                            io::Error::new(error.kind(), format!("agent sessions list ({error})"))
                        })?;
                    }
                    AgentSessionsCommands::Inspect(args) => {
                        crate::agent_sessions_cmd::inspect(&args).map_err(|error| {
                            io::Error::new(
                                error.kind(),
                                format!("agent sessions inspect ({error})"),
                            )
                        })?;
                    }
                    AgentSessionsCommands::Export(args) => {
                        crate::agent_sessions_cmd::export(&args).map_err(|error| {
                            io::Error::new(error.kind(), format!("agent sessions export ({error})"))
                        })?;
                    }
                    AgentSessionsCommands::Delete(args) => {
                        crate::agent_sessions_cmd::delete(&args).map_err(|error| {
                            io::Error::new(error.kind(), format!("agent sessions delete ({error})"))
                        })?;
                    }
                    AgentSessionsCommands::Prune(args) => {
                        crate::agent_sessions_cmd::prune(&args).map_err(|error| {
                            io::Error::new(error.kind(), format!("agent sessions prune ({error})"))
                        })?;
                    }
                },
                DoCommands::Agent {
                    command:
                        AgentCommands::ServeMcp {
                            allow_roots,
                            permission_mode,
                            audit_log,
                            session_log_dir,
                            headless_elicitation,
                        },
                } => {
                    #[cfg(feature = "agents")]
                    {
                        mcp_cmd::run(
                            allow_roots,
                            permission_mode,
                            audit_log,
                            session_log_dir,
                            headless_elicitation,
                        )
                        .map_err(|error| {
                            io::Error::new(error.kind(), format!("agent serve-mcp ({error})"))
                        })?;
                    }
                    #[cfg(not(feature = "agents"))]
                    {
                        let _ = (
                            allow_roots,
                            permission_mode,
                            audit_log,
                            session_log_dir,
                            headless_elicitation,
                        );
                        eprintln!(
                            "error: agents feature is disabled in this build (rebuild ee with `--features agents`)"
                        );
                        std::process::exit(1);
                    }
                }
                DoCommands::Agent { command: AgentCommands::Mcp { command } } => {
                    #[cfg(feature = "agents")]
                    {
                        crate::mcp_manage_cmd::run(command)?;
                    }
                    #[cfg(not(feature = "agents"))]
                    {
                        let _ = command;
                        eprintln!(
                            "error: agents feature is disabled in this build (rebuild ee with `--features agents`)"
                        );
                        std::process::exit(1);
                    }
                }
                DoCommands::Agent { command: AgentCommands::Harness { command } } => {
                    #[cfg(feature = "agents")]
                    {
                        harness_cmd::run(command)?;
                    }
                    #[cfg(not(feature = "agents"))]
                    {
                        let _ = command;
                        eprintln!(
                            "error: agents feature is disabled in this build (rebuild ee with `--features agents`)"
                        );
                        std::process::exit(1);
                    }
                }
                DoCommands::Plugins { command } => match command {
                    PluginCommands::List => cmd_plugins_list(),
                    PluginCommands::Validate { path } => cmd_plugins_validate(path.as_deref()),
                    PluginCommands::Schema { output } => cmd_plugins_schema(&output),
                },
                DoCommands::Language { command } => match command {
                    LanguageCommands::List { dir, file } => {
                        cmd_language_list(dir.as_deref().or(file.as_deref()))
                    }
                },
                DoCommands::Runtime { file, language, injection_language, command } => {
                    match command {
                        None => cmd_runtime(
                            file.as_deref(),
                            language.as_deref(),
                            injection_language.as_deref(),
                        ),
                        Some(RuntimeCommands::Languages) => cmd_runtime_languages(file.as_deref()),
                        Some(RuntimeCommands::Fetch {
                            all,
                            languages,
                            source_root,
                            force,
                            verbose,
                            trust_workspace,
                        }) => cmd_runtime_fetch(
                            &languages,
                            all,
                            source_root.as_deref(),
                            force,
                            verbose,
                            trust_workspace,
                        ),
                        Some(RuntimeCommands::Build {
                            all,
                            languages,
                            source_root,
                            output_root,
                            force,
                            skip_load,
                            strict,
                            verbose,
                            trust_workspace,
                        }) => cmd_runtime_build(
                            &languages,
                            all,
                            source_root.as_deref(),
                            output_root.as_deref(),
                            force,
                            skip_load,
                            strict,
                            verbose,
                            trust_workspace,
                        ),
                        Some(RuntimeCommands::Install {
                            all,
                            languages,
                            pack,
                            sha256,
                            force,
                            verbose,
                        }) => cmd_runtime_install(
                            &languages,
                            all,
                            pack.as_deref(),
                            sha256.as_deref(),
                            force,
                            verbose,
                        ),
                    }
                }
                DoCommands::File { command } => match command {
                    FileCommands::LineCheck { file } => cmd_file_line_check(&file),
                    FileCommands::Head { lines, file } => cmd_file_head(&file, lines),
                    FileCommands::Tail { lines, file } => cmd_file_tail(&file, lines),
                },
                DoCommands::Validate { config } => {
                    let config_path = config.as_ref().or(cli.config.as_ref());
                    cmd_validate(config_path);
                }
                DoCommands::Schema { command } => match command {
                    SchemaCommands::Generate { output } => cmd_schema_generate(&output),
                    SchemaCommands::Check { schema } => cmd_schema_check(&schema),
                },
                DoCommands::Completions { shell, install } => cmd_completions(shell, install),
                DoCommands::Secrets { command } => cmd_secrets(command),
                DoCommands::Trust { command } => match command {
                    None | Some(TrustCommands::Status) => {
                        crate::trust_status_cmd::cmd_trust_overview()?
                    }
                    Some(TrustCommands::Workspace { command }) => run_workspace_trust(command)?,
                    Some(TrustCommands::Terminal { command }) => {
                        crate::workspace_trust::cli::run_terminal_trust(command)?
                    }
                    Some(TrustCommands::Mcp { command }) => run_mcp_trust(command)?,
                },
            }
            if !launch_agent_shell {
                return Ok(());
            }
        }
        None => {}
    }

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

    if launch_agent_shell {
        app.open_agents_shell();
    }

    // Open any additional files as extra buffers.
    for path in additional_paths {
        let _ = app.backend.open_buffer(Some(path));
    }

    // VS Code-style workspace trust: when agents are enabled and no decision
    // is recorded, ask once whether the workspace is trusted. Non-interactive
    // runs keep every grant fail-closed and surface the same guidance in the
    // pane/status line.
    match workspace_trust::ensure_workspace_trust(&app.config, &app.current_workspace_root()) {
        Ok(workspace_trust::StartupTrust::NoAction) => {}
        Ok(workspace_trust::StartupTrust::Notice(notice)) => {
            eprintln!("ee: {notice}");
            app.backend.status_message = Some(notice.clone());
            app.agents.startup_trust_notice = Some(notice);
        }
        Err(err) => eprintln!("ee: warning: {err}"),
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

    run(&mut app, shutdown)
}

fn run_workspace_trust(command: WorkspaceTrustCommands) -> io::Result<()> {
    match command {
        WorkspaceTrustCommands::Grant => workspace_trust::cmd_trust_grant(),
        WorkspaceTrustCommands::Revoke => workspace_trust::cmd_trust_revoke(),
        WorkspaceTrustCommands::Status => workspace_trust::cmd_trust_status(),
    }
}

fn run_mcp_trust(command: McpTrustCommands) -> io::Result<()> {
    match command {
        McpTrustCommands::Tools { server, json } => {
            crate::mcp_trust::cmd_mcp_trust_tools(&server, json)
        }
        McpTrustCommands::Grant {
            server,
            transport,
            all_tools,
            read,
            create,
            write,
            delete,
            execute_tool,
        } => crate::mcp_trust::cmd_mcp_trust_grant(&crate::mcp_trust::GrantOptions {
            server: &server,
            transport,
            all_tools,
            read: &read,
            create: &create,
            write: &write,
            delete: &delete,
            execute_tool: &execute_tool,
        }),
        McpTrustCommands::Revoke { server, transport } => {
            crate::mcp_trust::cmd_mcp_trust_revoke(&server, transport)
        }
        McpTrustCommands::Status { server } => {
            crate::mcp_trust::cmd_mcp_trust_status(server.as_deref())
        }
    }
}

fn run(app: &mut App, shutdown: Arc<AtomicBool>) -> io::Result<()> {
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

    if let Err(err) = session::SessionState::save(app) {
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
    while !app.should_quit && !shutdown.load(Ordering::Relaxed) {
        app.backend.drain_events()?;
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
        if !app.startup_deferred_work_pending && app.input_idle_for(Duration::from_millis(250)) {
            app.refresh_source_control();
        }
        // Periodically check for external file changes.
        app.backend.check_external_changes();
        // Warn the user when a backing file has been modified externally.
        for buf in app.backend.all_bufs() {
            if buf.externally_modified {
                let title = buf.title();
                app.backend.status_message = Some(format!(
                    "'{title}' changed on disk — use :e! to reload or continue editing"
                ));
                // Only show one warning per frame; the flag stays set until reload.
                break;
            }
        }
        // Write crash-recovery artifacts every ~30 s for modified buffers.
        app.write_recovery_if_due();

        if event::poll(INPUT_POLL_TIMEOUT)? {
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

            for event in coalesce_input_events(events) {
                match event {
                    // SIGWINCH arrives as Event::Resize from crossterm; force a
                    // full redraw and keep the backend wrap width in sync.
                    Event::Resize(cols, rows) => {
                        app.last_terminal_size = (cols as usize, rows as usize);
                        app.sync_backend_viewport_size();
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
        }

        // Apply backend responses from just-handled input before drawing, after
        // dropping stale repeated arrow motion from the same input tick.
        app.backend.drain_events()?;
        // Complete deferred saves after format/code-action results settled.
        app.pump_format_on_save();
        // Surface any clipboard failure the worker reported this frame.
        app.poll_clipboard_status();
        app.sync_status_toast();

        if app.redraw_requested {
            terminal.clear()?;
            app.redraw_requested = false;
        }

        let size = terminal.size()?;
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
        app.scroll_into_view(editor_height, editor_width);
        let active = app.backend.active();
        let viewport_range = app.folds.line_range_for_rendered_rows(
            active.id,
            app.viewport.top_line,
            editor_height,
            active.line_count(),
        );
        app.backend.notify_scroll(viewport_range.0, viewport_range.1)?;

        terminal.draw(|frame| ui(frame, app))?;
        app.render_metrics.record_render();
        if app.startup_deferred_work_pending {
            app.startup_deferred_work_pending = false;
            app.refresh_source_control();
        }
    }

    // Phase 7 shutdown orchestration: cancel agent turns, resolve pending
    // approvals/elicitations, kill agent terminals, stop MCP servers and
    // agent subprocesses before the process exits.
    #[cfg(feature = "agents")]
    app.shutdown_agents();
    Ok(())
}
