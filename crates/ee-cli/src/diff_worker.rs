//! Off-UI background worker for Git status/blob reads and diff alignment.
//!
//! Jobs carry a per-lane generation; submitting a newer job bumps the lane's
//! atomic counter so queued and in-flight results from older generations are
//! dropped without touching UI state.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;
use std::thread;

use ee_diff::{
    AlignedDiff, BlobSource, DiffOptions, GitChangeKind, GitReadLimits, GitRepository,
    GitStatusEntry, LineEnding, detect_line_ending, join_lines, split_text_lines,
};

use crate::diff_target::DiffTarget;

/// Aligned output cap before showing a summary card.
pub(crate) const DIFF_MAX_LINES: usize = 50_000;
const STATUS_FILE_LIMIT: usize = 2048;

/// Everything the worker needs to load one diff workspace file.
#[derive(Debug, Clone)]
pub(crate) struct DiffLoadSpec {
    pub(crate) target: DiffTarget,
    pub(crate) repo_root: Option<PathBuf>,
    pub(crate) path: PathBuf,
    pub(crate) relative: Option<PathBuf>,
    pub(crate) options: DiffOptions,
    /// Maximum file bytes rendered as a diff before showing a summary card.
    pub(crate) max_file_bytes: u64,
    /// Live right-side buffer lines for editable worktree targets.
    pub(crate) right_override: Option<Vec<String>>,
}

/// One side of a loaded diff file.
#[derive(Debug, Clone, Default)]
pub(crate) struct DiffSideSnapshot {
    pub(crate) label: String,
    pub(crate) text: String,
    pub(crate) lines: Vec<String>,
}

/// Complete worker result for one diff file load.
#[derive(Debug)]
pub(crate) struct DiffFileSnapshot {
    pub(crate) title: String,
    pub(crate) left: DiffSideSnapshot,
    pub(crate) right: DiffSideSnapshot,
    pub(crate) diff: AlignedDiff,
    pub(crate) right_live: bool,
    pub(crate) staging_enabled: bool,
    pub(crate) summary: Option<String>,
    pub(crate) notes: Vec<String>,
}

/// Worker result for a repository status refresh.
#[derive(Debug, Clone)]
pub(crate) struct DiffStatusSnapshot {
    pub(crate) entries: Vec<GitStatusEntry>,
    pub(crate) branch: Option<String>,
    pub(crate) detached: bool,
    pub(crate) truncated: bool,
}

/// One completed worker job, tagged with its generation for cancellation.
#[derive(Debug)]
pub(crate) enum DiffWorkerResult {
    Status { generation: u64, result: Result<DiffStatusSnapshot, String> },
    File { generation: u64, result: Box<Result<DiffFileSnapshot, String>> },
    Align { generation: u64, diff: AlignedDiff },
}

enum DiffTask {
    TargetStatus { repo_root: PathBuf, target: DiffTarget },
    DirStatus { left: PathBuf, right: PathBuf },
    File { spec: Box<DiffLoadSpec> },
    Align { left: Vec<String>, right: Vec<String>, options: DiffOptions },
}

struct Job {
    lane: Arc<AtomicU64>,
    generation: u64,
    task: DiffTask,
}

/// Handle to the lazily spawned diff worker thread.
#[derive(Debug)]
pub(crate) struct DiffWorker {
    inner: Option<WorkerInner>,
}

#[derive(Debug)]
struct WorkerInner {
    jobs: mpsc::Sender<Job>,
    results: mpsc::Receiver<DiffWorkerResult>,
    file_generation: Arc<AtomicU64>,
    status_generation: Arc<AtomicU64>,
    next_file_generation: u64,
    next_status_generation: u64,
}

impl DiffWorker {
    pub(crate) fn new() -> Self {
        Self { inner: None }
    }

    fn inner(&mut self) -> &mut WorkerInner {
        if self.inner.is_none() {
            let (job_tx, job_rx) = mpsc::channel::<Job>();
            let (result_tx, result_rx) = mpsc::channel::<DiffWorkerResult>();
            if let Err(error) = thread::Builder::new()
                .name(String::from("ee-diff-worker"))
                .spawn(move || worker_loop(job_rx, result_tx))
            {
                eprintln!("ee: warning: diff worker failed to start: {error}");
            }
            self.inner = Some(WorkerInner {
                jobs: job_tx,
                results: result_rx,
                file_generation: Arc::new(AtomicU64::new(0)),
                status_generation: Arc::new(AtomicU64::new(0)),
                next_file_generation: 0,
                next_status_generation: 0,
            });
        }
        self.inner.as_mut().expect("worker initialized")
    }

    /// Requests a repository status snapshot; returns its generation.
    pub(crate) fn request_status(&mut self, repo_root: PathBuf) -> u64 {
        self.request_target_status(repo_root, DiffTarget::WorkingTree)
    }

    /// Requests a status snapshot appropriate for `target` (working tree,
    /// revision range, merge-base, commit, or directory pair); returns its
    /// generation.
    pub(crate) fn request_target_status(&mut self, repo_root: PathBuf, target: DiffTarget) -> u64 {
        let inner = self.inner();
        inner.next_status_generation += 1;
        let generation = inner.next_status_generation;
        inner.status_generation.store(generation, Ordering::Relaxed);
        let job = Job {
            lane: Arc::clone(&inner.status_generation),
            generation,
            task: DiffTask::TargetStatus { repo_root, target },
        };
        if let Err(error) = inner.jobs.send(job) {
            eprintln!("ee: warning: diff worker unavailable: {error}");
        }
        generation
    }

    /// Requests a directory-pair status walk; shares the status lane.
    pub(crate) fn request_dir_status(&mut self, left: PathBuf, right: PathBuf) -> u64 {
        let inner = self.inner();
        inner.next_status_generation += 1;
        let generation = inner.next_status_generation;
        inner.status_generation.store(generation, Ordering::Relaxed);
        let job = Job {
            lane: Arc::clone(&inner.status_generation),
            generation,
            task: DiffTask::DirStatus { left, right },
        };
        if let Err(error) = inner.jobs.send(job) {
            eprintln!("ee: warning: diff worker unavailable: {error}");
        }
        generation
    }

    /// Requests a full diff file load; returns its generation.
    pub(crate) fn request_file(&mut self, spec: DiffLoadSpec) -> u64 {
        let inner = self.inner();
        inner.next_file_generation += 1;
        let generation = inner.next_file_generation;
        inner.file_generation.store(generation, Ordering::Relaxed);
        let job = Job {
            lane: Arc::clone(&inner.file_generation),
            generation,
            task: DiffTask::File { spec: Box::new(spec) },
        };
        if let Err(error) = inner.jobs.send(job) {
            eprintln!("ee: warning: diff worker unavailable: {error}");
        }
        generation
    }

    /// Requests a re-alignment for live edits; returns its generation.
    pub(crate) fn request_align(
        &mut self,
        left: Vec<String>,
        right: Vec<String>,
        options: DiffOptions,
    ) -> u64 {
        let inner = self.inner();
        inner.next_file_generation += 1;
        let generation = inner.next_file_generation;
        inner.file_generation.store(generation, Ordering::Relaxed);
        let job = Job {
            lane: Arc::clone(&inner.file_generation),
            generation,
            task: DiffTask::Align { left, right, options },
        };
        if let Err(error) = inner.jobs.send(job) {
            eprintln!("ee: warning: diff worker unavailable: {error}");
        }
        generation
    }

    /// Drains completed worker results without blocking.
    pub(crate) fn poll(&mut self) -> Vec<DiffWorkerResult> {
        let Some(inner) = self.inner.as_mut() else {
            return Vec::new();
        };
        let mut results = Vec::new();
        while let Ok(result) = inner.results.try_recv() {
            results.push(result);
        }
        results
    }
}

fn worker_loop(jobs: mpsc::Receiver<Job>, results: mpsc::Sender<DiffWorkerResult>) {
    while let Ok(job) = jobs.recv() {
        if job.lane.load(Ordering::Relaxed) != job.generation {
            continue;
        }
        let result = match job.task {
            DiffTask::TargetStatus { repo_root, target } => DiffWorkerResult::Status {
                generation: job.generation,
                result: load_target_status(&repo_root, &target),
            },
            DiffTask::DirStatus { left, right } => DiffWorkerResult::Status {
                generation: job.generation,
                result: load_dir_status(&left, &right),
            },
            DiffTask::File { spec } => DiffWorkerResult::File {
                generation: job.generation,
                result: Box::new(load_file(&spec)),
            },
            DiffTask::Align { left, right, options } => DiffWorkerResult::Align {
                generation: job.generation,
                diff: AlignedDiff::new(&left, &right, options),
            },
        };
        if job.lane.load(Ordering::Relaxed) != job.generation {
            continue;
        }
        if results.send(result).is_err() {
            break;
        }
    }
}

fn load_status(repo_root: &Path) -> Result<DiffStatusSnapshot, String> {
    let git = GitRepository::discover(repo_root)
        .map_err(|error| format!("Git repository error: {error}"))?
        .ok_or_else(|| String::from("not a Git repository"))?;
    let limits = GitReadLimits { max_status_files: STATUS_FILE_LIMIT, ..GitReadLimits::default() };
    let summary =
        git.status_entries(limits).map_err(|error| format!("git status failed: {error}"))?;
    Ok(DiffStatusSnapshot {
        entries: summary.entries,
        branch: summary.branch,
        detached: summary.detached,
        truncated: summary.truncated,
    })
}

fn load_target_status(repo_root: &Path, target: &DiffTarget) -> Result<DiffStatusSnapshot, String> {
    let git = GitRepository::discover(repo_root)
        .map_err(|error| format!("Git repository error ({})", error.message()))?
        .ok_or_else(|| String::from("not a Git repository"))?;
    let limits = GitReadLimits { max_status_files: STATUS_FILE_LIMIT, ..GitReadLimits::default() };
    let (summary, label) = match target {
        DiffTarget::RevRange { left, right } => {
            let left_source = BlobSource::Rev(left.clone());
            let right_source = match right {
                Some(right) => BlobSource::Rev(right.clone()),
                None => BlobSource::Worktree,
            };
            let summary = git
                .revision_entries(&left_source, &right_source, limits)
                .map_err(|error| format!("git diff failed ({})", error.message()))?;
            (summary, Some(target.label()))
        }
        DiffTarget::MergeBase { branch, head } => {
            let left_source = BlobSource::MergeBase { left: branch.clone(), right: head.clone() };
            let right_source = BlobSource::Rev(head.clone());
            let summary = git
                .revision_entries(&left_source, &right_source, limits)
                .map_err(|error| format!("git diff failed ({})", error.message()))?;
            (summary, Some(target.label()))
        }
        DiffTarget::Commit { rev } => {
            let parent_source = BlobSource::Rev(format!("{rev}^"));
            let right_source = BlobSource::Rev(rev.clone());
            let summary = match git.revision_entries(&parent_source, &right_source, limits) {
                Ok(summary) => summary,
                Err(error)
                    if matches!(
                        error.code(),
                        git2::ErrorCode::NotFound | git2::ErrorCode::InvalidSpec
                    ) =>
                {
                    git.revision_entries(&BlobSource::Empty, &right_source, limits)
                        .map_err(|error| format!("git diff failed ({})", error.message()))?
                }
                Err(error) => return Err(format!("git diff failed ({})", error.message())),
            };
            (summary, Some(target.label()))
        }
        _ => return load_status(repo_root),
    };
    Ok(DiffStatusSnapshot {
        entries: summary.entries,
        branch: label,
        detached: false,
        truncated: summary.truncated,
    })
}

/// Walks two directory trees and reports every changed relative path.
///
/// Symlinked files on the right (`git difftool --dir-diff`) are followed when
/// reading, and `.git` directories are skipped. The walk is bounded by
/// `STATUS_FILE_LIMIT` and marks `truncated` when more paths exist.
fn load_dir_status(left: &Path, right: &Path) -> Result<DiffStatusSnapshot, String> {
    let mut paths: BTreeMap<PathBuf, (bool, bool)> = BTreeMap::new();
    collect_dir_paths(left, left, &mut paths, true)?;
    collect_dir_paths(right, right, &mut paths, false)?;
    let truncated = paths.len() > STATUS_FILE_LIMIT;
    let mut entries = Vec::new();
    for (relative, (in_left, in_right)) in paths.into_iter().take(STATUS_FILE_LIMIT) {
        let left_path = left.join(&relative);
        let right_path = right.join(&relative);
        let left_bytes = in_left.then(|| std::fs::read(&left_path).ok()).flatten();
        let right_bytes = in_right.then(|| std::fs::read(&right_path).ok()).flatten();
        if in_left && in_right && left_bytes == right_bytes {
            continue;
        }
        let left_text = left_bytes.as_deref().map(|bytes| {
            let binary = bytes.iter().take(8192).any(|byte| *byte == 0);
            (String::from_utf8_lossy(bytes).into_owned(), binary)
        });
        let right_text = right_bytes.as_deref().map(|bytes| {
            let binary = bytes.iter().take(8192).any(|byte| *byte == 0);
            (String::from_utf8_lossy(bytes).into_owned(), binary)
        });
        let binary = left_text.as_ref().is_some_and(|(_, binary)| *binary)
            || right_text.as_ref().is_some_and(|(_, binary)| *binary);
        let left_lines =
            left_text.as_ref().map(|(text, _)| split_text_lines(text)).unwrap_or_default();
        let right_lines =
            right_text.as_ref().map(|(text, _)| split_text_lines(text)).unwrap_or_default();
        let (unstaged, additions, deletions, untracked) = if !in_left {
            (None, right_lines.len(), 0, true)
        } else if !in_right {
            (Some(GitChangeKind::Deleted), 0, left_lines.len(), false)
        } else if binary {
            (Some(GitChangeKind::Modified), 0, 0, false)
        } else {
            let diff = AlignedDiff::new(&left_lines, &right_lines, DiffOptions::default());
            let mut additions = 0usize;
            let mut deletions = 0usize;
            for hunk in diff.hunks() {
                additions += hunk.new_len;
                deletions += hunk.old_len;
            }
            (Some(GitChangeKind::Modified), additions, deletions, false)
        };
        entries.push(GitStatusEntry {
            path: relative,
            staged: None,
            unstaged,
            untracked,
            conflicted: false,
            staged_additions: 0,
            staged_deletions: 0,
            unstaged_additions: additions,
            unstaged_deletions: deletions,
            binary,
        });
    }
    let left_name = left.file_name().and_then(|name| name.to_str()).unwrap_or("left");
    let right_name = right.file_name().and_then(|name| name.to_str()).unwrap_or("right");
    Ok(DiffStatusSnapshot {
        entries,
        branch: Some(format!("{left_name} ⇔ {right_name}")),
        detached: false,
        truncated,
    })
}

fn collect_dir_paths(
    root: &Path,
    dir: &Path,
    paths: &mut BTreeMap<PathBuf, (bool, bool)>,
    is_left: bool,
) -> Result<(), String> {
    let reader = std::fs::read_dir(dir)
        .map_err(|error| format!("cannot read directory {}: {error}", dir.display()))?;
    for entry in reader {
        let entry = entry.map_err(|error| format!("directory walk failed: {error}"))?;
        let name = entry.file_name();
        if name == ".git" || name == ".git-hooks-disabled" {
            continue;
        }
        let path = entry.path();
        let Ok(metadata) = std::fs::metadata(&path) else { continue };
        if metadata.is_dir() {
            collect_dir_paths(root, &path, paths, is_left)?;
            continue;
        }
        let Ok(relative) = path.strip_prefix(root) else { continue };
        let slot = paths.entry(relative.to_path_buf()).or_insert((false, false));
        if is_left {
            slot.0 = true;
        } else {
            slot.1 = true;
        }
    }
    Ok(())
}

enum SideInput {
    Blob(BlobSource),
    File(PathBuf),
    Empty,
    Text(String),
}

struct DecodedSide {
    text: String,
    lines: Vec<String>,
    binary: bool,
    non_utf8: bool,
}

fn decode_side(bytes: Option<&[u8]>) -> DecodedSide {
    let Some(bytes) = bytes else {
        return DecodedSide {
            text: String::new(),
            lines: Vec::new(),
            binary: false,
            non_utf8: false,
        };
    };
    let binary = bytes.iter().take(8192).any(|byte| *byte == 0);
    match std::str::from_utf8(bytes) {
        Ok(text) => DecodedSide {
            text: text.to_owned(),
            lines: split_text_lines(text),
            binary,
            non_utf8: false,
        },
        Err(_) => {
            let text = String::from_utf8_lossy(bytes).into_owned();
            let lines = split_text_lines(&text);
            DecodedSide { text, lines, binary, non_utf8: true }
        }
    }
}

fn side_inputs(
    target: &DiffTarget,
    path: &Path,
    relative: Option<&Path>,
) -> (SideInput, SideInput) {
    match target {
        DiffTarget::WorkingTree | DiffTarget::AllChanges => {
            (SideInput::Blob(BlobSource::Head), SideInput::File(path.to_path_buf()))
        }
        DiffTarget::Staged => {
            (SideInput::Blob(BlobSource::Head), SideInput::Blob(BlobSource::Index))
        }
        DiffTarget::RevRange { left, right } => (
            SideInput::Blob(BlobSource::Rev(left.clone())),
            match right {
                Some(right) => SideInput::Blob(BlobSource::Rev(right.clone())),
                None => SideInput::File(path.to_path_buf()),
            },
        ),
        DiffTarget::MergeBase { branch, head } => (
            SideInput::Blob(BlobSource::MergeBase { left: branch.clone(), right: head.clone() }),
            SideInput::Blob(BlobSource::Rev(head.clone())),
        ),
        DiffTarget::Commit { rev } => (
            SideInput::Blob(BlobSource::Rev(format!("{rev}^"))),
            SideInput::Blob(BlobSource::Rev(rev.clone())),
        ),
        DiffTarget::TwoFiles { left, right } => {
            (SideInput::File(left.clone()), SideInput::File(right.clone()))
        }
        DiffTarget::Files { left, right, .. } => (
            left.clone().map_or(SideInput::Empty, SideInput::File),
            right.clone().map_or(SideInput::Empty, SideInput::File),
        ),
        DiffTarget::DirectoryPair { left, right, .. } => {
            let rel = relative.unwrap_or(path);
            let left_path = left.join(rel);
            let right_path = right.join(rel);
            (
                if left_path.exists() { SideInput::File(left_path) } else { SideInput::Empty },
                if right_path.exists() { SideInput::File(right_path) } else { SideInput::Empty },
            )
        }
        DiffTarget::TextPair { left, right, .. } => {
            (SideInput::Text(left.clone()), SideInput::Text(right.clone()))
        }
    }
}

fn read_side(
    input: &SideInput,
    git: Option<&GitRepository>,
    relative: Option<&Path>,
) -> Result<Option<Vec<u8>>, String> {
    match input {
        SideInput::File(path) => match std::fs::read(path) {
            Ok(bytes) => Ok(Some(bytes)),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(format!("cannot read {}: {error}", path.display())),
        },
        SideInput::Empty => Ok(None),
        SideInput::Text(text) => Ok(Some(text.as_bytes().to_vec())),
        SideInput::Blob(source) => {
            let git = git.ok_or_else(|| String::from("not a Git repository"))?;
            let path = relative.ok_or_else(|| String::from("path is outside the repository"))?;
            git.read_blob_bytes(source, path).map_err(|error| format!("{error}"))
        }
    }
}

fn load_file(spec: &DiffLoadSpec) -> Result<DiffFileSnapshot, String> {
    let git = match &spec.repo_root {
        Some(root) => GitRepository::discover(root)
            .map_err(|error| format!("Git repository error: {error}"))?,
        None => None,
    };
    let relative = spec.relative.as_deref();
    let (left_input, right_input) = side_inputs(&spec.target, &spec.path, relative);
    let mut notes = Vec::new();
    let left_bytes = match &spec.target {
        DiffTarget::Commit { rev } => match read_side(&left_input, git.as_ref(), relative) {
            Ok(bytes) => bytes,
            Err(_) if !commit_has_parent(spec.repo_root.as_deref(), rev) => {
                notes.push(String::from("root commit — comparing against empty tree"));
                None
            }
            Err(error) => return Err(error),
        },
        _ => read_side(&left_input, git.as_ref(), relative)?,
    };
    let right_bytes = read_side(&right_input, git.as_ref(), relative)?;

    let max_file_bytes = spec.max_file_bytes.max(1);
    let too_large = left_bytes.as_ref().is_some_and(|bytes| bytes.len() as u64 > max_file_bytes)
        || right_bytes.as_ref().is_some_and(|bytes| bytes.len() as u64 > max_file_bytes);
    let left_present = left_bytes.is_some();
    let right_present = right_bytes.is_some();
    let mut left = decode_side(left_bytes.as_deref());
    let mut right = decode_side(right_bytes.as_deref());
    let left_ending = detect_line_ending(&left.text);
    let right_ending = detect_line_ending(&right.text);
    if let Some(override_lines) = &spec.right_override
        && spec.target.right_is_live()
        && right_present
    {
        right.text = join_lines(override_lines, right_ending);
        right.lines = override_lines.clone();
    }
    let too_many_lines = left.lines.len() > DIFF_MAX_LINES || right.lines.len() > DIFF_MAX_LINES;
    let binary = left.binary || right.binary;
    let non_utf8 = left.non_utf8 || right.non_utf8;
    let limited = too_large || too_many_lines;

    let mut summary = None;
    if too_large {
        let label = if max_file_bytes.is_multiple_of(1024 * 1024) {
            format!("{} MiB", max_file_bytes / (1024 * 1024))
        } else {
            format!("{max_file_bytes} bytes")
        };
        summary = Some(format!("File exceeds the {label} diff limit — diff disabled"));
    } else if too_many_lines {
        summary =
            Some(format!("File exceeds the {DIFF_MAX_LINES} line diff limit — diff disabled"));
    } else if binary {
        summary = Some(String::from("Binary file — lossy preview, staging disabled"));
    } else if non_utf8 {
        summary = Some(String::from("Non-UTF-8 file — lossy read-only preview, staging disabled"));
    }
    if limited {
        // Drop oversized payloads before shipping them across the channel.
        left.text.clear();
        left.lines.clear();
        right.text.clear();
        right.lines.clear();
    }

    if !limited
        && left_present
        && right_present
        && left.text.contains('\n')
        && right.text.contains('\n')
        && left_ending != right_ending
    {
        notes.push(format!(
            "line endings differ: {} vs {}",
            ending_label(left_ending),
            ending_label(right_ending)
        ));
    }
    if let (Some(root), Some(relative)) = (&spec.repo_root, relative)
        && spec.target.uses_repo_path()
    {
        notes.extend(repo_notes(root, relative, &spec.target, &spec.path));
    }
    if let DiffTarget::TextPair { note: Some(note), .. } = &spec.target {
        notes.push(note.clone());
    }

    let right_live =
        spec.target.right_is_live() && right_present && !limited && !binary && !non_utf8;
    let staging_enabled = spec.target.supports_staging()
        && spec.repo_root.is_some()
        && relative.is_some()
        && !limited
        && !binary
        && !non_utf8;
    let diff = if limited {
        AlignedDiff::new(&[], &[], spec.options)
    } else {
        AlignedDiff::new(&left.lines, &right.lines, spec.options)
    };
    let title = match &spec.target {
        DiffTarget::Files { title, .. } | DiffTarget::TextPair { title, .. } => title.clone(),
        _ => relative
            .and_then(|path| path.file_name())
            .or_else(|| spec.path.file_name())
            .and_then(|name| name.to_str())
            .unwrap_or("diff")
            .to_owned(),
    };
    Ok(DiffFileSnapshot {
        title,
        left: DiffSideSnapshot {
            label: spec.target.left_label(),
            text: left.text,
            lines: left.lines,
        },
        right: DiffSideSnapshot {
            label: spec.target.right_label(),
            text: right.text,
            lines: right.lines,
        },
        diff,
        right_live,
        staging_enabled,
        summary,
        notes,
    })
}

fn ending_label(ending: LineEnding) -> &'static str {
    match ending {
        LineEnding::Lf => "LF",
        LineEnding::CrLf => "CRLF",
        LineEnding::Cr => "CR",
    }
}

fn commit_has_parent(repo_root: Option<&Path>, rev: &str) -> bool {
    let Some(root) = repo_root else {
        return true;
    };
    let Ok(repository) = git2::Repository::open(root) else {
        return true;
    };
    repository
        .revparse_single(rev)
        .ok()
        .and_then(|object| object.peel_to_commit().ok())
        .is_some_and(|commit| commit.parent_count() > 0)
}

fn repo_notes(
    repo_root: &Path,
    relative: &Path,
    target: &DiffTarget,
    worktree_path: &Path,
) -> Vec<String> {
    let Ok(repository) = git2::Repository::open(repo_root) else {
        return Vec::new();
    };
    let mut notes = Vec::new();
    let mut options = git2::StatusOptions::new();
    options
        .include_untracked(true)
        .include_unmodified(false)
        .renames_head_to_index(true)
        .renames_index_to_workdir(true);
    if let Ok(statuses) = repository.statuses(Some(&mut options)) {
        for entry in statuses.iter() {
            let Some(path) = entry.path() else { continue };
            let renamed_match = Path::new(path) == relative
                || entry
                    .head_to_index()
                    .and_then(|diff| diff.new_file().path().map(|new| new == relative))
                    .unwrap_or(false)
                || entry
                    .index_to_workdir()
                    .and_then(|diff| diff.new_file().path().map(|new| new == relative))
                    .unwrap_or(false);
            if !renamed_match {
                continue;
            }
            let status = entry.status();
            if status.contains(git2::Status::INDEX_RENAMED)
                || status.contains(git2::Status::WT_RENAMED)
            {
                notes.push(String::from("renamed file"));
            }
            break;
        }
    }
    let head_mode = repository
        .head()
        .ok()
        .and_then(|head| head.peel_to_tree().ok())
        .and_then(|tree| tree.get_path(relative).ok())
        .map(|entry| entry.filemode());
    let target_mode = match target {
        DiffTarget::Staged => repository
            .index()
            .ok()
            .and_then(|index| index.get_path(relative, 0))
            .map(|entry| entry.mode as i32),
        DiffTarget::WorkingTree | DiffTarget::AllChanges | DiffTarget::RevRange { .. } => {
            worktree_mode(worktree_path)
        }
        DiffTarget::MergeBase { .. }
        | DiffTarget::Commit { .. }
        | DiffTarget::TwoFiles { .. }
        | DiffTarget::Files { .. }
        | DiffTarget::DirectoryPair { .. }
        | DiffTarget::TextPair { .. } => None,
    };
    if let (Some(head), Some(current)) = (head_mode, target_mode)
        && head != current
    {
        notes.push(format!("mode {head:o} → {current:o}"));
    }
    notes
}

fn worktree_mode(path: &Path) -> Option<i32> {
    let metadata = std::fs::symlink_metadata(path).ok()?;
    if metadata.file_type().is_symlink() {
        return Some(0o120000);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if metadata.permissions().mode() & 0o111 != 0 { Some(0o100755) } else { Some(0o100644) }
    }
    #[cfg(not(unix))]
    {
        let _ = metadata;
        Some(0o100644)
    }
}
