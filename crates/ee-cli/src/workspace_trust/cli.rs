//! `ee do trust workspace` / `ee do trust terminal` CLI and the first-open trust prompt.

use std::fmt::Write as _;
use std::io::{self, IsTerminal as _, Write as _};
use std::path::{Path, PathBuf};

use crate::args::TerminalTrustCommands;
use crate::config::EditorSettings;
use crate::secrets::resolve::{WorkspaceSecretReference, workspace_secret_references};
use crate::workspace_trust::{WorkspaceTrustDecision, WorkspaceTrustStore};

/// Outcome of the first-open workspace trust gate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum StartupTrust {
    /// A decision exists, agents are disabled, or the prompt was answered.
    NoAction,
    /// No terminal is available; the pane should surface this guidance and
    /// keep every grant fail-closed.
    Notice(String),
}

/// Startup gate: when agents are enabled and no decision was recorded yet,
/// ask once whether the workspace is trusted. The decision is independent of
/// whether the merged config carries workspace-layer `secret://` references.
/// Non-interactive runs never prompt; they return a notice and stay
/// fail-closed until `ee do trust workspace grant` records a decision.
pub(crate) fn ensure_workspace_trust(
    config: &EditorSettings,
    workspace_root: &Path,
) -> Result<StartupTrust, String> {
    let store =
        WorkspaceTrustStore::default_for(workspace_root).map_err(|error| error.to_string())?;
    ensure_workspace_trust_with(
        config,
        workspace_root,
        &store,
        io::stdin().is_terminal(),
        &mut confirm,
    )
}

pub(super) fn ensure_workspace_trust_with(
    config: &EditorSettings,
    workspace_root: &Path,
    store: &WorkspaceTrustStore,
    interactive: bool,
    confirm_answer: &mut dyn FnMut(&str) -> Result<bool, String>,
) -> Result<StartupTrust, String> {
    if !config.agents.enabled {
        return Ok(StartupTrust::NoAction);
    }
    match store.decision().map_err(|error| error.to_string())? {
        Some(WorkspaceTrustDecision::Trusted) | Some(WorkspaceTrustDecision::Untrusted) => {
            Ok(StartupTrust::NoAction)
        }
        None => {
            let references = workspace_secret_references(config);
            if !interactive {
                if !references.is_empty() {
                    return Err(String::from(
                        "workspace secret references are blocked until this workspace is trusted; \
                         run `ee do trust workspace grant` from the workspace",
                    ));
                }
                return Ok(StartupTrust::Notice(String::from(
                    "workspace trust is not recorded; writes, terminal commands, and safe-read \
                     profiles stay fail-closed. Run `ee do trust workspace grant` to enable them.",
                )));
            }
            println!("{}", trust_prompt_text(workspace_root, &references));
            let trusted = confirm_answer("Trust this workspace? [y/N]: ")?;
            let decision = if trusted {
                WorkspaceTrustDecision::Trusted
            } else {
                WorkspaceTrustDecision::Untrusted
            };
            store.set_decision(decision).map_err(|error| error.to_string())?;
            match decision {
                WorkspaceTrustDecision::Trusted => println!(
                    "Workspace trusted. Change this later with `ee do trust workspace revoke`."
                ),
                WorkspaceTrustDecision::Untrusted => println!(
                    "Workspace untrusted: no workspace grants; secret references stay blocked. \
                     Use `ee do trust workspace grant` to change this."
                ),
            }
            Ok(StartupTrust::NoAction)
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
    if references.is_empty() {
        let _ = writeln!(
            text,
            "Workspace {} has no recorded trust decision.",
            workspace_root.display()
        );
        let _ = write!(
            text,
            "Trusting enables application-owned safe-read profiles and Always options. \
             Workspace secret references, when present, resolve only after trust."
        );
        return text;
    }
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

pub(crate) fn cmd_trust_grant() -> io::Result<()> {
    let workspace = workspace_root_for_cli()?;
    let store = WorkspaceTrustStore::default_for(&workspace).map_err(io::Error::other)?;
    store.set_decision(WorkspaceTrustDecision::Trusted).map_err(io::Error::other)?;
    let terminal = store.terminal_execution().unwrap_or(false);
    let unrestricted = store.terminal_execution_unrestricted().unwrap_or(false);
    println!("workspace trust granted for {}", workspace.display());
    println!(
        "terminal execution: {}",
        match (terminal, unrestricted) {
            (_, true) => "granted (unrestricted shell commands)",
            (true, false) => "granted (simple commands with an in-workspace cwd)",
            (false, _) => "not granted; use `ee do trust terminal grant`",
        }
    );
    println!("host-local decision file: {}", store.path().display());
    Ok(())
}

pub(crate) fn cmd_trust_revoke() -> io::Result<()> {
    let workspace = workspace_root_for_cli()?;
    let store = WorkspaceTrustStore::default_for(&workspace).map_err(io::Error::other)?;
    store.set_decision(WorkspaceTrustDecision::Untrusted).map_err(io::Error::other)?;
    println!("workspace trust revoked for {}", workspace.display());
    println!("terminal execution: not granted (cleared with the decision)");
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
