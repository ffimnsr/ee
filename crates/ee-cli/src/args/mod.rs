//! CLI argument definitions (clap surface).
use std::path::PathBuf;

use clap::{Args, Parser, Subcommand};
use clap_complete::Shell;

use crate::LONG_VERSION;

mod agent;
mod editor;
mod harness;
mod mcp;
mod memory;
mod trust;

pub(crate) use agent::*;
pub(crate) use editor::*;
pub(crate) use harness::*;
pub(crate) use mcp::*;
pub(crate) use memory::*;
pub(crate) use trust::*;

// ── CLI definition ────────────────────────────────────────────────────────────

#[derive(Debug, Parser)]
#[command(
    name = "ee",
    version,
    long_version = LONG_VERSION,
    about = "A terminal editor",
    long_about = None,
)]
pub(crate) struct Cli {
    /// Files to open (multiple allowed)
    #[arg(value_name = "FILE")]
    pub(crate) files: Vec<PathBuf>,

    /// Restore previously saved session state when no file args are passed
    #[arg(long)]
    pub(crate) restore_session: bool,

    /// Load a specific config file instead of layered defaults
    #[arg(long, value_name = "FILE")]
    pub(crate) config: Option<PathBuf>,

    /// Change the working directory before opening files
    #[arg(short = 'w', long, value_name = "DIR")]
    pub(crate) working_dir: Option<PathBuf>,

    #[command(subcommand)]
    pub(crate) command: Option<Commands>,

    /// Internal: run as the ee MCP proxy subprocess (spawned by ACP agents
    /// from the forwarded `mcpServers` config; never invoked by users).
    #[arg(long, hide = true)]
    pub(crate) mcp_proxy: bool,

    /// Open the editor directly in the agents TUI
    #[arg(short = 'a', long = "agent")]
    pub(crate) agent: bool,
}

#[derive(Debug, Subcommand)]
pub(crate) enum Commands {
    /// Run editor utility commands
    Do {
        #[command(subcommand)]
        command: DoCommands,
    },
    /// Agent mode: open the TUI, run a one-shot prompt, or manage servers
    Agent(AgentCliArgs),
    /// Run one prompt through the configured agent and print the response
    Ask(AskArgs),
    /// Inspect or manage workspace, terminal, and MCP trust
    Trust {
        #[command(subcommand)]
        command: Option<TrustCommands>,
        /// Print the unified status as JSON
        #[arg(long, global = true)]
        json: bool,
    },
    /// Check for problems; `--json` prints a machine-readable report
    Doctor(DoctorArgs),
}

/// `ee doctor` options.
#[derive(Debug, Args, Default)]
pub(crate) struct DoctorArgs {
    /// Print the diagnostics report as JSON
    #[arg(long)]
    pub(crate) json: bool,
}

#[derive(Debug, Subcommand)]
pub(crate) enum DoCommands {
    /// Check for problems and show config search precedence
    Doctor {
        /// Print the diagnostics report as JSON
        #[arg(long)]
        json: bool,
    },
    /// Inspect and edit ee config files
    Config {
        #[command(subcommand)]
        command: ConfigCommands,
    },
    /// Open agent-facing UI entry points
    Agent {
        #[command(subcommand)]
        command: AgentCommands,
    },
    /// List installed plugins from configured plugin directories
    Plugins {
        #[command(subcommand)]
        command: PluginCommands,
    },
    /// Show effective merged runtime languages
    Language {
        #[command(subcommand)]
        command: LanguageCommands,
    },
    /// Show runtime grammar and query resolution for a file or language
    Runtime {
        /// File to resolve through runtime language detection
        #[arg(long, value_name = "FILE")]
        file: Option<PathBuf>,
        /// Explicit language name to resolve before path/content detection
        #[arg(long, value_name = "LANGUAGE")]
        language: Option<String>,
        /// Resolve injected language identifier through `injection_regex`
        #[arg(long = "injection-language", value_name = "TEXT")]
        injection_language: Option<String>,
        #[command(subcommand)]
        command: Option<RuntimeCommands>,
    },
    /// Run file utility commands
    File {
        #[command(subcommand)]
        command: FileCommands,
    },
    /// Validate config file syntax and values
    Validate {
        /// Config file to validate
        #[arg(long, value_name = "FILE")]
        config: Option<PathBuf>,
    },
    /// Generate or check repository config schema
    Schema {
        #[command(subcommand)]
        command: SchemaCommands,
    },
    /// Generate or install shell completion script
    Completions {
        /// Shell to generate completions for
        #[arg(value_enum)]
        shell: Shell,
        /// Install the script in the shell's userspace config location
        /// instead of printing it (no sudo required)
        #[arg(long)]
        install: bool,
    },
    /// Manage the host-bound encrypted secrets store
    Secrets {
        #[command(subcommand)]
        command: SecretsCommands,
    },
    /// Print the unified agent trust picture for the current workspace
    Trust {
        #[command(subcommand)]
        command: Option<TrustCommands>,
        /// Print the selected status as JSON
        #[arg(long, global = true)]
        json: bool,
    },
}
