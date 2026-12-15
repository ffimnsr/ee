//! Agent workspace memory command-line definitions.

use std::path::PathBuf;

use clap::{Args, Subcommand};

/// `ee do agent memory` subcommands.
#[derive(Debug, Subcommand)]
pub(crate) enum AgentMemoryCommands {
    /// Show the unified memory architecture and store counts
    Status {
        /// Print machine-readable JSON
        #[arg(long)]
        json: bool,
    },
    /// List active workspace facts
    List(AgentMemoryListArgs),
    /// Apply configured retention to expired and historical facts
    Prune,
    /// Delete every stored fact in this workspace
    Clear(AgentMemoryClearArgs),
    /// Show one active fact by key
    Show(AgentMemoryShowArgs),
    /// Delete every stored version of one key
    Forget(AgentMemoryForgetArgs),
    /// Retract one active fact while preserving retained history
    Retract(AgentMemoryForgetArgs),
    /// Export this workspace's facts as versioned JSON
    Export(AgentMemoryExportArgs),
    /// Import a versioned export into this workspace
    Import(AgentMemoryImportArgs),
    /// Persisted session notes: list, show, or delete
    Notes(AgentMemoryNotesArgs),
    /// Curated markdown memories: list or delete
    Curated(AgentMemoryCuratedArgs),
    /// Harness experience entries: list or delete
    Experience(AgentMemoryExperienceArgs),
}

/// `ee do agent memory notes` subcommands.
#[derive(Debug, Args)]
pub(crate) struct AgentMemoryNotesArgs {
    #[command(subcommand)]
    pub(crate) action: AgentMemoryNotesAction,
}

#[derive(Debug, Subcommand)]
pub(crate) enum AgentMemoryNotesAction {
    /// List notes across every scope
    List {
        /// Print machine-readable JSON
        #[arg(long)]
        json: bool,
    },
    /// Show one note
    Show {
        /// Note scope
        scope: String,
        /// Note key
        key: String,
    },
    /// Delete one note from the persisted store
    Delete {
        /// Note scope
        scope: String,
        /// Note key
        key: String,
        /// Confirm the destructive change
        #[arg(long, action = clap::ArgAction::SetTrue)]
        yes: bool,
    },
}

/// `ee do agent memory curated` subcommands.
#[derive(Debug, Args)]
pub(crate) struct AgentMemoryCuratedArgs {
    #[command(subcommand)]
    pub(crate) action: AgentMemoryCuratedAction,
}

#[derive(Debug, Subcommand)]
pub(crate) enum AgentMemoryCuratedAction {
    /// List curated markdown memories
    List {
        /// Print machine-readable JSON
        #[arg(long)]
        json: bool,
    },
    /// Delete one curated memory entry
    Delete {
        /// Memory entry name
        name: String,
        /// Restrict deletion to the user or workspace scope
        #[arg(long, value_name = "SCOPE")]
        scope: Option<String>,
        /// Confirm the destructive change
        #[arg(long, action = clap::ArgAction::SetTrue)]
        yes: bool,
    },
}

/// `ee do agent memory experience` subcommands.
#[derive(Debug, Args)]
pub(crate) struct AgentMemoryExperienceArgs {
    #[command(subcommand)]
    pub(crate) action: AgentMemoryExperienceAction,
}

#[derive(Debug, Subcommand)]
pub(crate) enum AgentMemoryExperienceAction {
    /// List harness experience entries
    List {
        /// Only list entries in this domain
        #[arg(long, value_name = "DOMAIN")]
        domain: Option<String>,
        /// Print machine-readable JSON
        #[arg(long)]
        json: bool,
    },
    /// Delete one experience entry and its archived harness
    Delete {
        /// Experience domain
        domain: String,
        /// Entry sequence number
        seq: u64,
        /// Confirm the destructive change
        #[arg(long, action = clap::ArgAction::SetTrue)]
        yes: bool,
    },
}

/// `ee do agent memory list` options.
#[derive(Debug, Args)]
pub(crate) struct AgentMemoryListArgs {
    /// Maximum facts to print
    #[arg(long, default_value_t = 50, value_name = "N")]
    pub(crate) limit: usize,
    /// Rank active facts by a text query instead of listing by key
    #[arg(long, value_name = "TEXT")]
    pub(crate) query: Option<String>,
    /// Print machine-readable JSON
    #[arg(long)]
    pub(crate) json: bool,
}

/// `ee do agent memory clear` options.
#[derive(Debug, Args)]
pub(crate) struct AgentMemoryClearArgs {
    /// Confirm deletion of every stored fact
    #[arg(long, action = clap::ArgAction::SetTrue)]
    pub(crate) yes: bool,
}

/// `ee do agent memory show` options.
#[derive(Debug, Args)]
pub(crate) struct AgentMemoryShowArgs {
    /// Exact fact key
    #[arg(value_name = "KEY")]
    pub(crate) key: String,
    /// Print machine-readable JSON
    #[arg(long)]
    pub(crate) json: bool,
}

/// `ee do agent memory forget|retract` options.
#[derive(Debug, Args)]
pub(crate) struct AgentMemoryForgetArgs {
    /// Exact fact key
    #[arg(value_name = "KEY")]
    pub(crate) key: String,
    /// Confirm the destructive change
    #[arg(long, action = clap::ArgAction::SetTrue)]
    pub(crate) yes: bool,
}

/// `ee do agent memory export` options.
#[derive(Debug, Args)]
pub(crate) struct AgentMemoryExportArgs {
    /// Write JSON to this file instead of stdout
    #[arg(long, value_name = "FILE")]
    pub(crate) output: Option<PathBuf>,
    /// Include fact values in the export
    #[arg(long, action = clap::ArgAction::SetTrue)]
    pub(crate) with_values: bool,
}

/// `ee do agent memory import` options.
#[derive(Debug, Args)]
pub(crate) struct AgentMemoryImportArgs {
    /// Versioned export JSON file
    #[arg(value_name = "FILE")]
    pub(crate) path: PathBuf,
    /// Confirm importing the file
    #[arg(long, action = clap::ArgAction::SetTrue)]
    pub(crate) yes: bool,
}
