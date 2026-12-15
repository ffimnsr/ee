//! Workspace, terminal, and MCP trust command-line definitions.

use clap::Subcommand;

use super::mcp::McpTrustCommands;

/// `ee trust` subcommands. Bare `ee trust` prints the unified status.
#[derive(Debug, Subcommand)]
pub(crate) enum TrustCommands {
    /// Print the unified trust status across workspace, terminal, profile,
    /// and MCP server stores
    Status,
    /// Manage the workspace trust decision
    Workspace {
        #[command(subcommand)]
        command: WorkspaceTrustCommands,
    },
    /// Manage the prompt-free terminal execution opt-in (requires a trusted
    /// workspace)
    Terminal {
        #[command(subcommand)]
        command: TerminalTrustCommands,
    },
    /// Manage host-local MCP server trust grants
    #[command(hide = true)]
    Mcp {
        #[command(subcommand)]
        command: McpTrustCommands,
    },
}

/// `ee trust terminal` subcommands: the dedicated prompt-free terminal
/// opt-in on the workspace trust document, separate from the decision.
#[derive(Debug, Subcommand)]
pub(crate) enum TerminalTrustCommands {
    /// Grant simple terminal execution; `--unrestricted` accepts arbitrary
    /// command text. Requires the workspace to be trusted
    Grant {
        /// Grant unrestricted terminal execution instead: any command text,
        /// including pipes, redirects, and globs, still behind safeguards,
        /// denies, mandatory confirms, and the terminal sandbox
        #[arg(long)]
        unrestricted: bool,
    },
    /// Revoke the workspace terminal execution grant
    Revoke,
    /// Show the one terminal authority shared by ACP v1, the built-in
    /// terminal tool, and ACP v2 commands
    Status,
}

/// Workspace trust decision for the current directory.
#[derive(Debug, Subcommand)]
pub(crate) enum WorkspaceTrustCommands {
    /// Trust the current workspace and allow its secret references
    Grant,
    /// Record the current workspace as untrusted and block its secret references
    Revoke,
    /// Print the recorded workspace trust decision
    Status,
}
