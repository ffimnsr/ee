//! `ee do trust workspace` / `ee do trust terminal` CLI and the first-open trust prompt.

use std::fmt::Write as _;
use std::io::{self, IsTerminal as _, Write as _};
use std::path::{Path, PathBuf};

use crate::args::TerminalTrustCommands;
use crate::config::EditorSettings;
use crate::secrets::resolve::{WorkspaceSecretReference, workspace_secret_references};
use crate::workspace_trust::{WorkspaceTrustDecision, WorkspaceTrustStore};

/// Startup gate: when the merged config contains workspace-layer secret
/// references and no decision was recorded yet, ask once whether the
/// workspace is trusted. Non-interactive runs never prompt; references stay
/// blocked until `ee do trust workspace grant` records a decision.
pub(crate) fn ensure_workspace_secret_trust(
    config: &EditorSettings,
    workspace_root: &Path,
) -> Result<(), String> {
    if !config.agents.enabled {
        return Ok(());
    }
    let references = workspace_secret_references(config);
    if references.is_empty() {
        return Ok(());
    }
    let store =
        WorkspaceTrustStore::default_for(workspace_root).map_err(|error| error.to_string())?;
    match store.decision().map_err(|error| error.to_string())? {
        Some(WorkspaceTrustDecision::Trusted) => Ok(()),
        Some(WorkspaceTrustDecision::Untrusted) => Ok(()),
        None => {
            if !io::stdin().is_terminal() {
                return Err(String::from(
                    "workspace secret references are blocked until this workspace is trusted; \
                     run `ee do trust workspace grant` from the workspace",
                ));
            }
            println!("{}", trust_prompt_text(workspace_root, &references));
            let trusted = confirm("Trust this workspace? [y/N]: ")?;
            let decision = if trusted {
                WorkspaceTrustDecision::Trusted
            } else {
                WorkspaceTrustDecision::Untrusted
            };
            store.set_decision(decision).map_err(|error| error.to_string())?;
            match decision {
                WorkspaceTrustDecision::Trusted => {
                    println!(
                        "Workspace trusted. Change this later with `ee do trust workspace revoke`."
                    )
                }
                WorkspaceTrustDecision::Untrusted => println!(
                    "Workspace untrusted: its secret references stay blocked; \
                     use `ee do trust workspace grant` to allow them."
                ),
            }
            Ok(())
        }
    }
}

/// Bounded prompt text for the startup decision. Shows reference names only;
/// stored values never appear.
pub(crate) fn trust_prompt_text(
    workspace_root: &Path,
    references: &[WorkspaceSecretReference],
) -> String {
    const MAX_LISTED: usize = 8;
    let mut text = String::new();
    let _ = writeln!(text, "Workspace {} defines secret references:", workspace_root.display());
    for reference in references.iter().take(MAX_LISTED) {
        let _ = writeln!(text, "  {} -> {}", reference.location, reference.reference);
    }
    if references.len() > MAX_LISTED {
        let _ = writeln!(text, "  ... and {} more", references.len() - MAX_LISTED);
    }
    let _ = write!(
        text,
        "Stored secret values stay encrypted and host-bound; trusting this workspace \
         lets its config hand them to the agent processes and MCP servers it defines."
    );
    text
}

fn confirm(prompt: &str) -> Result<bool, String> {
    print!("{prompt}");
    io::stdout().flush().map_err(|error| format!("cannot write trust prompt: {error}"))?;
    let mut line = String::new();
    let read = io::stdin()
        .read_line(&mut line)
        .map_err(|error| format!("cannot read trust input: {error}"))?;
    if read == 0 {
        return Err(String::from("trust input closed"));
    }
    Ok(matches!(line.trim().to_ascii_lowercase().as_str(), "y" | "yes"))
}

// ── CLI ──────────────────────────────────────────────────────────────────────

pub(crate) fn workspace_root_for_cli() -> io::Result<PathBuf> {
    let cwd = std::env::current_dir()?;
    Ok(crate::config::find_git_root(&cwd).unwrap_or(cwd))
}

pub(crate) fn cmd_trust_grant(execute: bool, unrestricted: bool) -> io::Result<()> {
    set_current_workspace_decision(
        WorkspaceTrustDecision::Trusted,
        execute,
        unrestricted,
        "granted",
    )
}

pub(crate) fn cmd_trust_revoke(execute: bool) -> io::Result<()> {
    let workspace = workspace_root_for_cli()?;
    let store = WorkspaceTrustStore::default_for(&workspace).map_err(io::Error::other)?;
    if execute {
        let had_grant = store.terminal_execution().unwrap_or(false);
        store.set_terminal_execution(false).map_err(io::Error::other)?;
        if had_grant {
            println!("workspace terminal execution revoked for {}", workspace.display());
        } else {
            println!("no terminal execution grant recorded for {}", workspace.display());
        }
        println!("workspace trust decision unchanged");
        println!("host-local decision file: {}", store.path().display());
        return Ok(());
    }
    store.set_decision(WorkspaceTrustDecision::Untrusted).map_err(io::Error::other)?;
    println!("workspace trust revoked for {}", workspace.display());
    println!("host-local decision file: {}", store.path().display());
    Ok(())
}

/// `ee do trust terminal grant|revoke`: the dedicated prompt-free terminal
/// opt-in, separate from the workspace decision.
pub(crate) fn run_terminal_trust(command: TerminalTrustCommands) -> io::Result<()> {
    let workspace = workspace_root_for_cli()?;
    let store = WorkspaceTrustStore::default_for(&workspace).map_err(io::Error::other)?;
    match command {
        TerminalTrustCommands::Grant { unrestricted } => {
            if unrestricted {
                store.grant_terminal_execution_unrestricted().map_err(io::Error::other)?;
            } else {
                store.set_terminal_execution(true).map_err(io::Error::other)?;
            }
            let label = if unrestricted { "unrestricted" } else { "simple" };
            println!("terminal execution granted ({label}) for {}", workspace.display());
            if unrestricted {
                crate::trust_notice::print_unrestricted_sandbox_notice("native ACP v1 terminal");
            } else {
                println!(
                    "warning: terminal execution is not a sandbox; granted commands run with your user account"
                );
            }
        }
        TerminalTrustCommands::Revoke => {
            let had_grant = store.terminal_execution().unwrap_or(false);
            store.set_terminal_execution(false).map_err(io::Error::other)?;
            if had_grant {
                println!("terminal execution revoked for {}", workspace.display());
            } else {
                println!("no terminal execution grant recorded for {}", workspace.display());
            }
        }
    }
    println!("workspace trust decision unchanged");
    println!("host-local decision file: {}", store.path().display());
    Ok(())
}

fn set_current_workspace_decision(
    decision: WorkspaceTrustDecision,
    execute: bool,
    unrestricted: bool,
    verb: &str,
) -> io::Result<()> {
    let workspace = workspace_root_for_cli()?;
    let store = WorkspaceTrustStore::default_for(&workspace).map_err(io::Error::other)?;
    store.set_decision(decision).map_err(io::Error::other)?;
    if unrestricted {
        store.grant_terminal_execution_unrestricted().map_err(io::Error::other)?;
    } else if execute {
        store.set_terminal_execution(true).map_err(io::Error::other)?;
    }
    let terminal = store.terminal_execution().unwrap_or(false);
    let unrestricted = store.terminal_execution_unrestricted().unwrap_or(false);
    println!("workspace trust {verb} for {}", workspace.display());
    println!(
        "terminal execution: {}",
        match (terminal, unrestricted) {
            (_, true) => "granted (unrestricted shell commands)",
            (true, false) => "granted (simple commands with an in-workspace cwd)",
            (false, _) => "not granted",
        }
    );
    println!("host-local decision file: {}", store.path().display());
    if terminal {
        println!(
            "warning: terminal execution is not a sandbox; granted commands run with your user account"
        );
    }
    if unrestricted {
        crate::trust_notice::print_unrestricted_sandbox_notice("native ACP v1 terminal");
        println!(
            "--unrestricted covers native ACP v1 terminal only; MCP terminal tools and ACP v2 command permissions keep their own routes"
        );
    }
    Ok(())
}

pub(crate) fn cmd_trust_status() -> io::Result<()> {
    let workspace = workspace_root_for_cli()?;
    let store = WorkspaceTrustStore::default_for(&workspace).map_err(io::Error::other)?;
    let decision = store.decision().map_err(io::Error::other)?;
    let terminal = store.terminal_execution().unwrap_or(false);
    let unrestricted = store.terminal_execution_unrestricted().unwrap_or(false);
    let label = match decision {
        Some(WorkspaceTrustDecision::Trusted) => "trusted",
        Some(WorkspaceTrustDecision::Untrusted) => "untrusted",
        None => "undecided",
    };
    println!("workspace: {}", workspace.display());
    println!("workspace trust: {label}");
    println!(
        "terminal execution: {}",
        match (decision, terminal, unrestricted) {
            (Some(WorkspaceTrustDecision::Trusted), _, true) => {
                "granted (unrestricted shell commands)"
            }
            (Some(WorkspaceTrustDecision::Trusted), true, false) => "granted (simple commands)",
            (_, true, _) => "granted but inert (workspace not trusted)",
            _ => "not granted",
        }
    );
    println!("host-local decision file: {}", store.path().display());
    println!("terminal sandbox: {}", ee_sandbox::cached_probe().summary());
    let settings = crate::config::load_config(None);
    let sandbox = &settings.agents.terminal_sandbox;
    println!(
        "terminal sandbox policy: mode={} read={} network={} on_unavailable={} write_paths={}",
        sandbox.mode.label(),
        sandbox.read.label(),
        sandbox.network.label(),
        sandbox.on_unavailable.label(),
        sandbox.write_paths.len()
    );
    println!("agent process sandbox: mode={}", settings.agents.sandbox.mode.label());
    if decision.is_none() {
        println!(
            "workspace secret references stay blocked until the workspace is trusted \
             (`ee do trust workspace grant`)"
        );
    }
    if !terminal {
        println!(
            "terminal commands stay on the approval path; grant simple execution with \
             `ee do trust terminal grant` or unrestricted execution with \
             `ee do trust terminal grant --unrestricted`"
        );
    }
    Ok(())
}
