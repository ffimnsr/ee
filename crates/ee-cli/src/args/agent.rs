//! Agent, ask, and session command-line definitions.

use std::path::PathBuf;

use clap::{Args, Subcommand};

use super::harness::HarnessCommands;
use super::mcp::AgentMcpCommands;
use super::memory::AgentMemoryCommands;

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

#[derive(Debug, Subcommand)]
pub(crate) enum AgentCommands {
    /// Discover and configure an installed ACP agent server
    Setup(AgentSetupArgs),
    /// List configured agent servers
    #[command(visible_alias = "ls")]
    List(AgentListArgs),
    /// Add or replace one agent server without the interactive wizard
    Add(AgentAddArgs),
    /// Remove one configured agent server
    #[command(visible_alias = "delete")]
    Rm(AgentRemoveArgs),
    /// Connect once and verify the ACP handshake for one server
    Test(AgentTestArgs),
    /// Headless agent host — editor control plane: serves the remote JSON-RPC
    /// protocol to a web/driver client over stdio or WebSocket. `--mcp`
    /// serves the MCP control plane instead.
    Serve {
        /// Serve the remote JSON-RPC protocol over stdio (default transport)
        #[arg(long, action = clap::ArgAction::SetTrue)]
        stdio: bool,
        /// Serve the MCP control plane instead of the remote JSON-RPC protocol
        #[arg(long, action = clap::ArgAction::SetTrue)]
        mcp: bool,
        /// Serve over WebSocket + HTTP health/static on this address instead of stdio
        #[arg(long, value_name = "ADDR")]
        listen: Option<std::net::SocketAddr>,
        /// Bearer token file (0600) required for --listen; read per connection
        #[arg(long = "token-file", value_name = "FILE")]
        token_file: Option<PathBuf>,
        /// Static asset directory for the web client
        #[arg(long = "static-dir", value_name = "DIR")]
        static_dir: Option<PathBuf>,
        /// Single self-contained web client bundle served at /
        #[arg(long = "static-file", value_name = "FILE", conflicts_with = "static_dir")]
        static_file: Option<PathBuf>,
        /// Allow a non-loopback --listen address (use an SSH tunnel or TLS proxy)
        #[arg(long = "allow-remote", action = clap::ArgAction::SetTrue)]
        allow_remote: bool,
        /// Workspace root the headless handler may touch; repeat for multiple roots
        #[arg(long = "allow-root", value_name = "DIR")]
        allow_roots: Vec<PathBuf>,
        /// Remote approval posture: ask surfaces to the client, rules uses
        /// stored rules only, deny fails closed. Session modes still gate
        /// reads, writes, execute, and delegates
        #[arg(long = "permission-mode", value_name = "MODE")]
        permission_mode: Option<String>,
        /// Append remote decisions to this audit log instead of the state dir
        #[arg(long = "audit-log", value_name = "FILE")]
        audit_log: Option<PathBuf>,
        /// Enable durable per-session history under this directory
        #[arg(long = "session-log-dir", value_name = "DIR")]
        session_log_dir: Option<PathBuf>,
        /// How this headless host answers agent elicitation requests:
        /// decline (default), cancel, or accept-defaults
        #[arg(long = "headless-elicitation", value_name = "POLICY")]
        headless_elicitation: Option<String>,
    },

    /// Manage MCP server entries
    Mcp {
        #[command(subcommand)]
        command: AgentMcpCommands,
    },
    /// Recursive harness improvement loop
    Harness {
        #[command(subcommand)]
        command: HarnessCommands,
    },
    /// Run a bounded fresh-context Ralph loop until deterministic verification passes
    Ralph(AgentRalphArgs),
    /// Prune durable agent session history
    Sessions {
        #[command(subcommand)]
        command: AgentSessionsCommands,
    },
    /// Inspect and manage durable workspace memory and related stores
    Memory {
        #[command(subcommand)]
        command: AgentMemoryCommands,
    },
}

/// `ee agent setup` options.
#[derive(Debug, Args)]
pub(crate) struct AgentSetupArgs {
    /// Write agent server configuration to the user config layer (default)
    #[arg(long, visible_alias = "global", conflicts_with = "local")]
    pub(crate) user: bool,
    /// Write to the workspace `.ee.toml` instead of the user config layer
    #[arg(long)]
    pub(crate) local: bool,
    /// Prompt for advanced agent options (timeouts, retries, critic setup)
    #[arg(long)]
    pub(crate) advanced: bool,
}

impl AgentSetupArgs {
    pub(crate) fn user_scope(&self) -> bool {
        !self.local
    }
}

/// `ee agent list` options.
#[derive(Debug, Args, Default)]
pub(crate) struct AgentListArgs {
    /// Print machine-readable JSON
    #[arg(long)]
    pub(crate) json: bool,
    /// Only list servers from the user config layer
    #[arg(long, visible_alias = "global", conflicts_with = "local")]
    pub(crate) user: bool,
    /// Only list servers from the workspace config layer
    #[arg(long)]
    pub(crate) local: bool,
}

/// `ee agent add` options: non-interactive replacement for the wizard.
#[derive(Debug, Args)]
pub(crate) struct AgentAddArgs {
    /// Agent server id
    #[arg(value_name = "ID")]
    pub(crate) id: String,
    /// ACP executable
    #[arg(long, value_name = "COMMAND")]
    pub(crate) command: String,
    /// Executable argument; repeat as needed
    #[arg(long = "arg", value_name = "ARG")]
    pub(crate) args: Vec<String>,
    /// Environment variable as KEY=VALUE; repeat
    #[arg(long = "env", value_name = "KEY=VALUE")]
    pub(crate) env: Vec<String>,
    /// Working directory for the agent process
    #[arg(long, value_name = "DIR")]
    pub(crate) cwd: Option<PathBuf>,
    /// Make this server the default agent
    #[arg(long)]
    pub(crate) default: bool,
    /// Write to the user config layer (default)
    #[arg(long, visible_alias = "global", conflicts_with = "local")]
    pub(crate) user: bool,
    /// Write to the workspace `.ee.toml` instead of the user config layer
    #[arg(long)]
    pub(crate) local: bool,
}

/// `ee agent rm` options.
#[derive(Debug, Args)]
pub(crate) struct AgentRemoveArgs {
    /// Agent server id
    #[arg(value_name = "ID")]
    pub(crate) id: String,
    /// Remove from the user config layer (default)
    #[arg(long, visible_alias = "global", conflicts_with = "local")]
    pub(crate) user: bool,
    /// Remove from the workspace `.ee.toml` instead of the user config layer
    #[arg(long)]
    pub(crate) local: bool,
}

/// `ee agent test` options.
#[derive(Debug, Args)]
pub(crate) struct AgentTestArgs {
    /// Configured agent server id
    #[arg(value_name = "ID")]
    pub(crate) id: String,
    /// Wall-clock bound for the handshake in seconds
    #[arg(long = "timeout", default_value_t = 30, value_name = "SECS")]
    pub(crate) timeout_secs: u64,
    /// Print machine-readable JSON
    #[arg(long)]
    pub(crate) json: bool,
}

/// `ee agent sessions` subcommands.
#[derive(Debug, Subcommand)]
pub(crate) enum AgentSessionsCommands {
    /// List durable sessions across workspaces
    #[command(visible_alias = "ls")]
    List(AgentSessionsListArgs),
    /// Inspect one durable session by id (or unique prefix)
    Inspect(AgentSessionsTargetArgs),
    /// Export one session transcript as JSON
    Export(AgentSessionsExportArgs),
    /// Delete one durable session transcript
    #[command(visible_alias = "rm")]
    Delete(AgentSessionsDeleteArgs),
    /// Prune archived transcripts and provider session logs
    Prune(AgentSessionsPruneArgs),
}

/// `ee agent sessions list` options.
#[derive(Debug, Args)]
pub(crate) struct AgentSessionsListArgs {
    /// Only show sessions whose id, agent, or name contains this text
    #[arg(long, value_name = "TEXT")]
    pub(crate) filter: Option<String>,
    /// Print machine-readable JSON
    #[arg(long)]
    pub(crate) json: bool,
}

/// `ee agent sessions inspect` options.
#[derive(Debug, Args)]
pub(crate) struct AgentSessionsTargetArgs {
    /// Session id or unique id prefix
    #[arg(value_name = "SESSION_ID")]
    pub(crate) session: String,
    /// Print machine-readable JSON
    #[arg(long)]
    pub(crate) json: bool,
}

/// `ee agent sessions export` options.
#[derive(Debug, Args)]
pub(crate) struct AgentSessionsExportArgs {
    /// Session id or unique id prefix
    #[arg(value_name = "SESSION_ID")]
    pub(crate) session: String,
    /// Write to this file instead of stdout
    #[arg(long, value_name = "FILE")]
    pub(crate) output: Option<PathBuf>,
}

/// `ee agent sessions delete` options.
#[derive(Debug, Args)]
pub(crate) struct AgentSessionsDeleteArgs {
    /// Session id or unique id prefix
    #[arg(value_name = "SESSION_ID")]
    pub(crate) session: String,
    /// Delete without an interactive confirmation
    #[arg(long, action = clap::ArgAction::SetTrue)]
    pub(crate) yes: bool,
}

/// `ee agent sessions prune` options.
#[derive(Debug, Args)]
pub(crate) struct AgentSessionsPruneArgs {
    /// Remove entries not updated in this many days (default 30)
    #[arg(long = "older-than-days", default_value_t = 30, value_name = "DAYS")]
    pub(crate) older_than_days: u64,
    /// Remove every inactive entry regardless of age
    #[arg(long, action = clap::ArgAction::SetTrue)]
    pub(crate) all: bool,
    /// Report candidates without deleting anything
    #[arg(long, action = clap::ArgAction::SetTrue)]
    pub(crate) dry_run: bool,
}

/// `ee agent ralph` options.
#[derive(Debug, Args)]
pub(crate) struct AgentRalphArgs {
    /// Goal prompt (alternative to positional GOAL or --prompt-file)
    #[arg(short = 'p', long, value_name = "TEXT")]
    pub(crate) prompt: Option<String>,
    /// File containing the goal prompt (alternative to --prompt / positional GOAL)
    #[arg(long = "prompt-file", value_name = "FILE")]
    pub(crate) prompt_file: Option<PathBuf>,
    /// Maximum fresh-context outer iterations (1..=50)
    #[arg(short = 'n', long = "max-iterations", visible_alias = "max", default_value_t = 5)]
    pub(crate) max_iterations: usize,
    /// Consecutive stalled/identical non-passing iterations before aborting (1..=10)
    #[arg(long, default_value_t = 2)]
    pub(crate) stalled: usize,
    /// Deterministic verification command that must exit 0 after an iteration
    #[arg(long, value_name = "CMD")]
    pub(crate) verify: Option<String>,
    /// Optional completion promise token (`<promise>TOKEN</promise>`)
    #[arg(long, value_name = "TOKEN")]
    pub(crate) promise: Option<String>,
    /// Workspace root directory to operate on (defaults to current directory)
    #[arg(long, default_value = ".", value_name = "DIR")]
    pub(crate) workspace: PathBuf,
    /// Configured agent server id (defaults to configured default agent)
    #[arg(long, value_name = "ID")]
    pub(crate) agent: Option<String>,
    /// Optional model id override for the Ralph session
    #[arg(long, value_name = "ID")]
    pub(crate) model: Option<String>,
    /// Optional reasoning effort override for the Ralph session
    #[arg(long, value_name = "LEVEL")]
    pub(crate) effort: Option<String>,
    /// Headless permission posture (`rules`, `deny`, or `ask`; defaults to `rules`)
    #[arg(long = "permission-mode", value_name = "MODE")]
    pub(crate) permission_mode: Option<String>,
    /// Overall wall-clock timeout in seconds (defaults to 3600)
    #[arg(long = "timeout", default_value_t = 3_600, value_name = "SECONDS")]
    pub(crate) timeout_secs: u64,
    /// Validate inputs and print the resolved `/ralph` plan without calling a model
    #[arg(long = "dry-run", action = clap::ArgAction::SetTrue)]
    pub(crate) dry_run: bool,
    /// Print machine-readable JSON output
    #[arg(long, action = clap::ArgAction::SetTrue)]
    pub(crate) json: bool,
    /// Goal prompt (positional alternative to --prompt / --prompt-file)
    #[arg(value_name = "GOAL", trailing_var_arg = true)]
    pub(crate) goal: Vec<String>,
}
