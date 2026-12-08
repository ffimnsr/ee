//! CLI argument definitions (clap surface).
use std::path::PathBuf;

use clap::{Args, Parser, Subcommand};
use clap_complete::Shell;

use super::*;
use crate::LONG_VERSION;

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

/// `ee agent [PROMPT...]`: no subcommand and no prompt opens the TUI.
#[derive(Debug, Args)]
pub(crate) struct AgentCliArgs {
    #[command(subcommand)]
    pub(crate) command: Option<AgentCommands>,
    /// Configured agent id; defaults to `agents.default_agent`
    #[arg(long, value_name = "ID")]
    pub(crate) agent: Option<String>,
    /// Wall-clock bound for a one-shot turn in seconds
    #[arg(long = "timeout", default_value_t = 300, value_name = "SECS")]
    pub(crate) timeout_secs: u64,
    /// Print a JSON object with the agent, session id, and text
    #[arg(long)]
    pub(crate) json: bool,
    /// One-shot prompt; piped stdin is appended when present. Use `--` to send
    /// a prompt that starts with a subcommand name.
    #[arg(value_name = "PROMPT", trailing_var_arg = true)]
    pub(crate) prompt: Vec<String>,
}

/// `ee ask [PROMPT...]` one-shot prompt options.
#[derive(Debug, Args)]
pub(crate) struct AskArgs {
    /// Configured agent id; defaults to `agents.default_agent`
    #[arg(long, value_name = "ID")]
    pub(crate) agent: Option<String>,
    /// Wall-clock bound for the turn in seconds
    #[arg(long = "timeout", default_value_t = 300, value_name = "SECS")]
    pub(crate) timeout_secs: u64,
    /// Print a JSON object with the agent, session id, and text
    #[arg(long)]
    pub(crate) json: bool,
    /// Prompt text; piped stdin is appended when present
    #[arg(value_name = "PROMPT", trailing_var_arg = true)]
    pub(crate) prompt: Vec<String>,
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

mod agent;
pub(crate) use agent::*;

#[derive(Debug, Subcommand)]
pub(crate) enum LanguageCommands {
    /// List effective merged runtime languages after layered config merge
    List {
        /// Directory whose ancestor `.ee.toml` layers should participate in merge
        #[arg(long, value_name = "DIR", conflicts_with = "file")]
        dir: Option<PathBuf>,
        /// File whose ancestor `.ee.toml` layers should participate in merge
        #[arg(long, value_name = "FILE", conflicts_with = "dir")]
        file: Option<PathBuf>,
    },
}

#[derive(Debug, Subcommand)]
pub(crate) enum PluginCommands {
    /// List installed plugins discovered from bundled and user plugin directories
    #[command(visible_alias = "ls")]
    List,
    /// Validate a v2 plugin manifest file or plugin directory
    Validate {
        /// Manifest file or plugin directory; defaults to every configured root
        #[arg(value_name = "PATH")]
        path: Option<PathBuf>,
    },
    /// Write the generated plugin manifest JSON Schema
    Schema {
        /// Schema output path
        #[arg(long, default_value = "schemas/plugin-manifest-v2.json", value_name = "FILE")]
        output: PathBuf,
    },
}

#[derive(Debug, Args)]
#[group(required = true, multiple = false)]
pub(crate) struct ConfigScopeArgs {
    /// Use user XDG config at ~/.config/ee/config.toml
    #[arg(long, visible_alias = "user", action = clap::ArgAction::SetTrue)]
    pub(crate) global: bool,
    /// Use config in current directory at ./.ee.toml
    #[arg(long, action = clap::ArgAction::SetTrue)]
    pub(crate) local: bool,
}

impl ConfigScopeArgs {
    pub(crate) fn scope(&self) -> config::ConfigScope {
        if self.global { config::ConfigScope::Global } else { config::ConfigScope::Local }
    }
}

#[derive(Debug, Subcommand)]
pub(crate) enum ConfigCommands {
    /// Run interactive configuration wizards
    #[command(hide = true)]
    Setup {
        #[command(subcommand)]
        command: ConfigSetupCommands,
    },
    /// Create a fully commented config template; default target is the user config
    Init {
        /// Create user XDG config at ~/.config/ee/config.toml (default)
        #[arg(long, visible_alias = "user", conflicts_with = "local", action = clap::ArgAction::SetTrue)]
        global: bool,
        /// Create the workspace config at ./.ee.toml instead
        #[arg(long, action = clap::ArgAction::SetTrue)]
        local: bool,
    },
    /// Show fully merged effective config for current directory
    Show {
        /// Print the merged config as JSON
        #[arg(long)]
        json: bool,
    },
    /// Read one key from chosen config file
    Get {
        #[command(flatten)]
        scope: ConfigScopeArgs,
        /// Dotted config key path, e.g. lsp.servers.rust.command
        key: String,
    },
    /// Set one key in chosen config file
    Set {
        #[command(flatten)]
        scope: ConfigScopeArgs,
        /// Dotted config key path, e.g. wrap_lines or lsp.servers.rust.command
        key: String,
        /// TOML value literal. Bare words become strings.
        value: String,
    },
}

#[derive(Debug, Subcommand)]
pub(crate) enum ConfigSetupCommands {
    /// Discover and configure an installed ACP agent server
    #[command(hide = true)]
    Agent {
        /// Write agent server configuration to the user config layer (default)
        #[arg(long, visible_alias = "global", conflicts_with = "local")]
        user: bool,
        /// Write to the workspace `.ee.toml` instead of the user config layer
        #[arg(long)]
        local: bool,
        /// Prompt for advanced agent options (timeouts, retries, critic setup)
        #[arg(long)]
        advanced: bool,
    },
    /// Add or remove MCP servers interactively
    #[command(hide = true)]
    Mcp {
        /// Write MCP server configuration to the user config layer (default)
        #[arg(long, visible_alias = "global", conflicts_with = "local")]
        user: bool,
        /// Write to the workspace `.ee.toml` instead of the user config layer
        #[arg(long)]
        local: bool,
    },
}

#[derive(Debug, Subcommand)]
pub(crate) enum RuntimeCommands {
    /// Show effective merged runtime languages after layered merge
    Languages,
    /// Materialize pinned grammar sources from the cargo registry
    Fetch {
        /// Fetch all configured runtime grammars
        #[arg(long, action = clap::ArgAction::SetTrue)]
        all: bool,
        /// Fetch only selected runtime languages
        #[arg(long = "language", value_name = "LANGUAGE")]
        languages: Vec<String>,
        /// Directory used to stage grammar source trees
        #[arg(long, value_name = "DIR")]
        source_root: Option<PathBuf>,
        /// Replace any existing staged source trees
        #[arg(long, action = clap::ArgAction::SetTrue)]
        force: bool,
        /// Print staged source directories instead of short references
        #[arg(short, long)]
        verbose: bool,
        /// Trust ancestor `.ee.toml` runtime grammar overrides in current workspace
        #[arg(long, action = clap::ArgAction::SetTrue)]
        trust_workspace: bool,
    },
    /// Build runtime grammar libraries and query assets
    Build {
        /// Build all configured runtime grammars
        #[arg(long, action = clap::ArgAction::SetTrue)]
        all: bool,
        /// Build only selected runtime languages
        #[arg(long = "language", value_name = "LANGUAGE")]
        languages: Vec<String>,
        /// Directory used to stage grammar source trees
        #[arg(long, value_name = "DIR")]
        source_root: Option<PathBuf>,
        /// Directory that will receive `grammars/` and `queries/`
        #[arg(long, value_name = "DIR")]
        output_root: Option<PathBuf>,
        /// Replace existing grammar libraries before rebuilding
        #[arg(long, action = clap::ArgAction::SetTrue)]
        force: bool,
        /// Skip host-side dynamic library load validation after compile
        #[arg(long, action = clap::ArgAction::SetTrue)]
        skip_load: bool,
        /// Exit non-zero when any selected grammar fails to fetch or build
        #[arg(long, action = clap::ArgAction::SetTrue)]
        strict: bool,
        /// Print full output paths instead of short references
        #[arg(short, long)]
        verbose: bool,
        /// Trust ancestor `.ee.toml` runtime grammar overrides in current workspace
        #[arg(long, action = clap::ArgAction::SetTrue)]
        trust_workspace: bool,
    },
    /// Install prebuilt grammar assets for selected languages
    Install {
        /// Install every configured runtime language
        #[arg(long, action = clap::ArgAction::SetTrue)]
        all: bool,
        /// Install only selected runtime languages
        #[arg(value_name = "LANGUAGE")]
        languages: Vec<String>,
        /// Install from a local language pack instead of downloading one
        #[arg(long, value_name = "FILE")]
        pack: Option<PathBuf>,
        /// Expected SHA-256 of the language pack
        #[arg(long = "sha256", value_name = "HEX")]
        sha256: Option<String>,
        /// Re-download and overwrite existing grammar libraries
        #[arg(long, action = clap::ArgAction::SetTrue)]
        force: bool,
        /// Print installed file paths
        #[arg(short, long)]
        verbose: bool,
    },
}

#[derive(Debug, Subcommand)]
pub(crate) enum FileCommands {
    /// Count line-feed bytes in a file like `wc -l`
    LineCheck {
        /// File to inspect
        #[arg(value_name = "FILE")]
        file: PathBuf,
    },
    /// Print first lines of a file like `head`
    Head {
        /// Number of lines to print
        #[arg(short = 'n', long = "lines", default_value_t = 10, value_name = "LINES")]
        lines: usize,
        /// File to inspect
        #[arg(value_name = "FILE")]
        file: PathBuf,
    },
    /// Print last lines of a file like `tail`
    Tail {
        /// Number of lines to print
        #[arg(short = 'n', long = "lines", default_value_t = 10, value_name = "LINES")]
        lines: usize,
        /// File to inspect
        #[arg(value_name = "FILE")]
        file: PathBuf,
    },
}

#[derive(Debug, Subcommand)]
pub(crate) enum SchemaCommands {
    /// Write generated config JSON Schema to schemas/
    Generate {
        /// Schema output path
        #[arg(long, default_value = "schemas/ee-config.schema.json", value_name = "FILE")]
        output: PathBuf,
    },
    /// Fail when checked-in config schema differs from generated output
    Check {
        /// Schema path to compare against generated output
        #[arg(long, default_value = "schemas/ee-config.schema.json", value_name = "FILE")]
        schema: PathBuf,
    },
}

#[derive(Debug, Subcommand)]
pub(crate) enum SecretsCommands {
    /// Create or replace a stored secret value
    Set {
        /// Canonical secret name (ASCII letters, digits, `.`, `_`, `-`)
        #[arg(value_name = "NAME")]
        name: String,
        /// Read the secret value from standard input instead of the hidden terminal prompt
        #[arg(long, action = clap::ArgAction::SetTrue)]
        stdin: bool,
    },
    /// Print a stored secret value
    Get {
        /// Canonical secret name
        #[arg(value_name = "NAME")]
        name: String,
        /// Allow printing the secret value to a terminal (never use on shared displays)
        #[arg(long, action = clap::ArgAction::SetTrue)]
        force: bool,
    },
    /// List stored secret names
    List,
    /// Delete a stored secret
    Delete {
        /// Canonical secret name
        #[arg(value_name = "NAME")]
        name: String,
    },
    /// Remove encrypted vault file; preserves OS-keychain key for a fresh future vault
    Reset,
    /// Report safe secrets-store state
    Status,
}
