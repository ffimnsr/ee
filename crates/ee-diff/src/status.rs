//! Per-path Git status entries with staged/unstaged kinds and line stats.
//!
//! `GitRepository::status` stays the bounded category report; this module
//! enriches the same status walk with change badges and `+N/-M` counts used by
//! the diff sidebar and ref picker.

use std::collections::HashMap;
use std::path::PathBuf;

use git2::{Diff, DiffOptions, Patch, Repository, Status, StatusOptions};

use crate::repo::{BlobSource, GitReadLimits, GitRepository};

/// Coarse change kind shown as a one-character badge in diff surfaces.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GitChangeKind {
    Added,
    Modified,
    Deleted,
    Renamed,
    TypeChanged,
    Conflicted,
}

impl GitChangeKind {
    /// Single-character status badge.
    pub const fn badge(self) -> char {
        match self {
            GitChangeKind::Added => 'A',
            GitChangeKind::Modified => 'M',
            GitChangeKind::Deleted => 'D',
            GitChangeKind::Renamed => 'R',
            GitChangeKind::TypeChanged => 'T',
            GitChangeKind::Conflicted => 'U',
        }
    }

    /// Human-readable label for pickers and summaries.
    pub const fn label(self) -> &'static str {
        match self {
            GitChangeKind::Added => "added",
            GitChangeKind::Modified => "modified",
            GitChangeKind::Deleted => "deleted",
            GitChangeKind::Renamed => "renamed",
            GitChangeKind::TypeChanged => "type change",
            GitChangeKind::Conflicted => "conflicted",
        }
    }
}

/// One path's staged and unstaged state plus line addition/deletion counts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitStatusEntry {
    /// Repository-relative path.
    pub path: PathBuf,
    pub staged: Option<GitChangeKind>,
    pub unstaged: Option<GitChangeKind>,
    pub untracked: bool,
    pub conflicted: bool,
    pub staged_additions: usize,
    pub staged_deletions: usize,
    pub unstaged_additions: usize,
    pub unstaged_deletions: usize,
    pub binary: bool,
}

impl GitStatusEntry {
    /// Best badge for sidebar rows, prioritizing conflicts then untracked,
    /// then unstaged, then staged changes.
    pub const fn primary_kind(&self) -> GitChangeKind {
        if self.conflicted {
            return GitChangeKind::Conflicted;
        }
        if self.untracked {
            return GitChangeKind::Added;
        }
        if let Some(kind) = self.unstaged {
            return kind;
        }
        if let Some(kind) = self.staged {
            return kind;
        }
        GitChangeKind::Modified
    }

    /// Total addition/deletion counts across staged and unstaged sides.
    pub const fn total_additions(&self) -> usize {
        if self.untracked {
            self.unstaged_additions
        } else {
            self.staged_additions + self.unstaged_additions
        }
    }

    /// Total deletion count across staged and unstaged sides.
    pub const fn total_deletions(&self) -> usize {
        self.staged_deletions + self.unstaged_deletions
    }
}

/// Bounded status walk with per-entry change kinds and stats.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitStatusSummary {
    pub branch: Option<String>,
    pub detached: bool,
    pub entries: Vec<GitStatusEntry>,
    pub total_file_count: usize,
    pub truncated: bool,
}

#[derive(Debug, Clone, Copy, Default)]
struct FileStats {
    additions: usize,
    deletions: usize,
    binary: bool,
}

impl GitRepository {
    /// Reads bounded status with per-path change kinds and `+N/-M` stats.
    pub fn status_entries(&self, limits: GitReadLimits) -> Result<GitStatusSummary, git2::Error> {
        let repository = self.open()?;
        let mut options = StatusOptions::new();
        options
            .include_untracked(true)
            .recurse_untracked_dirs(true)
            .include_unmodified(false)
            .renames_head_to_index(true)
            .renames_index_to_workdir(true);
        let statuses = repository.statuses(Some(&mut options))?;
        let total_file_count = statuses.len();
        let staged_stats = diff_stats_by_path(&staged_diff(&repository)?)?;
        let unstaged_stats = diff_stats_by_path(&unstaged_diff(&repository)?)?;
        let mut entries = Vec::new();
        for entry in statuses.iter().take(limits.max_status_files) {
            let Some(path) = entry.path() else { continue };
            let path_buf = PathBuf::from(path);
            let status = entry.status();
            let conflicted = status.contains(Status::CONFLICTED);
            let untracked = status.contains(Status::WT_NEW);
            let staged = staged_kind(status);
            let unstaged = unstaged_kind(status);
            let staged_stats = staged_stats.get(&path_buf).copied().unwrap_or_default();
            let unstaged_stats = if untracked {
                worktree_file_stats(&self.root().join(&path_buf))
            } else {
                unstaged_stats.get(&path_buf).copied().unwrap_or_default()
            };
            entries.push(GitStatusEntry {
                path: path_buf,
                staged: if conflicted { None } else { staged },
                unstaged: if conflicted || untracked { None } else { unstaged },
                untracked,
                conflicted,
                staged_additions: staged_stats.additions,
                staged_deletions: staged_stats.deletions,
                unstaged_additions: unstaged_stats.additions,
                unstaged_deletions: unstaged_stats.deletions,
                binary: staged_stats.binary || unstaged_stats.binary,
            });
        }
        Ok(GitStatusSummary {
            branch: crate::repo::branch_from_repository(&repository)?,
            detached: repository.head_detached()?,
            entries,
            total_file_count,
            truncated: total_file_count > limits.max_status_files,
        })
    }

    /// Diff-style entries between two revision sources for the diff sidebar.
    ///
    /// Supports `Rev`, `MergeBase`, `Empty`, and `Head` trees, plus
    /// `Worktree` on the right side for revision-to-worktree comparisons.
    pub fn revision_entries(
        &self,
        left: &BlobSource,
        right: &BlobSource,
        limits: GitReadLimits,
    ) -> Result<GitStatusSummary, git2::Error> {
        let repository = self.open()?;
        let left_tree = source_tree(&repository, left)?;
        if matches!(right, BlobSource::Worktree) {
            let mut options = DiffOptions::new();
            options.include_untracked(true);
            let diff = repository
                .diff_tree_to_workdir_with_index(left_tree.as_ref(), Some(&mut options))?;
            return revision_summary(&repository, &diff, limits);
        }
        let right_tree = source_tree(&repository, right)?;
        let diff = repository.diff_tree_to_tree(left_tree.as_ref(), right_tree.as_ref(), None)?;
        revision_summary(&repository, &diff, limits)
    }
}

fn source_tree<'a>(
    repository: &'a Repository,
    source: &BlobSource,
) -> Result<Option<git2::Tree<'a>>, git2::Error> {
    match source {
        BlobSource::Empty => Ok(None),
        BlobSource::Head => Ok(repository.head().ok().and_then(|head| head.peel_to_tree().ok())),
        BlobSource::Rev(rev) => {
            let object = repository.revparse_single(rev)?;
            Ok(Some(object.peel_to_tree()?))
        }
        BlobSource::MergeBase { left, right } => {
            let left_commit = repository.revparse_single(left)?.peel_to_commit()?;
            let right_commit = repository.revparse_single(right)?.peel_to_commit()?;
            let base = repository.merge_base(left_commit.id(), right_commit.id())?;
            Ok(Some(repository.find_commit(base)?.tree()?))
        }
        BlobSource::Index | BlobSource::Worktree => {
            Err(git2::Error::from_str("unsupported revision status source"))
        }
    }
}

fn revision_summary(
    repository: &Repository,
    diff: &Diff<'_>,
    limits: GitReadLimits,
) -> Result<GitStatusSummary, git2::Error> {
    let total_file_count = diff.deltas().len();
    let mut entries = Vec::new();
    for index in 0..total_file_count.min(limits.max_status_files) {
        let Some(delta) = diff.get_delta(index) else { continue };
        let Some(path) = delta.new_file().path().or_else(|| delta.old_file().path()) else {
            continue;
        };
        let mut stats = FileStats { binary: delta.flags().is_binary(), ..FileStats::default() };
        if !stats.binary
            && let Some(patch) = Patch::from_diff(diff, index)?
        {
            let (_, additions, deletions) = patch.line_stats()?;
            stats.additions = additions;
            stats.deletions = deletions;
        }
        entries.push(GitStatusEntry {
            path: path.to_path_buf(),
            staged: None,
            unstaged: Some(revision_delta_kind(delta.status())),
            untracked: false,
            conflicted: false,
            staged_additions: 0,
            staged_deletions: 0,
            unstaged_additions: stats.additions,
            unstaged_deletions: stats.deletions,
            binary: stats.binary,
        });
    }
    Ok(GitStatusSummary {
        branch: crate::repo::branch_from_repository(repository)?,
        detached: repository.head_detached()?,
        entries,
        total_file_count,
        truncated: total_file_count > limits.max_status_files,
    })
}

fn revision_delta_kind(status: git2::Delta) -> GitChangeKind {
    match status {
        git2::Delta::Added | git2::Delta::Untracked => GitChangeKind::Added,
        git2::Delta::Deleted => GitChangeKind::Deleted,
        git2::Delta::Renamed => GitChangeKind::Renamed,
        git2::Delta::Typechange => GitChangeKind::TypeChanged,
        git2::Delta::Conflicted => GitChangeKind::Conflicted,
        _ => GitChangeKind::Modified,
    }
}

fn staged_kind(status: Status) -> Option<GitChangeKind> {
    if status.contains(Status::INDEX_RENAMED) {
        return Some(GitChangeKind::Renamed);
    }
    if status.contains(Status::INDEX_NEW) {
        return Some(GitChangeKind::Added);
    }
    if status.contains(Status::INDEX_MODIFIED) {
        return Some(GitChangeKind::Modified);
    }
    if status.contains(Status::INDEX_DELETED) {
        return Some(GitChangeKind::Deleted);
    }
    if status.contains(Status::INDEX_TYPECHANGE) {
        return Some(GitChangeKind::TypeChanged);
    }
    None
}

fn unstaged_kind(status: Status) -> Option<GitChangeKind> {
    if status.contains(Status::WT_RENAMED) {
        return Some(GitChangeKind::Renamed);
    }
    if status.contains(Status::WT_MODIFIED) {
        return Some(GitChangeKind::Modified);
    }
    if status.contains(Status::WT_DELETED) {
        return Some(GitChangeKind::Deleted);
    }
    if status.contains(Status::WT_TYPECHANGE) {
        return Some(GitChangeKind::TypeChanged);
    }
    None
}

fn staged_diff(repository: &Repository) -> Result<Diff<'_>, git2::Error> {
    let index = repository.index()?;
    let head_tree = repository.head().ok().and_then(|head| head.peel_to_tree().ok());
    repository.diff_tree_to_index(head_tree.as_ref(), Some(&index), None)
}

fn unstaged_diff(repository: &Repository) -> Result<Diff<'_>, git2::Error> {
    let index = repository.index()?;
    let mut options = DiffOptions::new();
    let _ = options.include_untracked(false);
    repository.diff_index_to_workdir(Some(&index), Some(&mut options))
}

fn diff_stats_by_path(diff: &Diff<'_>) -> Result<HashMap<PathBuf, FileStats>, git2::Error> {
    let mut stats = HashMap::new();
    for index in 0..diff.deltas().len() {
        let Some(delta) = diff.get_delta(index) else { continue };
        let Some(path) = delta.new_file().path().or_else(|| delta.old_file().path()) else {
            continue;
        };
        let mut file_stats =
            FileStats { binary: delta.flags().is_binary(), ..FileStats::default() };
        if !file_stats.binary
            && let Some(patch) = Patch::from_diff(diff, index)?
        {
            let (_, additions, deletions) = patch.line_stats()?;
            file_stats.additions = additions;
            file_stats.deletions = deletions;
        }
        stats.insert(path.to_path_buf(), file_stats);
    }
    Ok(stats)
}

fn worktree_file_stats(path: &std::path::Path) -> FileStats {
    let Ok(bytes) = std::fs::read(path) else {
        return FileStats::default();
    };
    if bytes.iter().take(8192).any(|byte| *byte == 0) {
        return FileStats { binary: true, ..FileStats::default() };
    }
    if bytes.is_empty() {
        return FileStats::default();
    }
    let newline_count = bytes.iter().filter(|byte| **byte == b'\n').count();
    let additions = if bytes.ends_with(b"\n") { newline_count } else { newline_count + 1 };
    FileStats { additions, deletions: 0, binary: false }
}
