//! Library-backed Git repository reads and bounded status/diff/log reports.

use std::collections::HashSet;
use std::path::{Component, Path, PathBuf};

use git2::{Diff, DiffFormat, ErrorCode, Repository, Status, StatusOptions};

use crate::text::split_frontend_lines;

pub const DEFAULT_GIT_STATUS_FILE_LIMIT: usize = 512;
pub const DEFAULT_GIT_DIFF_BYTE_LIMIT: usize = 256 * 1024;

/// Per-request output limits for read-only Git operations.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GitReadLimits {
    pub max_status_files: usize,
    pub max_diff_bytes: usize,
}

impl Default for GitReadLimits {
    fn default() -> Self {
        Self {
            max_status_files: DEFAULT_GIT_STATUS_FILE_LIMIT,
            max_diff_bytes: DEFAULT_GIT_DIFF_BYTE_LIMIT,
        }
    }
}

/// Canonical working-tree identity for library-backed Git reads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitRepository {
    root: PathBuf,
}

impl GitRepository {
    /// Discovers the repository containing `path`. A non-repository path returns `Ok(None)`.
    ///
    /// Relative paths are absolutized first: a root-level file opened as
    /// `ee CHANGELOG.md` has an empty `parent()`, which would make
    /// `Repository::discover` fail to find any repository.
    pub fn discover(path: &Path) -> Result<Option<Self>, git2::Error> {
        let absolute = absolutize_path(path);
        let search_path = if absolute.is_dir() {
            absolute.as_path()
        } else {
            absolute.parent().unwrap_or(&absolute)
        };
        let repository = match Repository::discover(search_path) {
            Ok(repository) => repository,
            Err(error) if error.code() == ErrorCode::NotFound => return Ok(None),
            Err(error) => return Err(error),
        };
        let root =
            repository.workdir().unwrap_or(repository.path()).canonicalize().map_err(|error| {
                git2::Error::from_str(&format!("cannot canonicalize Git repository root: {error}"))
            })?;
        Ok(Some(Self { root }))
    }

    /// Canonical repository root directory.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Repository-relative path for `path` (absolute or already relative).
    pub fn relative_path_for(&self, path: &Path) -> Result<PathBuf, git2::Error> {
        self.relative_path(path)
    }

    /// Reads bounded working-tree status grouped into staged, unstaged, untracked, and conflicts.
    pub fn status(&self, limits: GitReadLimits) -> Result<GitStatusReport, git2::Error> {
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
        let mut report = GitStatusReport {
            repo_root: self.root.clone(),
            branch: branch_from_repository(&repository)?,
            detached: repository.head_detached()?,
            staged: Vec::new(),
            unstaged: Vec::new(),
            untracked: Vec::new(),
            conflicts: Vec::new(),
            file_limit: limits.max_status_files,
            returned_file_count: total_file_count.min(limits.max_status_files),
            total_file_count,
            omitted_file_count: total_file_count.saturating_sub(limits.max_status_files),
            truncated: total_file_count > limits.max_status_files,
        };

        for entry in statuses.iter().take(limits.max_status_files) {
            let Some(path) = entry.path() else { continue };
            let path = PathBuf::from(path);
            let status = entry.status();
            if status.intersects(
                Status::INDEX_NEW
                    | Status::INDEX_MODIFIED
                    | Status::INDEX_DELETED
                    | Status::INDEX_RENAMED
                    | Status::INDEX_TYPECHANGE,
            ) {
                report.staged.push(path.clone());
            }
            if status.intersects(
                Status::WT_MODIFIED
                    | Status::WT_DELETED
                    | Status::WT_RENAMED
                    | Status::WT_TYPECHANGE,
            ) {
                report.unstaged.push(path.clone());
            }
            if status.contains(Status::WT_NEW) {
                report.untracked.push(path.clone());
            }
            if status.contains(Status::CONFLICTED) {
                report.conflicts.push(path);
            }
        }

        Ok(report)
    }

    /// Returns bounded recent commit history, newest first.
    pub fn log(&self, limit: usize) -> Result<GitLogReport, git2::Error> {
        let repository = self.open()?;
        let limit = limit.clamp(1, MAX_GIT_LOG_LIMIT);
        let mut report = GitLogReport { entries: Vec::new(), limit, truncated: false };
        match repository.head() {
            Ok(_) => {}
            Err(error) if error.code() == ErrorCode::UnbornBranch => return Ok(report),
            Err(error) => return Err(error),
        }
        let mut revwalk = repository.revwalk()?;
        revwalk.set_sorting(git2::Sort::TIME)?;
        revwalk.push_head()?;
        for oid in revwalk {
            let oid = oid?;
            if report.entries.len() >= limit {
                report.truncated = true;
                break;
            }
            let commit = repository.find_commit(oid)?;
            let author = commit.author();
            let name = author.name().unwrap_or("unknown");
            let email = author.email().unwrap_or("");
            let author_text =
                if email.is_empty() { name.to_owned() } else { format!("{name} <{email}>") };
            let date = chrono::DateTime::<chrono::Utc>::from_timestamp(commit.time().seconds(), 0)
                .map(|time| time.to_rfc3339())
                .unwrap_or_default();
            report.entries.push(GitLogEntry {
                commit: oid.to_string(),
                author: bounded_chars(&author_text, 256),
                date,
                subject: bounded_chars(commit.summary().unwrap_or(""), 512),
            });
        }
        Ok(report)
    }

    /// Unified diff of unstaged (index -> worktree) changes.
    pub fn unstaged_diff(&self, limits: GitReadLimits) -> Result<GitDiff, git2::Error> {
        self.unstaged_diff_for_relative_path(None, limits)
    }

    /// Produces an unstaged diff for one repository-relative path.
    pub fn unstaged_diff_for_path(
        &self,
        path: &Path,
        limits: GitReadLimits,
    ) -> Result<GitDiff, git2::Error> {
        let path = self.relative_path(path)?;
        self.unstaged_diff_for_relative_path(Some(&path), limits)
    }

    /// Unified diff of staged (HEAD tree -> index) changes.
    pub fn staged_diff(&self, limits: GitReadLimits) -> Result<GitDiff, git2::Error> {
        let repository = self.open()?;
        let index = repository.index()?;
        let head_tree = repository.head().ok().and_then(|head| head.peel_to_tree().ok());
        let diff = repository.diff_tree_to_index(head_tree.as_ref(), Some(&index), None)?;
        render_git_diff(&diff, limits.max_diff_bytes)
    }

    /// Unified diff of staged (HEAD tree -> index) changes for one path.
    pub fn staged_diff_for_path(
        &self,
        path: &Path,
        limits: GitReadLimits,
    ) -> Result<GitDiff, git2::Error> {
        let relative = self.relative_path(path)?;
        let repository = self.open()?;
        let index = repository.index()?;
        let head_tree = repository.head().ok().and_then(|head| head.peel_to_tree().ok());
        let mut options = git2::DiffOptions::new();
        options.pathspec(relative.to_string_lossy().as_ref());
        let diff =
            repository.diff_tree_to_index(head_tree.as_ref(), Some(&index), Some(&mut options))?;
        render_git_diff(&diff, limits.max_diff_bytes)
    }

    /// Reads raw blob bytes for `path` from `source`; absent paths yield `None`.
    ///
    /// `BlobSource::Worktree` reads the live file, `Head`/`Index` read the
    /// committed/staged blobs, `Rev` peels any commit-ish revspec, and
    /// `MergeBase` resolves the merge-base commit of two revspecs.
    pub fn read_blob_bytes(
        &self,
        source: &BlobSource,
        path: &Path,
    ) -> Result<Option<Vec<u8>>, git2::Error> {
        match source {
            BlobSource::Empty => Ok(None),
            BlobSource::Worktree => {
                let absolute =
                    if path.is_absolute() { path.to_path_buf() } else { self.root.join(path) };
                match std::fs::read(&absolute) {
                    Ok(bytes) => Ok(Some(bytes)),
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
                    Err(error) => Err(git2::Error::from_str(&format!(
                        "cannot read {}: {error}",
                        absolute.display()
                    ))),
                }
            }
            BlobSource::Head => {
                let relative = self.relative_path(path)?;
                let repository = self.open()?;
                let Some(tree) = repository.head().ok().and_then(|head| head.peel_to_tree().ok())
                else {
                    return Ok(None);
                };
                read_tree_blob(&repository, &tree, &relative)
            }
            BlobSource::Index => {
                let relative = self.relative_path(path)?;
                let repository = self.open()?;
                let index = repository.index()?;
                let Some(entry) = index.get_path(&relative, 0) else {
                    return Ok(None);
                };
                Ok(Some(repository.find_blob(entry.id)?.content().to_vec()))
            }
            BlobSource::Rev(rev) => {
                let relative = self.relative_path(path)?;
                let repository = self.open()?;
                let object = repository.revparse_single(rev)?;
                let tree = object.peel_to_tree()?;
                read_tree_blob(&repository, &tree, &relative)
            }
            BlobSource::MergeBase { left, right } => {
                let relative = self.relative_path(path)?;
                let repository = self.open()?;
                let left_commit = repository.revparse_single(left)?.peel_to_commit()?;
                let right_commit = repository.revparse_single(right)?.peel_to_commit()?;
                let base = repository.merge_base(left_commit.id(), right_commit.id())?;
                let tree = repository.find_commit(base)?.tree()?;
                read_tree_blob(&repository, &tree, &relative)
            }
        }
    }

    /// Reads logical lines for `path` from `source`.
    pub fn blob_lines(
        &self,
        source: &BlobSource,
        path: &Path,
    ) -> Result<Option<Vec<String>>, git2::Error> {
        Ok(self
            .read_blob_bytes(source, path)?
            .map(|bytes| split_frontend_lines(&String::from_utf8_lossy(&bytes))))
    }

    /// Reads the HEAD blob lines for `path`, or `None` when the path is not
    /// committed in HEAD (new/untracked file or unborn branch).
    pub fn head_blob_lines(&self, path: &Path) -> Result<Option<Vec<String>>, git2::Error> {
        let relative = self.relative_path(path)?;
        let repository = self.open()?;
        let Some(tree) = repository.head().ok().and_then(|head| head.peel_to_tree().ok()) else {
            return Ok(None);
        };
        let Ok(entry) = tree.get_path(&relative) else {
            return Ok(None);
        };
        let Ok(blob) = repository.find_blob(entry.id()) else {
            return Ok(None);
        };
        let text = String::from_utf8_lossy(blob.content());
        Ok(Some(split_frontend_lines(&text)))
    }

    pub(crate) fn open(&self) -> Result<Repository, git2::Error> {
        Repository::open(&self.root)
    }

    fn unstaged_diff_for_relative_path(
        &self,
        path: Option<&Path>,
        limits: GitReadLimits,
    ) -> Result<GitDiff, git2::Error> {
        let repository = self.open()?;
        let index = repository.index()?;
        let mut options = git2::DiffOptions::new();
        if let Some(path) = path {
            options.pathspec(path.to_string_lossy().as_ref());
        }
        let diff = repository.diff_index_to_workdir(Some(&index), Some(&mut options))?;
        render_git_diff(&diff, limits.max_diff_bytes)
    }

    pub(crate) fn relative_path(&self, path: &Path) -> Result<PathBuf, git2::Error> {
        let path = if path.is_absolute() {
            let path = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
            path.strip_prefix(&self.root)
                .map_err(|_| git2::Error::from_str("Git path is outside repository root"))?
                .to_path_buf()
        } else {
            path.to_path_buf()
        };

        let mut relative = PathBuf::new();
        for component in path.components() {
            match component {
                Component::Normal(component) => relative.push(component),
                Component::CurDir => {}
                Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                    return Err(git2::Error::from_str("Git path must be repository-relative"));
                }
            }
        }
        if relative.as_os_str().is_empty() {
            return Err(git2::Error::from_str("Git path must name a file"));
        }
        Ok(relative)
    }
}

/// Source of read-only content for diff and merge panes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BlobSource {
    /// No baseline content (empty document).
    Empty,
    /// Current HEAD tree blob.
    Head,
    /// Stage-0 index blob.
    Index,
    /// Working-tree file bytes.
    Worktree,
    /// Blob at an arbitrary commit-ish revspec.
    Rev(String),
    /// Blob at the merge-base commit of two revspecs.
    MergeBase { left: String, right: String },
}

fn read_tree_blob(
    repository: &Repository,
    tree: &git2::Tree<'_>,
    relative: &Path,
) -> Result<Option<Vec<u8>>, git2::Error> {
    let Ok(entry) = tree.get_path(relative) else {
        return Ok(None);
    };
    if entry.kind() != Some(git2::ObjectType::Blob) {
        return Ok(None);
    }
    let blob = repository.find_blob(entry.id())?;
    Ok(Some(blob.content().to_vec()))
}

/// Bounded working-tree status. File paths are relative to `repo_root`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitStatusReport {
    pub repo_root: PathBuf,
    pub branch: Option<String>,
    pub detached: bool,
    pub staged: Vec<PathBuf>,
    pub unstaged: Vec<PathBuf>,
    pub untracked: Vec<PathBuf>,
    pub conflicts: Vec<PathBuf>,
    pub file_limit: usize,
    pub returned_file_count: usize,
    pub total_file_count: usize,
    pub omitted_file_count: usize,
    pub truncated: bool,
}

/// Default number of commits returned by Git log reads.
pub const DEFAULT_GIT_LOG_LIMIT: usize = 10;
/// Hard ceiling for Git log entries.
pub const MAX_GIT_LOG_LIMIT: usize = 50;

/// One bounded commit entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitLogEntry {
    pub commit: String,
    pub author: String,
    pub date: String,
    pub subject: String,
}

/// Bounded recent-commit history.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitLogReport {
    pub entries: Vec<GitLogEntry>,
    pub limit: usize,
    pub truncated: bool,
}

fn bounded_chars(value: &str, max_chars: usize) -> String {
    value.chars().take(max_chars).collect()
}

/// Bounded unified diff output.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitDiff {
    pub text: String,
    pub bytes_returned: usize,
    pub byte_limit: usize,
    pub truncated: bool,
}

pub(crate) fn branch_from_repository(
    repository: &Repository,
) -> Result<Option<String>, git2::Error> {
    let head = match repository.head() {
        Ok(head) => head,
        Err(error) if error.code() == ErrorCode::UnbornBranch => return Ok(None),
        Err(error) => return Err(error),
    };
    Ok((!repository.head_detached()? && head.is_branch())
        .then(|| head.shorthand().map(str::to_owned))
        .flatten())
}

fn render_git_diff(diff: &Diff<'_>, byte_limit: usize) -> Result<GitDiff, git2::Error> {
    let mut text = String::new();
    let mut truncated = false;
    let result = diff.print(DiffFormat::Patch, |_delta, _hunk, line| {
        let mut content = String::new();
        if matches!(line.origin(), '+' | '-' | ' ') {
            content.push(line.origin());
        }
        content.push_str(&String::from_utf8_lossy(line.content()));
        let remaining = byte_limit.saturating_sub(text.len());
        if content.len() <= remaining {
            text.push_str(&content);
            true
        } else {
            let mut end = remaining;
            while end > 0 && !content.is_char_boundary(end) {
                end -= 1;
            }
            text.push_str(&content[..end]);
            truncated = true;
            false
        }
    });
    if let Err(error) = result
        && !truncated
    {
        return Err(error);
    }

    Ok(GitDiff { bytes_returned: text.len(), text, byte_limit, truncated })
}

/// Lists absolute paths of staged, unstaged, untracked, and conflicted files.
pub fn changed_files(repo_root: &Path) -> std::io::Result<Vec<PathBuf>> {
    let repository = GitRepository::discover(repo_root)
        .map_err(git_error)?
        .ok_or_else(|| std::io::Error::other("Git repository not found"))?;
    let report = repository
        .status(GitReadLimits {
            max_status_files: usize::MAX,
            max_diff_bytes: DEFAULT_GIT_DIFF_BYTE_LIMIT,
        })
        .map_err(git_error)?;
    let mut files = Vec::new();
    let mut seen = HashSet::new();
    for path in report
        .staged
        .iter()
        .chain(&report.unstaged)
        .chain(&report.untracked)
        .chain(&report.conflicts)
    {
        let absolute = repository.root().join(path);
        if seen.insert(absolute.clone()) {
            files.push(absolute);
        }
    }
    Ok(files)
}

pub(crate) fn git_error(error: git2::Error) -> std::io::Error {
    std::io::Error::other(error)
}

/// Resolves `path` to an absolute path before Git discovery.
///
/// `ee CHANGELOG.md` stores a bare relative path on the buffer; canonicalizing
/// resolves `..` components and symlinks so the repository-relative path stays
/// correct regardless of where the editor was launched from. Falls back to
/// `cwd.join(path)` (lexically normalized) for files that do not exist yet
/// (e.g. new untracked buffers), where `..` must not survive into
/// `relative_path`, which rejects `ParentDir` components.
pub(crate) fn absolutize_path(path: &Path) -> PathBuf {
    if path.is_absolute() {
        return path.to_path_buf();
    }
    if let Ok(canonical) = std::fs::canonicalize(path) {
        return canonical;
    }
    lexical_normalize(
        &std::env::current_dir().map(|cwd| cwd.join(path)).unwrap_or_else(|_| path.to_path_buf()),
    )
}

/// Drops `.` and resolves `..` lexically, mapping `..` above the root to the
/// root (filesystem semantics). Used only to clean up `cwd.join(relative)`
/// fallbacks for paths whose files do not exist yet.
pub(crate) fn lexical_normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() && !path.has_root() {
                    out.push(Component::ParentDir.as_os_str());
                }
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

pub(crate) fn normalize_pathspec(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}
