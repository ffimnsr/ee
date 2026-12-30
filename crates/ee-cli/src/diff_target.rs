//! Diff target selection shared by the diff viewer, worker, and ref picker.

use std::path::{Path, PathBuf};

/// What two documents a diff workspace compares.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) enum DiffTarget {
    /// HEAD blob vs live worktree buffer.
    #[default]
    WorkingTree,
    /// HEAD blob vs stage-0 index blob.
    Staged,
    /// Repo-wide working-tree changes; sidebar lists all changed files.
    AllChanges,
    /// `left..right`; `right: None` compares `left` against the worktree.
    RevRange { left: String, right: Option<String> },
    /// Merge-base of `branch` and `head` vs `head` (three-dot form).
    MergeBase { branch: String, head: String },
    /// `rev^` vs `rev`.
    Commit { rev: String },
    /// Two arbitrary filesystem paths.
    TwoFiles { left: PathBuf, right: PathBuf },
    /// Explicit on-disk file pair; missing sides render empty (`/dev/null`).
    Files {
        left: Option<PathBuf>,
        right: Option<PathBuf>,
        title: String,
        left_label: String,
        right_label: String,
        right_editable: bool,
    },
    /// Directory pair from `git difftool --dir-diff` or `--no-index` dirs.
    DirectoryPair { left: PathBuf, right: PathBuf, right_editable: bool },
    /// In-memory text pair used by the Agents `/changes` handoff.
    TextPair {
        title: String,
        left: String,
        right: String,
        left_label: String,
        right_label: String,
        note: Option<String>,
    },
}

impl DiffTarget {
    /// Short label for the target picker and statusline.
    pub(crate) fn label(&self) -> String {
        match self {
            DiffTarget::WorkingTree => String::from("Working Tree"),
            DiffTarget::Staged => String::from("Staged"),
            DiffTarget::AllChanges => String::from("All Changes"),
            DiffTarget::RevRange { left, right } => match right {
                Some(right) => format!("{left}..{right}"),
                None => format!("{left}..Worktree"),
            },
            DiffTarget::MergeBase { branch, head } => format!("{branch}...{head}"),
            DiffTarget::Commit { rev } => format!("commit {rev}"),
            DiffTarget::TwoFiles { left, right } => {
                format!("{} ↔ {}", path_name(left), path_name(right))
            }
            DiffTarget::Files { title, .. } => title.clone(),
            DiffTarget::DirectoryPair { left, right, .. } => {
                format!("{} ⇔ {}", path_name(left), path_name(right))
            }
            DiffTarget::TextPair { title, .. } => title.clone(),
        }
    }

    /// Left pane header label.
    pub(crate) fn left_label(&self) -> String {
        match self {
            DiffTarget::WorkingTree | DiffTarget::Staged | DiffTarget::AllChanges => {
                String::from("HEAD")
            }
            DiffTarget::RevRange { left, .. } => left.clone(),
            DiffTarget::MergeBase { branch, head } => format!("{branch}...{head} base"),
            DiffTarget::Commit { rev } => format!("{rev}^"),
            DiffTarget::TwoFiles { left, .. } => path_name(left),
            DiffTarget::Files { left_label, .. } => left_label.clone(),
            DiffTarget::DirectoryPair { .. } => String::from("LEFT"),
            DiffTarget::TextPair { left_label, .. } => left_label.clone(),
        }
    }

    /// Right pane header label.
    pub(crate) fn right_label(&self) -> String {
        match self {
            DiffTarget::WorkingTree | DiffTarget::AllChanges => String::from("WORKTREE"),
            DiffTarget::Staged => String::from("INDEX"),
            DiffTarget::RevRange { right, .. } => {
                right.clone().unwrap_or_else(|| String::from("WORKTREE"))
            }
            DiffTarget::MergeBase { head, .. } => head.clone(),
            DiffTarget::Commit { rev } => rev.clone(),
            DiffTarget::TwoFiles { right, .. } => path_name(right),
            DiffTarget::Files { right_label, .. } => right_label.clone(),
            DiffTarget::DirectoryPair { .. } => String::from("RIGHT"),
            DiffTarget::TextPair { right_label, .. } => right_label.clone(),
        }
    }

    /// Whether the right pane mirrors the live editable worktree buffer.
    pub(crate) fn right_is_live(&self) -> bool {
        match self {
            DiffTarget::WorkingTree
            | DiffTarget::AllChanges
            | DiffTarget::RevRange { right: None, .. } => true,
            DiffTarget::Files { right, right_editable, .. } => *right_editable && right.is_some(),
            DiffTarget::DirectoryPair { right_editable, .. } => *right_editable,
            _ => false,
        }
    }

    /// Whether staging/unstaging operations apply to this target.
    pub(crate) fn supports_staging(&self) -> bool {
        matches!(self, DiffTarget::WorkingTree | DiffTarget::AllChanges | DiffTarget::Staged)
    }

    /// Whether sidebar file navigation reuses repo-relative paths.
    pub(crate) fn uses_repo_path(&self) -> bool {
        matches!(
            self,
            DiffTarget::WorkingTree
                | DiffTarget::Staged
                | DiffTarget::AllChanges
                | DiffTarget::RevRange { .. }
                | DiffTarget::MergeBase { .. }
                | DiffTarget::Commit { .. }
        )
    }

    /// Whether the sidebar lists files changed between two revisions rather
    /// than working-tree status groups.
    pub(crate) fn is_revision_diff(&self) -> bool {
        matches!(
            self,
            DiffTarget::RevRange { .. } | DiffTarget::MergeBase { .. } | DiffTarget::Commit { .. }
        )
    }

    /// Returns `(left_dir, right_dir)` for directory-pair targets.
    pub(crate) fn directory_pair(&self) -> Option<(&Path, &Path)> {
        match self {
            DiffTarget::DirectoryPair { left, right, .. } => Some((left, right)),
            _ => None,
        }
    }

    /// Resolves the editable file pair for a sidebar-selected relative path.
    pub(crate) fn entry_paths(
        &self,
        relative: &Path,
    ) -> Option<(Option<PathBuf>, Option<PathBuf>)> {
        match self {
            DiffTarget::DirectoryPair { left, right, .. } => {
                let left_path = left.join(relative);
                let right_path = right.join(relative);
                let right_path = resolve_symlink(&right_path);
                Some((
                    left_path.exists().then_some(left_path),
                    right_path.exists().then_some(right_path),
                ))
            }
            DiffTarget::Files { left, right, .. } => {
                let name = relative.file_name()?;
                let matches = |path: &Option<PathBuf>| {
                    path.as_ref().is_some_and(|path| path.file_name() == Some(name))
                };
                if matches(left) || matches(right) {
                    Some((left.clone(), right.clone()))
                } else {
                    None
                }
            }
            _ => None,
        }
    }
}

/// Follows symlinks so `git difftool --dir-diff` symlinks resolve to the real
/// worktree file and saves write back to the worktree.
pub(crate) fn resolve_symlink(path: &Path) -> PathBuf {
    match std::fs::canonicalize(path) {
        Ok(canonical) => canonical,
        Err(_) => path.to_path_buf(),
    }
}

fn path_name(path: &Path) -> String {
    path.file_name()
        .and_then(|name| name.to_str())
        .map(str::to_owned)
        .unwrap_or_else(|| path.display().to_string())
}
