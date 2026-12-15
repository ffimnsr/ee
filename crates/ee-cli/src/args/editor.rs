//! Editor utility command-line definitions.

use std::path::PathBuf;

use clap::{Args, Subcommand};

use crate::config;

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
