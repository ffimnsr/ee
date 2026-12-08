//! Canonical agent command dispatch shared by `ee agent` and `ee do agent`.

use std::io;

use crate::args::{AgentCliArgs, AgentCommands, AgentSessionsCommands};

/// Whether the caller should launch the editor in agents mode.
pub(crate) enum Outcome {
    OpenShell,
    Handled,
}

pub(crate) fn run(command: AgentCommands) -> io::Result<Outcome> {
    match command {
        AgentCommands::Shell => Ok(Outcome::OpenShell),
        AgentCommands::Setup(args) => {
            crate::config_cmd::cmd_config_setup_agent(args.user_scope(), args.advanced);
            Ok(Outcome::Handled)
        }
        AgentCommands::List(args) => {
            crate::agent_manage_cmd::list(&args)?;
            Ok(Outcome::Handled)
        }
        AgentCommands::Add(args) => {
            crate::agent_manage_cmd::add(&args)?;
            Ok(Outcome::Handled)
        }
        AgentCommands::Rm(args) => {
            crate::agent_manage_cmd::remove(&args)?;
            Ok(Outcome::Handled)
        }
        AgentCommands::Test(args) => {
            crate::agent_manage_cmd::test(&args)?;
            Ok(Outcome::Handled)
        }
        AgentCommands::Serve {
            stdio,
            mcp,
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
        } => {
            if mcp {
                reject_serve_only_flags(
                    stdio,
                    listen.is_some(),
                    token_file.is_some(),
                    static_dir.is_some(),
                    static_file.is_some(),
                    allow_remote,
                )?;
            }
            run_serve(
                mcp,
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
            )?;
            Ok(Outcome::Handled)
        }
        AgentCommands::ServeMcp {
            allow_roots,
            permission_mode,
            audit_log,
            session_log_dir,
            headless_elicitation,
        } => {
            run_serve(
                true,
                false,
                None,
                None,
                None,
                None,
                false,
                allow_roots,
                permission_mode,
                audit_log,
                session_log_dir,
                headless_elicitation,
            )?;
            Ok(Outcome::Handled)
        }
        AgentCommands::Mcp { command } => {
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
            Ok(Outcome::Handled)
        }
        AgentCommands::Harness { command } => {
            #[cfg(feature = "agents")]
            {
                crate::harness_cmd::run(command)?;
            }
            #[cfg(not(feature = "agents"))]
            {
                let _ = command;
                eprintln!(
                    "error: agents feature is disabled in this build (rebuild ee with `--features agents`)"
                );
                std::process::exit(1);
            }
            Ok(Outcome::Handled)
        }
        AgentCommands::Sessions { command } => {
            run_sessions(command)?;
            Ok(Outcome::Handled)
        }
        AgentCommands::Memory { command } => {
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
            Ok(Outcome::Handled)
        }
    }
}

/// Whether a bare `ee agent` should open the TUI (no prompt, no subcommand,
/// interactive stdin).
pub(crate) fn opens_shell(args: &AgentCliArgs) -> bool {
    use std::io::IsTerminal as _;
    args.command.is_none() && args.prompt.is_empty() && std::io::stdin().is_terminal()
}

/// `ee agent`: no subcommand and no prompt opens the TUI; prompt or piped
/// stdin runs one shot.
pub(crate) fn run_top_level(args: AgentCliArgs) -> io::Result<Outcome> {
    use std::io::IsTerminal as _;
    if let Some(command) = args.command {
        return run(command);
    }
    let piped = crate::agent_headless::read_stdin_prompt().map_err(io::Error::other)?;
    if args.prompt.is_empty() && piped.is_none() {
        if std::io::stdin().is_terminal() {
            return Ok(Outcome::OpenShell);
        }
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "provide a prompt argument or pipe text on stdin",
        ));
    }
    crate::ask_cmd::run_with_stdin(
        crate::args::AskArgs {
            agent: args.agent,
            timeout_secs: args.timeout_secs,
            json: args.json,
            prompt: args.prompt,
        },
        piped,
    )?;
    Ok(Outcome::Handled)
}

/// `--mcp` selects the stdio MCP control plane; remote-transport and static
/// asset flags have no meaning there, so reject them instead of silently
/// dropping user input.
fn reject_serve_only_flags(
    stdio: bool,
    listen: bool,
    token_file: bool,
    static_dir: bool,
    static_file: bool,
    allow_remote: bool,
) -> io::Result<()> {
    let mut unsupported = Vec::new();
    if stdio {
        unsupported.push("--stdio");
    }
    if listen {
        unsupported.push("--listen");
    }
    if token_file {
        unsupported.push("--token-file");
    }
    if static_dir {
        unsupported.push("--static-dir");
    }
    if static_file {
        unsupported.push("--static-file");
    }
    if allow_remote {
        unsupported.push("--allow-remote");
    }
    if unsupported.is_empty() {
        return Ok(());
    }
    Err(io::Error::new(
        io::ErrorKind::InvalidInput,
        format!(
            "`--mcp` serves the stdio MCP control plane; {} cannot be used with it",
            unsupported.join(", ")
        ),
    ))
}

fn run_sessions(command: AgentSessionsCommands) -> io::Result<()> {
    match command {
        AgentSessionsCommands::List(args) => {
            crate::agent_sessions_cmd::list(&args).map_err(|error| {
                io::Error::new(error.kind(), format!("agent sessions list ({error})"))
            })
        }
        AgentSessionsCommands::Inspect(args) => {
            crate::agent_sessions_cmd::inspect(&args).map_err(|error| {
                io::Error::new(error.kind(), format!("agent sessions inspect ({error})"))
            })
        }
        AgentSessionsCommands::Export(args) => {
            crate::agent_sessions_cmd::export(&args).map_err(|error| {
                io::Error::new(error.kind(), format!("agent sessions export ({error})"))
            })
        }
        AgentSessionsCommands::Delete(args) => {
            crate::agent_sessions_cmd::delete(&args).map_err(|error| {
                io::Error::new(error.kind(), format!("agent sessions delete ({error})"))
            })
        }
        AgentSessionsCommands::Prune(args) => {
            crate::agent_sessions_cmd::prune(&args).map_err(|error| {
                io::Error::new(error.kind(), format!("agent sessions prune ({error})"))
            })
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn run_serve(
    mcp: bool,
    stdio: bool,
    listen: Option<std::net::SocketAddr>,
    token_file: Option<std::path::PathBuf>,
    static_dir: Option<std::path::PathBuf>,
    static_file: Option<std::path::PathBuf>,
    allow_remote: bool,
    allow_roots: Vec<std::path::PathBuf>,
    permission_mode: Option<String>,
    audit_log: Option<std::path::PathBuf>,
    session_log_dir: Option<std::path::PathBuf>,
    headless_elicitation: Option<String>,
) -> io::Result<()> {
    #[cfg(feature = "agents")]
    {
        if mcp {
            crate::mcp_cmd::run(
                allow_roots,
                permission_mode,
                audit_log,
                session_log_dir,
                headless_elicitation,
            )
            .map_err(|error| io::Error::new(error.kind(), format!("agent serve-mcp ({error})")))
        } else {
            crate::serve_cmd::run(crate::serve_cmd::ServeOptions {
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
            .map_err(|error| io::Error::new(error.kind(), format!("agent serve ({error})")))
        }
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
