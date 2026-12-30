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
        }
    }

    /// Whether the right pane mirrors the live editable worktree buffer.
    pub(crate) fn right_is_live(&self) -> bool {
        matches!(
            self,
            DiffTarget::WorkingTree
                | DiffTarget::AllChanges
                | DiffTarget::RevRange { right: None, .. }
        )
    }

    /// Whether staging/unstaging operations apply to this target.
    pub(crate) fn supports_staging(&self) -> bool {
        matches!(self, DiffTarget::WorkingTree | DiffTarget::AllChanges | DiffTarget::Staged)
    }

    /// Whether sidebar file navigation reuses repo-relative paths.
    pub(crate) fn uses_repo_path(&self) -> bool {
        !matches!(self, DiffTarget::TwoFiles { .. })
    }
}

fn path_name(path: &Path) -> String {
    path.file_name()
        .and_then(|name| name.to_str())
        .map(str::to_owned)
        .unwrap_or_else(|| path.display().to_string())
}
