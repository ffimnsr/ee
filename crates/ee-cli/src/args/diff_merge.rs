//! CLI arguments for `ee diff`, `ee merge`, and `ee config git-tools`.

use std::ffi::OsString;
use std::path::PathBuf;

use clap::Args;

fn os_string_arg() -> clap::builder::ValueParser {
    clap::builder::OsStringValueParser::new().into()
}

/// `ee diff [OPTIONS] [PATH|REV]...`
#[derive(Debug, Clone, PartialEq, Eq, Args, Default)]
pub(crate) struct DiffArgs {
    /// Compare the staged index against HEAD instead of the working tree
    #[arg(long, visible_alias = "cached", action = clap::ArgAction::SetTrue)]
    pub(crate) staged: bool,
    /// Compare two files or directories without requiring a repository
    #[arg(long = "no-index", action = clap::ArgAction::SetTrue)]
    pub(crate) no_index: bool,
    /// Git difftool mode: `--tool [--path MERGED] LOCAL REMOTE`
    #[arg(long, action = clap::ArgAction::SetTrue)]
    pub(crate) tool: bool,
    /// Original repository path for difftool titles and language detection
    #[arg(long, value_name = "PATH", value_parser = os_string_arg())]
    pub(crate) path: Option<OsString>,
    /// Force the unified layout
    #[arg(long, conflicts_with = "side_by_side", action = clap::ArgAction::SetTrue)]
    pub(crate) unified: bool,
    /// Force the side-by-side layout
    #[arg(long, action = clap::ArgAction::SetTrue)]
    pub(crate) side_by_side: bool,
    /// File paths, a revision, a `revA..revB` / `revA...revB` range, or tool paths
    #[arg(value_name = "PATH")]
    pub(crate) args: Vec<PathBuf>,
}

/// `ee merge [OPTIONS] [PATH]...`
#[derive(Debug, Clone, PartialEq, Eq, Args, Default)]
pub(crate) struct MergeArgs {
    /// Merge base (common ancestor) file for explicit mergetool mode
    #[arg(long, value_name = "FILE", value_parser = os_string_arg())]
    pub(crate) base: Option<OsString>,
    /// Local (ours) side file for explicit mergetool mode
    #[arg(long, value_name = "FILE", value_parser = os_string_arg())]
    pub(crate) local: Option<OsString>,
    /// Remote (theirs) side file for explicit mergetool mode
    #[arg(long, value_name = "FILE", value_parser = os_string_arg())]
    pub(crate) remote: Option<OsString>,
    /// Output merged file for explicit mergetool mode
    #[arg(long, value_name = "FILE", value_parser = os_string_arg())]
    pub(crate) output: Option<OsString>,
    /// Conflict file, repo conflict discovery, or mergetool positional paths
    #[arg(value_name = "PATH")]
    pub(crate) args: Vec<PathBuf>,
}

/// `ee config git-tools [--print | --install [--global | --local]]`
#[derive(Debug, Clone, PartialEq, Eq, Args, Default)]
pub(crate) struct GitToolsArgs {
    /// Print the Git configuration entries for ee diff/merge tools
    #[arg(long, conflicts_with = "install", action = clap::ArgAction::SetTrue)]
    pub(crate) print: bool,
    /// Install the Git diff/merge tool entries into Git config
    #[arg(long, action = clap::ArgAction::SetTrue)]
    pub(crate) install: bool,
    /// Write to the global user Git config (default for --install)
    #[arg(long, conflicts_with = "local", action = clap::ArgAction::SetTrue)]
    pub(crate) global: bool,
    /// Write to the current repository's local Git config
    #[arg(long, action = clap::ArgAction::SetTrue)]
    pub(crate) local: bool,
}
