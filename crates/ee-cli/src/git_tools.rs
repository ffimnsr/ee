//! Git `difftool` / `mergetool` configuration helper.
//!
//! Shared by `ee config git-tools` (print/install) and `ee doctor` visibility.

use std::path::{Path, PathBuf};

pub(crate) const GIT_DIFF_TOOL_CMD: &str =
    "ee diff --tool --path \"$MERGED\" \"$LOCAL\" \"$REMOTE\"";
pub(crate) const GIT_MERGE_TOOL_CMD: &str =
    "ee merge --base \"$BASE\" --local \"$LOCAL\" --remote \"$REMOTE\" --output \"$MERGED\"";

/// Scope for `ee config git-tools --install`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum GitToolsScope {
    Global,
    Local,
}

/// One `git config` entry installed for ee.
pub(crate) struct GitToolEntry {
    pub(crate) key: &'static str,
    pub(crate) value: &'static str,
}

pub(crate) const GIT_TOOL_ENTRIES: [GitToolEntry; 6] = [
    GitToolEntry { key: "diff.tool", value: "ee" },
    GitToolEntry { key: "difftool.trustExitCode", value: "true" },
    GitToolEntry { key: "difftool.ee.cmd", value: GIT_DIFF_TOOL_CMD },
    GitToolEntry { key: "merge.tool", value: "ee" },
    GitToolEntry { key: "mergetool.ee.cmd", value: GIT_MERGE_TOOL_CMD },
    GitToolEntry { key: "mergetool.ee.trustExitCode", value: "true" },
];

/// Renders the `.gitconfig` snippet printed by `ee config git-tools --print`.
pub(crate) fn git_tools_config_snippet() -> String {
    format!(
        "[diff]\n\ttool = ee\n[difftool]\n\ttrustExitCode = true\n[difftool \"ee\"]\n\tcmd = {GIT_DIFF_TOOL_CMD}\n[merge]\n\ttool = ee\n[mergetool \"ee\"]\n\tcmd = {GIT_MERGE_TOOL_CMD}\n\ttrustExitCode = true\n"
    )
}

/// Writes the ee Git tool entries to the chosen config scope.
pub(crate) fn install_git_tools(scope: GitToolsScope) -> Result<String, String> {
    let mut config = open_writable_config(scope)?;
    for entry in &GIT_TOOL_ENTRIES {
        config
            .set_str(entry.key, entry.value)
            .map_err(|error| format!("cannot set Git config `{}`: {error}", entry.key))?;
    }
    Ok(match scope {
        GitToolsScope::Global => String::from("installed Git tools config (global)"),
        GitToolsScope::Local => String::from("installed Git tools config (local repository)"),
    })
}

fn open_writable_config(scope: GitToolsScope) -> Result<git2::Config, String> {
    match scope {
        GitToolsScope::Global => {
            git2::Config::open_default().map_err(|error| format!("cannot open Git config: {error}"))
        }
        GitToolsScope::Local => {
            let cwd = std::env::current_dir()
                .map_err(|error| format!("cannot resolve current directory: {error}"))?;
            let repo = git2::Repository::discover(&cwd)
                .map_err(|error| format!("not inside a Git repository: {error}"))?;
            let config_path = repo.path().join("config");
            git2::Config::open(&config_path)
                .map_err(|error| format!("cannot open {}: {error}", config_path.display()))
        }
    }
}

/// Effective git tool configuration observed by `ee doctor`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct GitToolsStatus {
    pub(crate) diff_tool: Option<String>,
    pub(crate) merge_tool: Option<String>,
    pub(crate) difftool_cmd: Option<String>,
    pub(crate) difftool_trust_exit_code: Option<bool>,
    pub(crate) mergetool_cmd: Option<String>,
    pub(crate) mergetool_trust_exit_code: Option<bool>,
}

impl GitToolsStatus {
    /// Reads effective Git config (local repository overrides global).
    pub(crate) fn detect() -> Self {
        let config = open_effective_config();
        let Some(config) = config else { return Self::default() };
        Self {
            diff_tool: config.get_string("diff.tool").ok(),
            merge_tool: config.get_string("merge.tool").ok(),
            difftool_cmd: config.get_string("difftool.ee.cmd").ok(),
            difftool_trust_exit_code: config.get_bool("difftool.trustExitCode").ok(),
            mergetool_cmd: config.get_string("mergetool.ee.cmd").ok(),
            mergetool_trust_exit_code: config.get_bool("mergetool.ee.trustExitCode").ok(),
        }
    }

    /// Whether all ee diff/merge tool entries are installed as expected.
    pub(crate) fn configured(&self) -> bool {
        self.diff_tool.as_deref() == Some("ee")
            && self.merge_tool.as_deref() == Some("ee")
            && self.difftool_cmd.as_deref() == Some(GIT_DIFF_TOOL_CMD)
            && self.difftool_trust_exit_code == Some(true)
            && self.mergetool_cmd.as_deref() == Some(GIT_MERGE_TOOL_CMD)
            && self.mergetool_trust_exit_code == Some(true)
    }
}

fn open_effective_config() -> Option<git2::Config> {
    if let Ok(cwd) = std::env::current_dir()
        && let Ok(repo) = git2::Repository::discover(cwd)
        && let Ok(config) = repo.config()
    {
        return Some(config);
    }
    git2::Config::open_default().ok()
}

/// Resolves a possibly-relative CLI path against `cwd`, then the repo root.
pub(crate) fn resolve_cli_path(cwd: &Path, path: &Path) -> PathBuf {
    if path.is_absolute() {
        return path.to_path_buf();
    }
    let direct = cwd.join(path);
    if direct.exists() {
        return direct;
    }
    if let Ok(repo) = git2::Repository::discover(cwd)
        && let Some(workdir) = repo.workdir()
    {
        let candidate = workdir.join(path);
        if candidate.exists() {
            return candidate;
        }
    }
    direct
}
