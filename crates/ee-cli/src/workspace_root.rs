//! One canonical workspace-root resolver shared by every host-local trust
//! store, workspace identity, plugin/grammar override, and remote root.
//!
//! The workspace root is the nearest ancestor containing `.git`, falling back
//! to the canonical directory itself. Resolving a file path uses its parent
//! directory. Every trust document is keyed by the digest of this canonical
//! root, so launching from a repository subdirectory never splits authority
//! across two store files.

use std::io;
use std::path::{Path, PathBuf};

/// Resolves the workspace root for an existing file or directory.
///
/// The returned path is canonical (symlinks resolved). A missing path is an
/// error so remote roots and CLI commands fail closed instead of inventing a
/// second identity.
pub(crate) fn resolve_existing_workspace_root(path: &Path) -> io::Result<PathBuf> {
    let canonical = std::fs::canonicalize(path)?;
    Ok(workspace_root_for_canonical(&canonical))
}

/// Resolves the workspace root for a best-effort runtime path (for example an
/// open buffer whose path is being created). Missing paths resolve relative
/// to the current directory, then fall back to the nearest git root.
pub(crate) fn resolve_workspace_root(path: &Path) -> io::Result<PathBuf> {
    let absolute =
        if path.is_absolute() { path.to_path_buf() } else { std::env::current_dir()?.join(path) };
    let canonical = std::fs::canonicalize(&absolute).unwrap_or(absolute);
    Ok(workspace_root_for_canonical(&canonical))
}

fn workspace_root_for_canonical(canonical: &Path) -> PathBuf {
    let directory =
        if canonical.is_dir() { canonical } else { canonical.parent().unwrap_or(canonical) };
    crate::config::find_git_root(directory).unwrap_or_else(|| directory.to_path_buf())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn repo_fixture(base: &Path) -> PathBuf {
        let root = base.join("repo");
        std::fs::create_dir_all(root.join("sub/dir")).unwrap();
        std::fs::create_dir_all(root.join(".git")).unwrap();
        root
    }

    #[test]
    fn subdirectory_resolves_to_the_git_root() {
        let temp = tempfile::tempdir().unwrap();
        let root = repo_fixture(temp.path());
        assert_eq!(
            resolve_existing_workspace_root(&root.join("sub/dir")).unwrap(),
            std::fs::canonicalize(&root).unwrap()
        );
    }

    #[test]
    fn file_resolves_through_its_parent_directory() {
        let temp = tempfile::tempdir().unwrap();
        let root = repo_fixture(temp.path());
        let file = root.join("sub/dir/file.rs");
        std::fs::write(&file, "fn main() {}\n").unwrap();
        assert_eq!(
            resolve_existing_workspace_root(&file).unwrap(),
            std::fs::canonicalize(&root).unwrap()
        );
    }

    #[test]
    fn directory_without_git_resolves_to_itself() {
        let temp = tempfile::tempdir().unwrap();
        let plain = temp.path().join("plain");
        std::fs::create_dir_all(&plain).unwrap();
        assert_eq!(
            resolve_existing_workspace_root(&plain).unwrap(),
            std::fs::canonicalize(&plain).unwrap()
        );
    }

    #[test]
    fn missing_existing_root_is_an_error() {
        let temp = tempfile::tempdir().unwrap();
        assert!(resolve_existing_workspace_root(&temp.path().join("missing")).is_err());
    }
}
