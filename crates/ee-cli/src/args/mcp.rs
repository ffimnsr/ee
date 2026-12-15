//! MCP server and trust command-line definitions.

use std::path::PathBuf;

use clap::{Args, Subcommand, ValueEnum};

/// `ee agent mcp trust <id>` options.
#[derive(Debug, Args)]
pub(crate) struct AgentMcpTrustArgs {
    /// MCP server id
    #[arg(value_name = "ID")]
    pub(crate) id: String,
    /// Transport to grant; defaults to all
    #[arg(long, value_enum, default_value = "all")]
    pub(crate) transport: McpTrustTransport,
    /// Pin every advertised tool with annotation-derived classes; explicit
    /// --read/... flags override individual tools
    #[arg(long = "all-tools")]
    pub(crate) all_tools: bool,
    /// Trust the canonical transport without per-tool schema pins; live tools
    /// are classified from their annotations (external servers only)
    #[arg(long, conflicts_with = "all_tools")]
    pub(crate) unrestricted: bool,
    /// Pin exact tool names as read
    #[arg(long = "read", value_name = "TOOL")]
    pub(crate) read: Vec<String>,
    /// Pin exact tool names as write-create
    #[arg(long = "create", value_name = "TOOL")]
    pub(crate) create: Vec<String>,
    /// Pin exact tool names as write-modify
    #[arg(long = "write", value_name = "TOOL")]
    pub(crate) write: Vec<String>,
    /// Pin exact tool names as delete
    #[arg(long = "delete", value_name = "TOOL")]
    pub(crate) delete: Vec<String>,
    /// Pin exact tool names as execute
    #[arg(long = "execute-tool", value_name = "TOOL")]
    pub(crate) execute_tool: Vec<String>,
}

/// `ee agent mcp revoke <id>` options.
#[derive(Debug, Args)]
pub(crate) struct AgentMcpRevokeArgs {
    /// MCP server id
    #[arg(value_name = "ID")]
    pub(crate) id: String,
    /// Transport to revoke; defaults to all
    #[arg(long, value_enum, default_value = "all")]
    pub(crate) transport: McpTrustTransport,
}

/// `ee agent mcp inspect <id>` options.
#[derive(Debug, Args)]
pub(crate) struct AgentMcpInspectArgs {
    /// MCP server id
    #[arg(value_name = "ID")]
    pub(crate) id: String,
    /// Print machine-readable JSON
    #[arg(long)]
    pub(crate) json: bool,
}

/// `ee do agent mcp` subcommands for server config management.
#[derive(Debug, Subcommand)]
pub(crate) enum AgentMcpCommands {
    /// Add or replace one MCP server entry
    Add(AgentMcpAddArgs),
    /// List configured MCP servers
    List(AgentMcpListArgs),
    /// Remove one MCP server entry
    Rm(AgentMcpRemoveArgs),
    /// Open the interactive MCP setup wizard
    Setup(AgentMcpSetupArgs),
    /// Grant trust for one MCP server's pinned tools
    Trust(AgentMcpTrustArgs),
    /// Revoke trust for one MCP server
    Revoke(AgentMcpRevokeArgs),
    /// Inspect one configured external MCP server's tool surface
    Inspect(AgentMcpInspectArgs),
}

/// `ee do agent mcp setup` options.
#[derive(Debug, Args)]
pub(crate) struct AgentMcpSetupArgs {
    /// Manage the user config layer (default)
    #[arg(long, visible_alias = "global", conflicts_with = "local")]
    pub(crate) user: bool,
    /// Manage the workspace `.ee.toml` layer instead
    #[arg(long)]
    pub(crate) local: bool,
}

impl AgentMcpSetupArgs {
    pub(crate) fn user_scope(&self) -> bool {
        !self.local
    }
}

/// `ee do agent mcp add` options.
#[derive(Debug, Args)]
pub(crate) struct AgentMcpAddArgs {
    /// MCP server id
    #[arg(value_name = "ID")]
    pub(crate) id: String,
    /// stdio executable to launch
    #[arg(long, value_name = "COMMAND", conflicts_with = "url")]
    pub(crate) command: Option<String>,
    /// stdio argument; repeat as needed
    #[arg(long = "arg", value_name = "ARG")]
    pub(crate) args: Vec<String>,
    /// stdio environment variable as KEY=VALUE; repeat. Secret values must be secret:// references
    #[arg(long = "env", value_name = "KEY=VALUE")]
    pub(crate) env: Vec<String>,
    /// stdio working directory
    #[arg(long, value_name = "DIR", conflicts_with = "url")]
    pub(crate) cwd: Option<PathBuf>,
    /// Streamable HTTP endpoint URL
    #[arg(long, value_name = "URL", conflicts_with = "command")]
    pub(crate) url: Option<String>,
    /// Streamable HTTP header as KEY=VALUE; repeat. Secret values must be secret:// references
    #[arg(long = "header", value_name = "KEY=VALUE")]
    pub(crate) headers: Vec<String>,
    /// Streamable HTTP request timeout in milliseconds
    #[arg(long = "timeout-ms", value_name = "MS")]
    pub(crate) timeout_ms: Option<u64>,
    /// Prompt hidden for this env/header value and store it as a secret:// reference; repeat
    #[arg(long = "prompt-secret", value_name = "NAME")]
    pub(crate) prompt_secret: Vec<String>,
    /// Write to the user config layer (default)
    #[arg(long, visible_alias = "global", conflicts_with = "local")]
    pub(crate) user: bool,
    /// Write to the workspace `.ee.toml` layer instead
    #[arg(long)]
    pub(crate) local: bool,
}

/// `ee do agent mcp list` options.
#[derive(Debug, Args, Default)]
pub(crate) struct AgentMcpListArgs {
    /// List only the user config layer instead of the merged effective config
    #[arg(long, visible_alias = "global", conflicts_with = "local")]
    pub(crate) user: bool,
    /// List only the workspace config layer instead of the merged effective config
    #[arg(long)]
    pub(crate) local: bool,
    /// Print machine-readable JSON
    #[arg(long)]
    pub(crate) json: bool,
}

/// `ee do agent mcp rm` options.
#[derive(Debug, Args)]
pub(crate) struct AgentMcpRemoveArgs {
    /// MCP server id to remove
    #[arg(value_name = "ID")]
    pub(crate) id: String,
    /// Remove from the user config layer (default)
    #[arg(long, visible_alias = "global", conflicts_with = "local")]
    pub(crate) user: bool,
    /// Remove from the workspace `.ee.toml` layer instead
    #[arg(long)]
    pub(crate) local: bool,
}

#[derive(Debug, Subcommand)]
pub(crate) enum McpTrustCommands {
    /// Discover one configured external MCP server's tools and schema digests
    Tools {
        /// MCP server id to inspect; required, no implicit default
        #[arg(long, value_name = "SERVER")]
        server: String,
    },
    /// Grant trust for one MCP server's pinned tools
    Grant {
        /// MCP server id to trust; required, no implicit default
        #[arg(long, value_name = "SERVER")]
        server: String,
        /// Transport to grant; defaults to all. External servers must match
        /// their configured transport; ACP applies to the built-in ee server.
        #[arg(long, value_enum, default_value = "all")]
        transport: McpTrustTransport,
        /// External server only: pin every advertised tool with
        /// annotation-derived classes; --read refines exact tools for Ask/Plan
        #[arg(long = "all-tools")]
        all_tools: bool,
        /// External server only: trust the canonical transport without
        /// per-tool schema pins; live tools are classified from annotations
        #[arg(long, conflicts_with = "all_tools")]
        unrestricted: bool,
        /// External server: pin exact tool names as read (Ask/Plan/Write)
        #[arg(long = "read", value_name = "TOOL")]
        read: Vec<String>,
        /// External server: pin exact tool names as write-create (Write mode)
        #[arg(long = "create", value_name = "TOOL")]
        create: Vec<String>,
        /// External server: pin exact tool names as write-modify (Write mode)
        #[arg(long = "write", value_name = "TOOL")]
        write: Vec<String>,
        /// External server: pin exact tool names as delete (Write mode)
        #[arg(long = "delete", value_name = "TOOL")]
        delete: Vec<String>,
        /// External server: pin exact tool names as execute (Write mode)
        #[arg(long = "execute-tool", value_name = "TOOL")]
        execute_tool: Vec<String>,
    },
    /// Revoke trust for one MCP server
    Revoke {
        /// MCP server id to revoke; required, no implicit default
        #[arg(long, value_name = "SERVER")]
        server: String,
        /// Transport to revoke; defaults to all. External servers filter by
        /// their stdio or streamable-http fingerprint.
        #[arg(long, value_enum, default_value = "all")]
        transport: McpTrustTransport,
    },
    /// Print recorded MCP server trust grants
    Status {
        /// Restrict output to one server id
        #[arg(long, value_name = "SERVER")]
        server: Option<String>,
    },
}

/// Transport selector for MCP server trust commands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub(crate) enum McpTrustTransport {
    Stdio,
    Acp,
    StreamableHttp,
    All,
}
