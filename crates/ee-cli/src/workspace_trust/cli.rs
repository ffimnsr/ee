//! `ee trust workspace` / `ee trust terminal` CLI and the first-open trust prompt.

#[cfg(test)]
use std::fmt::Write as _;
use std::io;
use std::path::{Path, PathBuf};

use crate::args::TerminalTrustCommands;
use crate::config::EditorSettings;
#[cfg(test)]
use crate::secrets::resolve::{WorkspaceSecretReference, workspace_secret_references};
use crate::workspace_trust::{WorkspaceTrustDecision, WorkspaceTrustStore};

/// Outcome of the first-open workspace trust gate.
#[cfg(test)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum StartupTrust {
    /// A decision exists, agents are disabled, or the prompt was answered.
    NoAction,
    /// No terminal is available; the pane should surface this guidance and
    /// keep every grant fail-closed.
    Notice(String),
}

/// Startup gate: when agents are enabled and no decision was recorded yet,
/// returns the inline-trust notice consumed by the agents pane. The decision
/// is independent of whether the merged config carries workspace-layer
/// `secret://` references. Non-interactive runs never prompt; they return a
/// notice and stay fail-closed until `ee trust workspace grant` records a
/// decision.
///
/// The blocking stdin variant was removed: `ee -a` and `ee agent` route
/// through the pane's `[y]es / [n]o / [s]ession` prompt instead.
pub(crate) fn startup_trust_notice(
    config: &EditorSettings,
    workspace_root: &Path,
) -> Result<Option<String>, String> {
    if !workspace_requires_trust(config, workspace_root) {
        return Ok(None);
    }
    let store =
        WorkspaceTrustStore::default_for(workspace_root).map_err(|error| error.to_string())?;
    if store.decision().map_err(|error| error.to_string())?.is_some() {
        return Ok(None);
    }
    Ok(Some(String::from(
        "workspace trust is undecided; the agents pane asks inline with [y]es / [n]o / [s]ession only",
    )))
}

#[cfg(test)]
pub(super) fn ensure_workspace_trust_with(
    config: &EditorSettings,
    workspace_root: &Path,
    store: &WorkspaceTrustStore,
    interactive: bool,
    confirm_answer: &mut dyn FnMut(&str) -> Result<bool, String>,
) -> Result<StartupTrust, String> {
    if !workspace_requires_trust(config, workspace_root) {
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
                         run `ee trust workspace grant` from the workspace",
                    ));
                }
                return Ok(StartupTrust::Notice(String::from(
                    "workspace trust is not recorded; writes, terminal commands, and safe-read \
                     profiles stay fail-closed. Run `ee trust workspace grant` to enable them.",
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
                    "Workspace trusted. Change this later with `ee trust workspace revoke`."
                ),
                WorkspaceTrustDecision::Untrusted => println!(
                    "Workspace untrusted: no workspace grants; secret references stay blocked. \
                     Use `ee trust workspace grant` to change this."
                ),
            }
            Ok(StartupTrust::NoAction)
        }
    }
}

/// Whether this launch has a repository-layer feature that the workspace
/// trust decision gates: workspace-owned agent servers or references,
/// workspace MCP servers, workspace `secret://` references, or workspace
/// plugins. A plain `ee <file>` with no such input never blocks on a prompt.
pub(crate) fn workspace_requires_trust(config: &EditorSettings, workspace_root: &Path) -> bool {
    if !config.agents.enabled {
        return false;
    }
    !crate::secrets::resolve::workspace_secret_references(config).is_empty()
        || !config.agents.workspace_servers.is_empty()
        || !config.agents.workspace_references.is_empty()
        || !config.mcp.workspace_servers.is_empty()
        || crate::plugins_cmd::workspace_plugin_manifest_count(workspace_root) > 0
}

/// Bounded prompt text for the startup decision. Shows reference names only;
/// stored values never appear.
#[cfg(test)]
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

// ── CLI ──────────────────────────────────────────────────────────────────────

pub(crate) fn workspace_root_for_cli() -> io::Result<PathBuf> {
    crate::workspace_root::resolve_existing_workspace_root(&std::env::current_dir()?)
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
            (false, _) => "not granted; use `ee trust terminal grant`",
        }
    );
    println!("host-local decision file: {}", store.path().display());
    Ok(())
}

pub(crate) fn cmd_trust_revoke() -> io::Result<()> {
    let workspace = workspace_root_for_cli()?;
    let store = WorkspaceTrustStore::default_for(&workspace).map_err(io::Error::other)?;
    let (rules_cleared, mcp_cleared) =
        crate::workspace_trust::reset_workspace_trust_document(&workspace)
            .map_err(io::Error::other)?;
    println!("workspace trust revoked for {}", workspace.display());
    println!(
        "cleared: decision -> untrusted, terminal execution, {rules_cleared} persistent rule(s), \
         {mcp_cleared} MCP server grant(s)"
    );
    println!(
        "workspace secrets, plugins, grammar overrides, and repo-defined servers stay blocked \
         until `ee trust workspace grant`"
    );
    println!("host-local decision file: {}", store.path().display());
    Ok(())
}

/// `ee trust terminal grant|revoke`: the dedicated prompt-free terminal
/// opt-in, separate from the workspace decision.
pub(crate) fn run_terminal_trust(command: TerminalTrustCommands, json: bool) -> io::Result<()> {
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
        TerminalTrustCommands::Status => return cmd_terminal_trust_status(&workspace, json),
    }
    println!("workspace trust decision unchanged");
    println!("host-local decision file: {}", store.path().display());
    Ok(())
}

/// `ee trust terminal status`: the one terminal authority across native
/// ACP v1, the built-in `ee_terminal_create`/`ee_terminal_open` tools, and
/// ACP v2 command subjects, plus the sandbox requirement that gates
/// prompt-free dispatch.
pub(crate) fn cmd_terminal_trust_status(workspace: &Path, json: bool) -> io::Result<()> {
    let store = WorkspaceTrustStore::default_for(workspace).map_err(io::Error::other)?;
    let decision = store.decision().map_err(io::Error::other)?;
    let terminal = store.terminal_execution().unwrap_or(false);
    let unrestricted = store.terminal_execution_unrestricted().unwrap_or(false);
    let effective = decision == Some(WorkspaceTrustDecision::Trusted) && terminal;
    let settings = crate::config::load_config(None);
    let sandbox = &settings.agents.sandbox.terminal;
    let probe = ee_sandbox::cached_probe();
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "workspace": workspace.display().to_string(),
                "decision": match decision {
                    Some(WorkspaceTrustDecision::Trusted) => "trusted",
                    Some(WorkspaceTrustDecision::Untrusted) => "untrusted",
                    None => "undecided",
                },
                "terminal": terminal,
                "unrestricted": unrestricted,
                "effective": effective,
                "sandbox": {
                    "summary": probe.summary(),
                    "available": probe.available,
                    "mode": sandbox.mode.label(),
                    "on_unavailable": sandbox.on_unavailable.label(),
                },
            }))
            .map_err(io::Error::other)?
        );
        return Ok(());
    }
    println!("workspace: {}", workspace.display());
    println!(
        "workspace trust: {}",
        match decision {
            Some(WorkspaceTrustDecision::Trusted) => "trusted",
            Some(WorkspaceTrustDecision::Untrusted) => "untrusted",
            None => "undecided",
        }
    );
    println!(
        "terminal authority: {} (grants: native ACP v1 terminal/create, built-in \
         ee_terminal_create/ee_terminal_open, ACP v2 command subjects)",
        if effective {
            if unrestricted {
                "granted (unrestricted command text)"
            } else {
                "granted (validated simple commands)"
            }
        } else {
            "not granted"
        }
    );
    println!(
        "sandbox: backend={} ({}); mode={} on_unavailable={}",
        probe.summary(),
        if probe.available { "available" } else { "unavailable" },
        sandbox.mode.label(),
        sandbox.on_unavailable.label()
    );
    if !effective {
        if decision != Some(WorkspaceTrustDecision::Trusted) {
            println!("grant the workspace first: `ee trust workspace grant`");
        } else {
            println!("grant terminal execution: `ee trust terminal grant`");
        }
    }
    Ok(())
}

pub(crate) fn cmd_trust_status(json: bool) -> io::Result<()> {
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
    let settings = crate::config::load_config(None);
    let sandbox = &settings.agents.sandbox.terminal;
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "workspace": workspace.display().to_string(),
                "decision": label,
                "terminal": terminal,
                "unrestricted": unrestricted,
                "effective": decision == Some(WorkspaceTrustDecision::Trusted) && terminal,
                "sandbox": {
                    "summary": ee_sandbox::cached_probe().summary(),
                    "available": ee_sandbox::cached_probe().available,
                    "mode": sandbox.mode.label(),
                    "on_unavailable": sandbox.on_unavailable.label(),
                },
            }))
            .map_err(io::Error::other)?
        );
        return Ok(());
    }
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
    println!(
        "terminal sandbox policy: mode={} read={} network={} on_unavailable={} write_paths={}",
        sandbox.mode.label(),
        sandbox.read.label(),
        sandbox.network.label(),
        sandbox.on_unavailable.label(),
        sandbox.write_paths.len()
    );
    println!(
        "agent process sandbox: mode={} read={} network={} on_unavailable={} write_paths={}",
        settings.agents.sandbox.agent_process.mode.label(),
        settings.agents.sandbox.agent_process.read.label(),
        settings.agents.sandbox.agent_process.network.label(),
        settings.agents.sandbox.agent_process.on_unavailable.label(),
        settings.agents.sandbox.agent_process.write_paths.len()
    );
    if decision.is_none() {
        println!(
            "workspace secret references stay blocked until the workspace is trusted \
             (`ee trust workspace grant`)"
        );
    }
    if !terminal {
        println!(
            "terminal commands stay on the approval path; grant simple execution with \
             `ee trust terminal grant` or unrestricted execution with \
             `ee trust terminal grant --unrestricted`"
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn agents_enabled() -> crate::config::EditorSettings {
        let mut config = crate::config::EditorSettings::default();
        config.agents.enabled = true;
        config
    }

    #[test]
    fn plain_workspace_without_repo_inputs_skips_the_startup_prompt() {
        let temp = tempfile::tempdir().unwrap();
        let config = agents_enabled();
        assert!(!workspace_requires_trust(&config, temp.path()));
    }

    #[test]
    fn repo_defined_servers_references_and_plugins_require_trust() {
        let temp = tempfile::tempdir().unwrap();

        let mut servers = agents_enabled();
        servers.agents.workspace_servers.insert(String::from("fake"));
        assert!(workspace_requires_trust(&servers, temp.path()));

        let mut mcp_servers = agents_enabled();
        mcp_servers.mcp.workspace_servers.insert(String::from("tools"));
        assert!(workspace_requires_trust(&mcp_servers, temp.path()));

        let mut references = agents_enabled();
        references.agents.workspace_references.insert(String::from("docs"));
        assert!(workspace_requires_trust(&references, temp.path()));

        let plugin = temp.path().join(".ee/plugins/example");
        std::fs::create_dir_all(&plugin).unwrap();
        std::fs::write(plugin.join("manifest.toml"), "name = \"example\"\n").unwrap();
        assert!(workspace_requires_trust(&agents_enabled(), temp.path()));
    }

    #[test]
    fn disabled_agents_never_require_trust() {
        let temp = tempfile::tempdir().unwrap();
        let mut config = agents_enabled();
        config.agents.enabled = false;
        config.agents.workspace_servers.insert(String::from("fake"));
        assert!(!workspace_requires_trust(&config, temp.path()));
    }
}
