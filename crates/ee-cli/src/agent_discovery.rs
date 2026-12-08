//! Offline-first discovery of local ACP agent executables.
//!
//! Two families are detected from the same bounded directory scan:
//! `ee-agent-*` provider binaries (which expose a setup manifest) and known
//! ACP CLIs that already speak the protocol. The scan never touches the
//! network, so a fresh install can open the in-TUI setup picker without a
//! registry round trip and the CLI wizard still finds external agents when
//! offline.

use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};

/// Hard cap so a directory with thousands of executables cannot flood the
/// picker or the setup list.
const MAX_DISCOVERED_AGENTS: usize = 64;

const AGENT_BIN_DIRECTORY: [&str; 2] = [".local", "bin"];

/// One executable that can serve ACP.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DiscoveredAgent {
    /// Stable setup id. `ee-agent-*` binaries use their binary stem; known
    /// CLIs use the ACP id they are published under.
    pub(crate) id: String,
    pub(crate) display_name: String,
    pub(crate) command: PathBuf,
    pub(crate) args: Vec<String>,
    pub(crate) kind: DiscoveredKind,
    /// Executable file name, kept for labels and manifest selection.
    pub(crate) file_name: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DiscoveredKind {
    /// `ee-agent-*` provider binary with a versioned setup manifest.
    EeAgent,
    /// Installed CLI that speaks ACP with a fixed launch command.
    KnownAcpCli,
}

struct KnownAcpCli {
    id: &'static str,
    display_name: &'static str,
    executables: &'static [&'static str],
    args: &'static [&'static str],
}

/// Known ACP-capable CLIs, using the launch arguments published by the ACP
/// registry. Claude and Codex are distributed as ACP adapter binaries; the
/// bare vendor CLIs are not detected because they do not speak ACP.
const KNOWN_ACP_CLIS: &[KnownAcpCli] = &[
    KnownAcpCli {
        id: "claude",
        display_name: "Claude Agent",
        executables: &["claude-agent-acp", "claude-code-acp"],
        args: &[],
    },
    KnownAcpCli { id: "codex", display_name: "Codex", executables: &["codex-acp"], args: &[] },
    KnownAcpCli {
        id: "opencode",
        display_name: "OpenCode",
        executables: &["opencode"],
        args: &["acp"],
    },
    KnownAcpCli {
        id: "gemini",
        display_name: "Gemini CLI",
        executables: &["gemini"],
        args: &["--acp"],
    },
    KnownAcpCli { id: "qwen", display_name: "Qwen Code", executables: &["qwen"], args: &["--acp"] },
    KnownAcpCli { id: "goose", display_name: "goose", executables: &["goose"], args: &["acp"] },
    KnownAcpCli { id: "cline", display_name: "Cline", executables: &["cline"], args: &["--acp"] },
    KnownAcpCli {
        id: "copilot",
        display_name: "GitHub Copilot",
        executables: &["copilot"],
        args: &["--acp"],
    },
];

/// Scans the running executable's directory, the two common user bin
/// directories, and every `$PATH` entry.
pub(crate) fn discover_local_agents() -> Vec<DiscoveredAgent> {
    let executable = std::env::current_exe().ok();
    let directories = agent_search_directories_from(
        dirs::home_dir(),
        std::env::var_os("PATH").as_deref(),
        executable.as_deref(),
    );
    discover_local_agents_in(&directories)
}

/// Pure scan over an ordered directory list. Earlier directories win on
/// duplicate ids, and unreadable directories are skipped so discovery stays
/// offline-safe.
pub(crate) fn discover_local_agents_in(directories: &[PathBuf]) -> Vec<DiscoveredAgent> {
    let mut agents = Vec::new();
    let mut seen_ids = BTreeSet::new();
    for directory in directories {
        if agents.len() >= MAX_DISCOVERED_AGENTS {
            break;
        }
        let Ok(entries) = fs::read_dir(directory) else {
            continue;
        };
        let mut paths = entries
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| is_executable_file(path))
            .collect::<Vec<_>>();
        // Directory iteration order is filesystem-dependent; sort so tests and
        // the picker order stay deterministic.
        paths.sort();
        for path in paths {
            if agents.len() >= MAX_DISCOVERED_AGENTS {
                break;
            }
            let Some(file_name) = path.file_name().and_then(OsStr::to_str).map(str::to_owned)
            else {
                continue;
            };
            let Some(agent) = candidate_from_file_name(&path, &file_name) else {
                continue;
            };
            // A provider binary and a vendor CLI may share the same real id
            // (`ee-agent-opencode` and `opencode`). Keep both; setup resolves
            // the collision with a numeric suffix on the server key.
            if seen_ids.insert((agent.kind as u8, agent.id.clone())) {
                agents.push(agent);
            }
        }
    }
    agents
}

/// Builds a candidate from one executable file name. `ee-agent-*` keeps its
/// stem as the provisional id; a setup manifest may later report a different
/// provider id, which the wizard and TUI setup prefer.
fn candidate_from_file_name(path: &Path, file_name: &str) -> Option<DiscoveredAgent> {
    let stem = Path::new(file_name).file_stem().and_then(OsStr::to_str)?;
    if let Some(suffix) = stem.strip_prefix("ee-agent-")
        && !suffix.is_empty()
    {
        return Some(DiscoveredAgent {
            id: suffix.to_owned(),
            display_name: suffix.replace(['-', '_'], " "),
            command: path.to_path_buf(),
            args: Vec::new(),
            kind: DiscoveredKind::EeAgent,
            file_name: file_name.to_owned(),
        });
    }
    let known = KNOWN_ACP_CLIS
        .iter()
        .find(|known| known.executables.iter().any(|name| name.eq_ignore_ascii_case(stem)))?;
    Some(DiscoveredAgent {
        id: known.id.to_owned(),
        display_name: known.display_name.to_owned(),
        command: path.to_path_buf(),
        args: known.args.iter().map(|arg| (*arg).to_owned()).collect(),
        kind: DiscoveredKind::KnownAcpCli,
        file_name: file_name.to_owned(),
    })
}

/// Every directory that can carry an agent executable: the two common user bin
/// directories, every `$PATH` entry, and the directory holding the running
/// `ee` binary (covers Cargo target/debug and packaged layouts).
fn agent_search_directories_from(
    home: Option<PathBuf>,
    path: Option<&OsStr>,
    executable: Option<&Path>,
) -> Vec<PathBuf> {
    let mut directories = Vec::new();
    // The directory holding the running `ee` binary wins: a packaged build or
    // Cargo target/debug ships its matching `ee-agent-*` binaries there, and
    // that pairing is more specific than an older `~/.local/bin` install.
    if let Some(parent) = executable.and_then(Path::parent) {
        directories.push(parent.to_path_buf());
    }
    if let Some(home) = home {
        directories.push(
            home.join(
                AGENT_BIN_DIRECTORY.iter().fold(PathBuf::new(), |path, part| path.join(part)),
            ),
        );
        directories.push(home.join(".cargo").join("bin"));
    }
    if let Some(path) = path {
        // Empty PATH entries mean "current directory" and relative entries
        // resolve against whatever cwd the host happens to have. Both would
        // let an untrusted workspace shadow trusted agent binaries.
        directories.extend(
            std::env::split_paths(path)
                .filter(|entry| !entry.as_os_str().is_empty() && entry.is_absolute()),
        );
    }
    let mut seen = BTreeSet::new();
    directories
        .into_iter()
        .filter(|directory| {
            let canonical = fs::canonicalize(directory).unwrap_or_else(|_| directory.clone());
            seen.insert(canonical)
        })
        .collect()
}

/// Bare vendor CLIs found on `$PATH` whose ACP adapter package is missing.
///
/// `claude`/`codex` themselves do not speak ACP, so discovery cannot offer
/// them as agents; naming the adapter keeps a fresh install from ending in a
/// bare "no agent detected" message.
pub(crate) fn bare_cli_adapter_hints() -> Vec<String> {
    const ADAPTERS: &[(&str, &str)] = &[("claude", "claude-code-acp"), ("codex", "codex-acp")];
    let executable = std::env::current_exe().ok();
    let directories = agent_search_directories_from(
        dirs::home_dir(),
        std::env::var_os("PATH").as_deref(),
        executable.as_deref(),
    );
    ADAPTERS
        .iter()
        .filter_map(|(cli, adapter)| {
            let found =
                directories.iter().any(|directory| is_executable_file(&directory.join(cli)));
            found.then(|| {
                format!("found bare `{cli}`; install `{adapter}` (ACP adapter) so ee can use it")
            })
        })
        .collect()
}

fn is_executable_file(path: &Path) -> bool {
    let Ok(metadata) = fs::metadata(path) else {
        return false;
    };
    if !metadata.is_file() {
        return false;
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        metadata.permissions().mode() & 0o111 != 0
    }

    #[cfg(not(unix))]
    {
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_executable(directory: &Path, name: &str) -> PathBuf {
        let path = directory.join(name);
        fs::write(&path, b"#!/bin/sh\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mut permissions = fs::metadata(&path).unwrap().permissions();
            permissions.set_mode(0o755);
            fs::set_permissions(&path, permissions).unwrap();
        }
        path
    }

    #[test]
    fn scans_current_exe_dir_local_bin_cargo_bin_and_path_in_order() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        let path_dir = temp.path().join("path");
        let exe_dir = temp.path().join("bin");
        for directory in
            [home.join(".local/bin"), home.join(".cargo/bin"), path_dir.clone(), exe_dir.clone()]
        {
            fs::create_dir_all(&directory).unwrap();
        }
        write_executable(&home.join(".local/bin"), "ee-agent-openrouter");
        write_executable(&home.join(".cargo/bin"), "ee-agent-opencode");
        write_executable(&path_dir, "opencode");
        write_executable(&exe_dir, "gemini");

        let directories = agent_search_directories_from(
            Some(home),
            Some(path_dir.as_os_str()),
            Some(&exe_dir.join("ee")),
        );
        let agents = discover_local_agents_in(&directories);
        let ids = agents.iter().map(|agent| agent.id.as_str()).collect::<Vec<_>>();
        assert_eq!(
            ids,
            ["gemini", "openrouter", "opencode", "opencode"],
            "the running ee binary's directory must win over ~/.local/bin"
        );
        let gemini = agents.iter().find(|agent| agent.id == "gemini").unwrap();
        assert_eq!(gemini.args, ["--acp"]);
        assert_eq!(gemini.kind, DiscoveredKind::KnownAcpCli);
        let opencode = agents
            .iter()
            .find(|agent| agent.kind == DiscoveredKind::KnownAcpCli && agent.id == "opencode")
            .unwrap();
        assert_eq!(opencode.args, ["acp"]);
    }

    #[test]
    fn relative_and_empty_path_entries_are_ignored() {
        use std::ffi::OsStr;
        let directories = agent_search_directories_from(
            None,
            Some(OsStr::new("relative-bin::/usr/local/bin")),
            None,
        );
        assert!(directories.iter().all(|directory| directory.is_absolute()));
        assert!(!directories.iter().any(|directory| directory.as_os_str().is_empty()));
    }

    #[test]
    fn duplicate_ids_keep_the_first_directory_and_ignore_non_executables() {
        let temp = tempfile::tempdir().unwrap();
        let first = temp.path().join("first");
        let second = temp.path().join("second");
        fs::create_dir_all(&first).unwrap();
        fs::create_dir_all(&second).unwrap();
        let first_path = write_executable(&first, "ee-agent-opencode");
        write_executable(&second, "ee-agent-opencode");
        fs::write(first.join("gemini"), b"not executable").unwrap();

        let agents = discover_local_agents_in(&[first, second]);
        assert_eq!(agents.len(), 1);
        assert_eq!(agents[0].id, "opencode");
        assert_eq!(agents[0].command, first_path);
    }

    #[test]
    fn claude_and_codex_adapters_map_to_their_acp_ids() {
        let temp = tempfile::tempdir().unwrap();
        write_executable(temp.path(), "claude-agent-acp");
        write_executable(temp.path(), "codex-acp");
        write_executable(temp.path(), "unrelated");
        let agents = discover_local_agents_in(&[temp.path().to_path_buf()]);
        let ids = agents.iter().map(|agent| agent.id.as_str()).collect::<Vec<_>>();
        assert_eq!(ids, ["claude", "codex"]);
        assert!(agents.iter().all(|agent| agent.args.is_empty()));
    }
}
