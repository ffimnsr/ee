//! Per-buffer Git gutter signs, blame, and unified scratch-diff rendering.

use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::io;
use std::path::{Path, PathBuf};
use std::time::Instant;

use similar::{ChangeTag, TextDiff};

use crate::repo::{
    GitRepository, absolutize_path, branch_from_repository, git_error, normalize_pathspec,
};

/// Cached per-buffer Git state used by gutter signs and statusline output.
#[derive(Debug, Clone)]
pub struct GitBufferCache {
    pub fingerprint: u64,
    pub path: Option<PathBuf>,
    pub last_refresh: Instant,
    pub status: Option<GitBufferStatus>,
}

/// Gutter sign kind for a changed line.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum GitSign {
    Added,
    Modified,
    Deleted,
}

impl GitSign {
    /// Single-character gutter marker for this sign.
    pub fn marker(self) -> char {
        match self {
            GitSign::Added => '+',
            GitSign::Modified => '~',
            GitSign::Deleted => '-',
        }
    }
}

/// Kind of line inside a unified scratch diff hunk.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiffLineKind {
    Added,
    Removed,
}

/// One removed or added line inside a scratch diff hunk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiffLine {
    pub kind: DiffLineKind,
    pub text: String,
}

/// One contiguous changed region in a buffer, used for gutter navigation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitHunk {
    pub old_start: usize,
    pub old_count: usize,
    pub new_start: usize,
    pub new_count: usize,
    pub display_line: usize,
    pub sign: GitSign,
    pub lines: Vec<DiffLine>,
}

impl GitHunk {
    /// Whether `line` (0-based logical line in the current buffer) belongs to this hunk.
    pub fn contains_line(&self, line: usize) -> bool {
        if self.new_count == 0 {
            line == self.display_line
        } else {
            line >= self.new_start && line < self.new_start + self.new_count
        }
    }
}

/// Per-buffer HEAD comparison snapshot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitBufferStatus {
    pub repo_root: PathBuf,
    pub repo_name: String,
    pub repo_relative: String,
    pub branch: String,
    pub tracked: bool,
    pub dirty: bool,
    pub hunks: Vec<GitHunk>,
    pub line_signs: HashMap<usize, GitSign>,
}

impl GitBufferStatus {
    /// Sign for a 0-based logical line, if changed.
    pub fn sign_for_line(&self, line: usize) -> Option<GitSign> {
        self.line_signs.get(&line).copied()
    }

    /// Hunk covering `line`, if any.
    pub fn hunk_at_line(&self, line: usize) -> Option<&GitHunk> {
        self.hunks.iter().find(|hunk| hunk.contains_line(line))
    }

    /// Next hunk display line after `cursor_line`, wrapping to the first hunk.
    pub fn next_hunk_line(&self, cursor_line: usize) -> Option<usize> {
        self.hunks
            .iter()
            .find(|hunk| hunk.display_line > cursor_line)
            .map(|hunk| hunk.display_line)
            .or_else(|| self.hunks.first().map(|hunk| hunk.display_line))
    }

    /// Previous hunk display line before `cursor_line`, wrapping to the last hunk.
    pub fn prev_hunk_line(&self, cursor_line: usize) -> Option<usize> {
        self.hunks
            .iter()
            .rev()
            .find(|hunk| hunk.display_line < cursor_line)
            .map(|hunk| hunk.display_line)
            .or_else(|| self.hunks.last().map(|hunk| hunk.display_line))
    }

    /// First hunk display line.
    pub fn first_hunk_line(&self) -> Option<usize> {
        self.hunks.first().map(|hunk| hunk.display_line)
    }

    /// Last hunk display line.
    pub fn last_hunk_line(&self) -> Option<usize> {
        self.hunks.last().map(|hunk| hunk.display_line)
    }
}

/// Bounded blame information for one line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitBlameInfo {
    pub commit: String,
    pub author: String,
    pub summary: String,
    pub author_time: Option<String>,
}

/// Fingerprint of a buffer path plus its current line texts.
pub fn buffer_fingerprint(path: Option<&Path>, lines: &[String]) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    path.hash(&mut hasher);
    for line in lines {
        line.hash(&mut hasher);
    }
    hasher.finish()
}

/// Compares `current_lines` against the HEAD blob for `path`.
pub fn inspect_buffer(
    path: &Path,
    current_lines: &[String],
) -> io::Result<Option<GitBufferStatus>> {
    let path = absolutize_path(path);
    let Some(repository) = GitRepository::discover(&path).map_err(git_error)? else {
        return Ok(None);
    };
    let repo_relative = match repository.relative_path(&path) {
        Ok(path) => normalize_pathspec(&path),
        Err(_) => return Ok(None),
    };
    let branch = branch_name(&repository).unwrap_or_else(|_| String::from("HEAD"));
    let tracked_blob = read_head_blob(&repository, &repo_relative)?;
    let tracked = tracked_blob.is_some();
    // With no HEAD blob there is no baseline: diffing the whole buffer against
    // an empty base would paint every line as added in the gutter. Untracked,
    // gitignored, and staged-but-uncommitted files therefore get no gutter
    // signs (the statusline `*` still marks them dirty); hunks stay available
    // for `:gdiff` and hunk navigation while the file is not in HEAD.
    let (hunks, mut line_signs) = diff_hunks(&tracked_blob.unwrap_or_default(), current_lines);
    if !tracked {
        line_signs.clear();
    }

    Ok(Some(GitBufferStatus {
        repo_name: repository
            .root()
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("repo")
            .to_owned(),
        repo_root: repository.root().to_path_buf(),
        repo_relative,
        branch,
        tracked,
        dirty: !hunks.is_empty() || !tracked,
        hunks,
        line_signs,
    }))
}

/// Resolves blame for `line` (0-based) in `path`, if available.
pub fn blame_line(path: &Path, line: usize) -> io::Result<Option<GitBlameInfo>> {
    let path = absolutize_path(path);
    let Some(repository) = GitRepository::discover(&path).map_err(git_error)? else {
        return Ok(None);
    };
    let repo_relative = match repository.relative_path(&path) {
        Ok(path) => path,
        Err(_) => return Ok(None),
    };
    let repository_handle = repository.open().map_err(git_error)?;
    let mut options = git2::BlameOptions::new();
    options.min_line(line + 1).max_line(line + 1);
    let blame = match repository_handle.blame_file(&repo_relative, Some(&mut options)) {
        Ok(blame) => blame,
        Err(_) => return Ok(None),
    };
    let Some(hunk) = blame.get_line(line + 1) else {
        return Ok(None);
    };
    let commit = hunk.final_commit_id();
    let author = hunk.final_signature().name().unwrap_or_default().to_owned();
    let author_time = Some(hunk.final_signature().when().seconds().to_string());
    let summary = repository_handle
        .find_commit(commit)
        .ok()
        .and_then(|commit| commit.summary().map(str::to_owned))
        .unwrap_or_default();

    Ok(Some(GitBlameInfo { commit: commit.to_string(), author, summary, author_time }))
}

/// Renders unified scratch-diff text for `status` and optionally one `hunk`.
pub fn render_diff(status: &GitBufferStatus, hunk: Option<&GitHunk>) -> String {
    let old_path = if status.tracked {
        format!("a/{}", status.repo_relative)
    } else {
        String::from("/dev/null")
    };
    let new_path = format!("b/{}", status.repo_relative);

    let mut out = String::new();
    out.push_str(&format!("diff --git {old_path} {new_path}\n"));
    out.push_str(&format!("--- {old_path}\n"));
    out.push_str(&format!("+++ {new_path}\n"));

    let hunks = hunk.map(|single| vec![single.clone()]).unwrap_or_else(|| status.hunks.clone());

    for item in hunks {
        out.push_str(&format!(
            "@@ -{} +{} @@\n",
            format_hunk_range(item.old_start, item.old_count),
            format_hunk_range(item.new_start, item.new_count)
        ));
        for line in item.lines {
            let prefix = match line.kind {
                DiffLineKind::Added => '+',
                DiffLineKind::Removed => '-',
            };
            out.push(prefix);
            out.push_str(&line.text);
            out.push('\n');
        }
    }

    if status.hunks.is_empty() {
        out.push_str("(no changes)\n");
    }

    out
}

/// Formats one blame entry for the statusline/hover popup.
pub fn format_blame(blame: &GitBlameInfo, line: usize) -> String {
    let short_commit: String = blame.commit.chars().take(8).collect();
    let author = if blame.author.is_empty() { "unknown" } else { &blame.author };
    let summary = if blame.summary.is_empty() { "(no summary)" } else { &blame.summary };
    let time_suffix =
        blame.author_time.as_deref().map(|value| format!(" | t={value}")).unwrap_or_default();
    format!("line {} | {} | {} | {}{}", line + 1, short_commit, author, summary, time_suffix)
}

fn branch_name(repository: &GitRepository) -> io::Result<String> {
    let repository_handle = repository.open().map_err(git_error)?;
    if let Some(branch) = branch_from_repository(&repository_handle).map_err(git_error)? {
        return Ok(branch);
    }
    if repository_handle.head_detached().unwrap_or(false)
        && let Ok(head) = repository_handle.head()
        && let Some(target) = head.target()
    {
        return Ok(target.to_string().chars().take(8).collect());
    }
    Ok(String::from("HEAD"))
}

fn read_head_blob(
    repository: &GitRepository,
    repo_relative: &str,
) -> io::Result<Option<Vec<String>>> {
    Ok(repository
        .head_blob_lines(Path::new(repo_relative))
        .map_err(git_error)?
        .map(|lines| lines.into_iter().collect()))
}

fn format_hunk_range(start: usize, count: usize) -> String {
    if count == 0 {
        format!("{},0", start)
    } else if count == 1 {
        (start + 1).to_string()
    } else {
        format!("{},{}", start + 1, count)
    }
}

pub(crate) fn diff_hunks(
    old_lines: &[String],
    new_lines: &[String],
) -> (Vec<GitHunk>, HashMap<usize, GitSign>) {
    let old_text = old_lines.join("\n");
    let new_text = new_lines.join("\n");
    let diff = TextDiff::from_lines(&old_text, &new_text);

    let mut hunks = Vec::new();
    let mut signs = HashMap::new();
    let mut next_old = 0usize;
    let mut next_new = 0usize;
    let mut current: Option<PendingHunk> = None;

    for change in diff.iter_all_changes() {
        match change.tag() {
            ChangeTag::Equal => {
                if let Some(hunk) = current.take() {
                    finalize_hunk(hunk, new_lines.len(), &mut hunks, &mut signs);
                }
                next_old = change.old_index().map_or(next_old, |index| index + 1);
                next_new = change.new_index().map_or(next_new, |index| index + 1);
            }
            ChangeTag::Delete => {
                let old_index = change.old_index().unwrap_or(next_old);
                let hunk = current.get_or_insert_with(|| PendingHunk::new(next_old, next_new));
                hunk.old_count += 1;
                hunk.has_delete = true;
                hunk.lines.push(DiffLine {
                    kind: DiffLineKind::Removed,
                    text: trim_line_ending(change.value()),
                });
                next_old = old_index + 1;
            }
            ChangeTag::Insert => {
                let new_index = change.new_index().unwrap_or(next_new);
                let hunk = current.get_or_insert_with(|| PendingHunk::new(next_old, next_new));
                hunk.new_count += 1;
                hunk.has_insert = true;
                hunk.lines.push(DiffLine {
                    kind: DiffLineKind::Added,
                    text: trim_line_ending(change.value()),
                });
                next_new = new_index + 1;
            }
        }
    }

    if let Some(hunk) = current.take() {
        finalize_hunk(hunk, new_lines.len(), &mut hunks, &mut signs);
    }

    (hunks, signs)
}

fn trim_line_ending(value: &str) -> String {
    value.strip_suffix('\n').unwrap_or(value).to_owned()
}

fn finalize_hunk(
    hunk: PendingHunk,
    new_len: usize,
    hunks: &mut Vec<GitHunk>,
    signs: &mut HashMap<usize, GitSign>,
) {
    let sign = match (hunk.has_insert, hunk.has_delete) {
        (true, true) => GitSign::Modified,
        (true, false) => GitSign::Added,
        (false, true) => GitSign::Deleted,
        (false, false) => return,
    };
    let display_line = if hunk.new_count == 0 {
        if new_len == 0 { 0 } else { hunk.new_start.min(new_len.saturating_sub(1)) }
    } else {
        hunk.new_start
    };

    if hunk.new_count == 0 {
        signs.insert(display_line, sign);
    } else {
        for line in hunk.new_start..(hunk.new_start + hunk.new_count) {
            signs.insert(line, sign);
        }
    }

    hunks.push(GitHunk {
        old_start: hunk.old_start,
        old_count: hunk.old_count,
        new_start: hunk.new_start,
        new_count: hunk.new_count,
        display_line,
        sign,
        lines: hunk.lines,
    });
}

#[derive(Debug)]
struct PendingHunk {
    old_start: usize,
    old_count: usize,
    new_start: usize,
    new_count: usize,
    has_insert: bool,
    has_delete: bool,
    lines: Vec<DiffLine>,
}

impl PendingHunk {
    fn new(old_start: usize, new_start: usize) -> Self {
        Self {
            old_start,
            old_count: 0,
            new_start,
            new_count: 0,
            has_insert: false,
            has_delete: false,
            lines: Vec::new(),
        }
    }
}

#[cfg(test)]
pub(crate) fn split_blob_lines_for_test(text: &str) -> Vec<String> {
    crate::text::split_frontend_lines(text)
}

#[cfg(test)]
pub(crate) fn lexical_normalize_for_test(path: &Path) -> PathBuf {
    crate::repo::lexical_normalize(path)
}
