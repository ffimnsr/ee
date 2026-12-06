//! Shared bounded workspace-instruction discovery.
//!
//! Both the orchestrator prompt and the editor `ee_project_instructions` MCP
//! tool use this loader so candidate names, ancestor order, canonicalization,
//! symlink-escape rejection, and per-source caps stay identical. Frontends
//! apply their own redaction/sanitization to the returned text.

use std::io::Read as _;
use std::path::{Path, PathBuf};

/// Instruction candidates loaded from every directory in the ancestor chain.
pub const INSTRUCTION_CANDIDATES: &[&str] =
    &["AGENTS.md", "CLAUDE.md", "AGENTS.local.md", "CLAUDE.local.md"];

/// Instruction candidates loaded only from a workspace root.
pub const ROOT_INSTRUCTION_CANDIDATES: &[&str] = &["RULE.md", ".ee.toml"];

/// Combined byte budget for one rendered instruction snapshot.
pub const INSTRUCTION_TOTAL_BYTES: usize = 64 * 1024;
/// Per-source read ceiling before source truncation.
pub const INSTRUCTION_SOURCE_BYTES: usize = 1024 * 1024;

/// Directory names whose subtrees are never searched for instructions.
const SKIPPED_DIRECTORIES: &[&str] = &[".git"];

/// One bounded instruction file read from a workspace.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstructionSource {
    /// Canonical path used as the source identity.
    pub canonical_path: PathBuf,
    /// Root-relative path shown to the model.
    pub display_path: String,
    /// UTF-8 lossy content, capped at [`INSTRUCTION_SOURCE_BYTES`].
    pub content: String,
    /// Full source byte length before the read cap.
    pub original_bytes: usize,
    /// Whether the read cap truncated the source.
    pub source_truncated: bool,
}

/// Loads one candidate file, rejecting paths that escape `root`.
#[must_use]
pub fn load_instruction_source(path: &Path, root: &Path) -> Option<InstructionSource> {
    let canonical_root = canonical_or_owned(root);
    let canonical = std::fs::canonicalize(path).ok()?;
    if !canonical.starts_with(&canonical_root) {
        return None;
    }
    let metadata = std::fs::metadata(&canonical).ok()?;
    if !metadata.is_file() {
        return None;
    }
    let mut file = std::fs::File::open(&canonical).ok()?;
    let mut bytes = Vec::new();
    file.by_ref().take((INSTRUCTION_SOURCE_BYTES + 1) as u64).read_to_end(&mut bytes).ok()?;
    let source_truncated = bytes.len() > INSTRUCTION_SOURCE_BYTES;
    if source_truncated {
        bytes.truncate(INSTRUCTION_SOURCE_BYTES);
    }
    let original_bytes = if source_truncated {
        usize::try_from(metadata.len()).unwrap_or(bytes.len())
    } else {
        bytes.len()
    };
    let content = String::from_utf8_lossy(&bytes).into_owned();
    if content.trim().is_empty() {
        return None;
    }
    Some(InstructionSource {
        display_path: display_path(&canonical, &canonical_root),
        content,
        original_bytes,
        source_truncated,
        canonical_path: canonical,
    })
}

/// Discovers instruction sources for every workspace root, broad to specific.
///
/// Each root walks its ancestor chain down to `cwd` when `cwd` is inside the
/// root; otherwise only the root itself is searched. Root-only candidates are
/// loaded from the root directory.
#[must_use]
pub fn discover_instruction_sources(
    cwd: &Path,
    workspace_roots: &[PathBuf],
) -> Vec<InstructionSource> {
    let cwd = canonical_or_owned(cwd);
    let mut roots: Vec<PathBuf> = if workspace_roots.is_empty() {
        vec![cwd.clone()]
    } else {
        workspace_roots.iter().map(|root| canonical_or_owned(root)).collect()
    };
    roots.sort();
    roots.dedup();

    let mut seen_directories = Vec::new();
    let mut sources = Vec::new();
    for root in roots {
        let directories =
            if cwd.starts_with(&root) { ancestors(&root, &cwd) } else { vec![root.clone()] };
        for directory in directories {
            if skipped_path(&directory) || seen_directories.contains(&directory) {
                continue;
            }
            seen_directories.push(directory.clone());
            let at_root = directory == root;
            for name in INSTRUCTION_CANDIDATES {
                if let Some(source) = load_instruction_source(&directory.join(name), &root) {
                    sources.push(source);
                }
            }
            if at_root {
                for name in ROOT_INSTRUCTION_CANDIDATES {
                    if let Some(source) = load_instruction_source(&directory.join(name), &root) {
                        sources.push(source);
                    }
                }
            }
        }
    }
    sources
}

fn ancestors(root: &Path, cwd: &Path) -> Vec<PathBuf> {
    let mut chain = Vec::new();
    let mut current = cwd.to_path_buf();
    loop {
        chain.push(current.clone());
        if current == root {
            break;
        }
        let Some(parent) = current.parent() else { break };
        current = parent.to_path_buf();
    }
    chain.reverse();
    chain
}

fn skipped_path(path: &Path) -> bool {
    path.components().any(|component| {
        matches!(component, std::path::Component::Normal(name) if SKIPPED_DIRECTORIES.iter().any(|skipped| name == std::ffi::OsStr::new(skipped)))
    })
}

fn display_path(path: &Path, root: &Path) -> String {
    path.strip_prefix(root).unwrap_or(path).to_string_lossy().replace('\\', "/")
}

/// Canonicalizes when possible, otherwise keeps the caller's path.
#[must_use]
pub fn canonical_or_owned(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ancestor_chain_loads_candidates_root_to_cwd_and_skips_git() {
        let temp = tempfile::tempdir().expect("tempdir");
        let root = temp.path().join("project");
        let nested = root.join("crates").join("app");
        std::fs::create_dir_all(&nested).expect("nested");
        std::fs::write(root.join("AGENTS.md"), "root rule").expect("root instructions");
        std::fs::write(nested.join("AGENTS.md"), "nested rule").expect("nested instructions");
        std::fs::create_dir_all(root.join(".git")).expect(".git dir");
        std::fs::write(root.join(".git").join("AGENTS.md"), "hidden").expect("hidden rule");

        let sources = discover_instruction_sources(&nested, std::slice::from_ref(&root));
        let names = sources
            .iter()
            .map(|source| (source.display_path.clone(), source.content.clone()))
            .collect::<Vec<_>>();
        assert_eq!(
            names,
            vec![
                (String::from("AGENTS.md"), String::from("root rule")),
                (String::from("crates/app/AGENTS.md"), String::from("nested rule"))
            ]
        );
    }

    #[test]
    fn symlink_escape_is_rejected() {
        let temp = tempfile::tempdir().expect("tempdir");
        let root = temp.path().join("root");
        std::fs::create_dir_all(&root).expect("root");
        let outside = temp.path().join("outside.md");
        std::fs::write(&outside, "outside").expect("outside");
        #[cfg(unix)]
        std::os::unix::fs::symlink(&outside, root.join("AGENTS.md")).expect("symlink");

        #[cfg(unix)]
        assert!(load_instruction_source(&root.join("AGENTS.md"), &root).is_none());
    }
}
