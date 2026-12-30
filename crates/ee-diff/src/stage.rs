//! Pure-`git2` staging/unstaging by patching index blobs in memory.
//!
//! Whole-file staging copies the worktree content into an index blob;
//! hunk/line staging builds a fresh `AlignedDiff`, applies the selected
//! right-side span to the index lines, and writes the resulting blob as a new
//! `IndexEntry`. Nothing shells out to `git apply`.

use std::fmt;
use std::ops::Range;
use std::path::Path;

use git2::{Index, IndexEntry, IndexTime, Repository};

use crate::aligned::{AlignedDiff, AlignedRow, DiffOptions};
use crate::repo::GitRepository;
use crate::text::{LineEnding, detect_line_ending, join_lines, split_text_lines};

/// Errors raised by staging/unstaging operations.
#[derive(Debug)]
pub enum StageError {
    Git(git2::Error),
    Io(std::io::Error),
    Unsupported(String),
}

impl fmt::Display for StageError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            StageError::Git(error) => write!(formatter, "{error}"),
            StageError::Io(error) => write!(formatter, "{error}"),
            StageError::Unsupported(message) => write!(formatter, "{message}"),
        }
    }
}

impl std::error::Error for StageError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            StageError::Git(error) => Some(error),
            StageError::Io(error) => Some(error),
            StageError::Unsupported(_) => None,
        }
    }
}

impl From<git2::Error> for StageError {
    fn from(error: git2::Error) -> Self {
        StageError::Git(error)
    }
}

impl From<std::io::Error> for StageError {
    fn from(error: std::io::Error) -> Self {
        StageError::Io(error)
    }
}

/// Direction of a row-selection patch over an aligned diff.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PatchDirection {
    /// Apply the selected right-side (worktree) changes to the left (index).
    Stage,
    /// Revert the selected right-side (index) changes back to the left (HEAD).
    Unstage,
}

/// Computes the right-side line span covered by aligned rows `rows` of `diff`.
///
/// Rows with no right line (left-only deletions) contribute their right-side
/// insertion anchor so selecting a deletion-only hunk still selects a span.
pub fn right_span_for_rows(diff: &AlignedDiff, rows: Range<usize>) -> Option<Range<usize>> {
    let rows = diff.rows().get(rows)?;
    let mut span: Option<Range<usize>> = None;
    for row in rows {
        let right_line = match *row {
            AlignedRow::Pair { right_line, .. }
            | AlignedRow::LeftOnly { right_line, .. }
            | AlignedRow::RightOnly { right_line, .. } => right_line,
            AlignedRow::ContextFold { .. } => continue,
        };
        let row_span = right_line..right_line.saturating_add(1);
        span = Some(match span {
            None => row_span,
            Some(existing) => existing.start.min(row_span.start)..existing.end.max(row_span.end),
        });
    }
    span
}

/// Builds new right-side (index) lines by applying the selected span of
/// changed rows to `diff`.
pub fn patch_lines(
    diff: &AlignedDiff,
    right_span: &Range<usize>,
    direction: PatchDirection,
) -> Vec<String> {
    let left = diff.left_lines();
    let right = diff.right_lines();
    let mut out = Vec::with_capacity(left.len().max(right.len()));
    for row in diff.full_rows() {
        match *row {
            AlignedRow::Pair { left_line, right_line, modified } => {
                if !modified {
                    // Equal rows keep the base document's text so a
                    // whitespace-ignore mode never rewrites untouched lines.
                    let line = match direction {
                        PatchDirection::Stage => left.get(left_line),
                        PatchDirection::Unstage => right.get(right_line),
                    };
                    if let Some(line) = line {
                        out.push(line.clone());
                    }
                    continue;
                }
                let selected = in_span(right_span, right_line);
                let take_right = match direction {
                    PatchDirection::Stage => selected,
                    PatchDirection::Unstage => !selected,
                };
                let line = if take_right { right.get(right_line) } else { left.get(left_line) };
                if let Some(line) = line {
                    out.push(line.clone());
                }
            }
            AlignedRow::LeftOnly { left_line, right_line } => {
                let selected = in_span(right_span, right_line);
                let keep_left = match direction {
                    PatchDirection::Stage => !selected,
                    PatchDirection::Unstage => selected,
                };
                if keep_left && let Some(line) = left.get(left_line) {
                    out.push(line.clone());
                }
            }
            AlignedRow::RightOnly { right_line, .. } => {
                let selected = in_span(right_span, right_line);
                let keep_right = match direction {
                    PatchDirection::Stage => selected,
                    PatchDirection::Unstage => !selected,
                };
                if keep_right && let Some(line) = right.get(right_line) {
                    out.push(line.clone());
                }
            }
            AlignedRow::ContextFold { .. } => {}
        }
    }
    out
}

fn in_span(span: &Range<usize>, line: usize) -> bool {
    line >= span.start && line < span.end
}

/// Maps a right-side line span through `diff` to the smallest left-side line
/// span covering the aligned rows inside it.
pub fn left_span_for_right_span(
    diff: &AlignedDiff,
    right_span: &Range<usize>,
) -> Option<Range<usize>> {
    let mut span: Option<Range<usize>> = None;
    for row in diff.full_rows() {
        let (right_line, left_line) = match *row {
            AlignedRow::Pair { left_line, right_line, .. } => (right_line, Some(left_line)),
            AlignedRow::LeftOnly { left_line, right_line } => (right_line, Some(left_line)),
            AlignedRow::RightOnly { right_line, .. } => (right_line, None),
            AlignedRow::ContextFold { .. } => continue,
        };
        if !in_span(right_span, right_line) {
            continue;
        }
        let Some(left_line) = left_line else {
            continue;
        };
        let row_span = left_line..left_line + 1;
        span = Some(match span {
            None => row_span,
            Some(existing) => existing.start.min(row_span.start)..existing.end.max(row_span.end),
        });
    }
    span
}

impl GitRepository {
    /// Stages the whole worktree file (add, modify, or delete), preserving the
    /// executable bit and symlink mode.
    pub fn stage_file(&self, path: &Path) -> Result<(), StageError> {
        let repository = self.open()?;
        let relative = self.relative_path(path)?;
        let absolute = self.root().join(&relative);
        let mut index = repository.index()?;
        match std::fs::symlink_metadata(&absolute) {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                let target = std::fs::read_link(&absolute)?;
                let bytes = target.to_string_lossy().into_owned().into_bytes();
                put_index_entry(&repository, &mut index, &relative, &bytes, 0o120000)?;
            }
            Ok(metadata) if metadata.is_file() => {
                let bytes = std::fs::read(&absolute)?;
                let mode = worktree_file_mode(&metadata, index.get_path(&relative, 0));
                put_index_entry(&repository, &mut index, &relative, &bytes, mode)?;
            }
            Ok(_) => {
                return Err(StageError::Unsupported(format!(
                    "cannot stage non-file path {}",
                    relative.display()
                )));
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                index.remove_path(&relative)?;
                index.write()?;
                return Ok(());
            }
            Err(error) => return Err(StageError::Io(error)),
        }
        index.write()?;
        Ok(())
    }

    /// Unstages the whole file: resets its index entry to the HEAD blob, or
    /// removes the entry when HEAD does not track the path.
    pub fn unstage_file(&self, path: &Path) -> Result<(), StageError> {
        let repository = self.open()?;
        let relative = self.relative_path(path)?;
        let mut index = repository.index()?;
        remove_path_lenient(&mut index, &relative)?;
        if let Some((id, mode)) = head_entry(&repository, &relative)? {
            add_raw_entry(&mut index, &relative, id, mode, 0)?;
        }
        index.write()?;
        Ok(())
    }

    /// Stages the worktree changes inside the right-side line span `right_span`
    /// (index ↔ worktree alignment).
    pub fn stage_right_span(
        &self,
        path: &Path,
        right_span: Range<usize>,
        options: DiffOptions,
    ) -> Result<bool, StageError> {
        let worktree_bytes = std::fs::read(self.root().join(self.relative_path(path)?))?;
        let worktree_text = decode_utf8(&worktree_bytes)?;
        let worktree_lines = split_text_lines(&worktree_text);
        self.stage_right_span_from_lines(path, &worktree_lines, right_span, options)
    }

    /// Stages the worktree changes inside `right_span` using live logical lines
    /// (e.g. unsaved editor buffer contents) instead of re-reading the file.
    pub fn stage_right_span_from_lines(
        &self,
        path: &Path,
        worktree_lines: &[String],
        right_span: Range<usize>,
        options: DiffOptions,
    ) -> Result<bool, StageError> {
        let repository = self.open()?;
        let relative = self.relative_path(path)?;
        let mut index = repository.index()?;
        let index_bytes = match index.get_path(&relative, 0) {
            Some(entry) => Some(repository.find_blob(entry.id)?.content().to_vec()),
            None => None,
        };
        let index_text = decode_utf8(index_bytes.as_deref().unwrap_or_default())?;
        let left_lines = split_text_lines(&index_text);
        let diff = AlignedDiff::new(&left_lines, worktree_lines, options);
        let new_lines = patch_lines(&diff, &right_span, PatchDirection::Stage);
        if new_lines == left_lines {
            return Ok(false);
        }
        let worktree_path = self.root().join(&relative);
        let worktree_bytes = std::fs::read(&worktree_path).unwrap_or_default();
        let line_ending = if index_text.is_empty() {
            detect_line_ending(&String::from_utf8_lossy(&worktree_bytes))
        } else {
            detect_line_ending(&index_text)
        };
        let worktree_metadata = std::fs::symlink_metadata(&worktree_path).ok();
        let fallback_mode = worktree_metadata
            .as_ref()
            .map(|metadata| worktree_file_mode(metadata, None))
            .unwrap_or(0o100644);
        let existing = index.get_path(&relative, 0);
        write_lines_entry(
            &repository,
            &mut index,
            &relative,
            &new_lines,
            line_ending,
            existing,
            fallback_mode,
        )?;
        index.write()?;
        Ok(true)
    }

    /// Stages the whole file from logical lines (live buffer contents).
    pub fn stage_lines(&self, path: &Path, worktree_lines: &[String]) -> Result<(), StageError> {
        let repository = self.open()?;
        let relative = self.relative_path(path)?;
        let mut index = repository.index()?;
        let existing = index.get_path(&relative, 0);
        let worktree_path = self.root().join(&relative);
        let worktree_bytes = std::fs::read(&worktree_path).unwrap_or_default();
        let line_ending = existing
            .as_ref()
            .and_then(|entry| repository.find_blob(entry.id).ok())
            .map(|blob| detect_line_ending(&String::from_utf8_lossy(blob.content())))
            .unwrap_or_else(|| detect_line_ending(&String::from_utf8_lossy(&worktree_bytes)));
        let metadata = std::fs::symlink_metadata(&worktree_path).ok();
        let fallback_mode = metadata
            .as_ref()
            .map(|metadata| worktree_file_mode(metadata, None))
            .unwrap_or(0o100644);
        write_lines_entry(
            &repository,
            &mut index,
            &relative,
            worktree_lines,
            line_ending,
            existing,
            fallback_mode,
        )?;
        index.write()?;
        Ok(())
    }

    /// Unstages the index changes inside the index line span `right_span`
    /// (HEAD ↔ index alignment).
    pub fn unstage_right_span(
        &self,
        path: &Path,
        right_span: Range<usize>,
        options: DiffOptions,
    ) -> Result<bool, StageError> {
        let repository = self.open()?;
        let relative = self.relative_path(path)?;
        let mut index = repository.index()?;
        let head_bytes = head_entry(&repository, &relative)?
            .map(|(id, _)| repository.find_blob(id).map(|blob| blob.content().to_vec()))
            .transpose()?;
        let index_bytes = match index.get_path(&relative, 0) {
            Some(entry) => Some(repository.find_blob(entry.id)?.content().to_vec()),
            None => None,
        };
        let head_text = decode_utf8(head_bytes.as_deref().unwrap_or_default())?;
        let index_text = decode_utf8(index_bytes.as_deref().unwrap_or_default())?;
        let left_lines = split_text_lines(&head_text);
        let right_lines = split_text_lines(&index_text);
        let diff = AlignedDiff::new(&left_lines, &right_lines, options);
        let new_lines = patch_lines(&diff, &right_span, PatchDirection::Unstage);
        if new_lines == right_lines {
            return Ok(false);
        }
        if new_lines.is_empty() && head_bytes.is_none() {
            remove_path_lenient(&mut index, &relative)?;
            index.write()?;
            return Ok(true);
        }
        let line_ending = if index_text.is_empty() {
            detect_line_ending(&head_text)
        } else {
            detect_line_ending(&index_text)
        };
        let head_mode = head_entry(&repository, &relative)?.map(|(_, mode)| mode);
        let mode = head_mode
            .or_else(|| index.get_path(&relative, 0).map(|entry| entry.mode))
            .unwrap_or(0o100644);
        let text = join_lines(&new_lines, line_ending);
        let id = repository.blob(text.as_bytes())?;
        remove_conflict_stages(&mut index, &relative)?;
        add_raw_entry(&mut index, &relative, id, mode, text.len())?;
        index.write()?;
        Ok(true)
    }
}

/// Stages a full-file blob from `lines` using `line_ending`; shared by tests.
pub fn write_index_lines(
    repository: &Repository,
    relative: &Path,
    lines: &[String],
    line_ending: LineEnding,
    mode: u32,
) -> Result<(), git2::Error> {
    let mut index = repository.index()?;
    let text = join_lines(lines, line_ending);
    let id = repository.blob(text.as_bytes())?;
    remove_conflict_stages(&mut index, relative)?;
    add_raw_entry(&mut index, relative, id, mode, text.len())?;
    index.write()
}

fn decode_utf8(bytes: &[u8]) -> Result<String, StageError> {
    std::str::from_utf8(bytes)
        .map(str::to_owned)
        .map_err(|_| StageError::Unsupported(String::from("cannot stage non-UTF-8 content")))
}

fn write_lines_entry(
    repository: &Repository,
    index: &mut Index,
    relative: &Path,
    lines: &[String],
    line_ending: LineEnding,
    existing: Option<IndexEntry>,
    fallback_mode: u32,
) -> Result<(), StageError> {
    let text = join_lines(lines, line_ending);
    let id = repository.blob(text.as_bytes())?;
    let mode = existing.map(|entry| entry.mode).unwrap_or(fallback_mode);
    remove_conflict_stages(index, relative)?;
    add_raw_entry(index, relative, id, mode, text.len())?;
    Ok(())
}

fn put_index_entry(
    repository: &Repository,
    index: &mut Index,
    relative: &Path,
    bytes: &[u8],
    mode: u32,
) -> Result<(), git2::Error> {
    let id = repository.blob(bytes)?;
    remove_conflict_stages(index, relative)?;
    add_raw_entry(index, relative, id, mode, bytes.len())?;
    Ok(())
}

fn path_bytes(relative: &Path) -> Vec<u8> {
    relative.to_string_lossy().replace('\\', "/").into_bytes()
}

fn add_raw_entry(
    index: &mut Index,
    relative: &Path,
    id: git2::Oid,
    mode: u32,
    size: usize,
) -> Result<(), git2::Error> {
    let path = path_bytes(relative);
    let flags = (path.len().min(0x0fff)) as u16;
    let entry = IndexEntry {
        ctime: IndexTime::new(0, 0),
        mtime: IndexTime::new(0, 0),
        dev: 0,
        ino: 0,
        mode,
        uid: 0,
        gid: 0,
        file_size: size.min(u32::MAX as usize) as u32,
        id,
        flags,
        flags_extended: 0,
        path,
    };
    index.add(&entry)
}

fn remove_conflict_stages(index: &mut Index, relative: &Path) -> Result<(), git2::Error> {
    for stage in 1..=3 {
        match index.remove(relative, stage) {
            Ok(()) => {}
            Err(error) if error.code() == git2::ErrorCode::NotFound => {}
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

fn remove_path_lenient(index: &mut Index, relative: &Path) -> Result<(), git2::Error> {
    match index.remove_path(relative) {
        Ok(()) => Ok(()),
        Err(error) if error.code() == git2::ErrorCode::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

fn head_entry(
    repository: &Repository,
    relative: &Path,
) -> Result<Option<(git2::Oid, u32)>, git2::Error> {
    let Some(tree) = repository.head().ok().and_then(|head| head.peel_to_tree().ok()) else {
        return Ok(None);
    };
    let Ok(entry) = tree.get_path(relative) else {
        return Ok(None);
    };
    if entry.kind() != Some(git2::ObjectType::Blob) {
        return Ok(None);
    }
    Ok(Some((entry.id(), u32::try_from(entry.filemode()).unwrap_or(0o100644))))
}

fn worktree_file_mode(metadata: &std::fs::Metadata, existing: Option<IndexEntry>) -> u32 {
    #[cfg(unix)]
    {
        let _ = existing;
        use std::os::unix::fs::PermissionsExt;
        if metadata.permissions().mode() & 0o111 != 0 { 0o100755 } else { 0o100644 }
    }
    #[cfg(not(unix))]
    {
        let _ = metadata;
        match existing.map(|entry| entry.mode) {
            Some(0o100755) => 0o100755,
            _ => 0o100644,
        }
    }
}
