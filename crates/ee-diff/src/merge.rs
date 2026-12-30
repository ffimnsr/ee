//! Three-way merge session model: Git index stage loading, conflict resolution,
//! and live result-range anchor tracking.

use std::fmt;
use std::ops::Range;
use std::path::Path;

use git2::Repository;
use similar::{Algorithm, DiffOp, capture_diff_slices};

use crate::conflict::{StrayConflictMarker, parse_conflict_markers, scan_conflict_markers};
use crate::text::{LineEnding, detect_line_ending, join_lines, split_text_lines};

/// One side of a three-way merge, stored as logical lines plus its line ending.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MergeSide {
    pub lines: Vec<String>,
    pub line_ending: LineEnding,
}

impl MergeSide {
    /// Decodes bytes lossily and splits into logical lines.
    pub fn from_bytes(bytes: &[u8]) -> Self {
        let text = String::from_utf8_lossy(bytes);
        Self::from_text(&text)
    }

    /// Splits text into logical lines while recording its line ending.
    pub fn from_text(text: &str) -> Self {
        Self { lines: split_text_lines(text), line_ending: detect_line_ending(text) }
    }

    /// Reconstructs text using this side's detected line ending.
    pub fn text(&self) -> String {
        join_lines(&self.lines, self.line_ending)
    }
}

/// Git index stages 1/2/3 loaded for one conflicted path.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MergeStages {
    pub base: Option<MergeSide>,
    pub ours: Option<MergeSide>,
    pub theirs: Option<MergeSide>,
}

impl MergeStages {
    /// Whether any conflict stage entry exists (missing stages are normal for
    /// add/add and delete/modify conflicts).
    pub fn has_conflict_entries(&self) -> bool {
        self.base.is_some() || self.ours.is_some() || self.theirs.is_some()
    }
}

/// Errors produced while loading a merge session from disk/Git.
#[derive(Debug)]
pub enum MergeError {
    Git(git2::Error),
    Io(std::io::Error),
}

impl fmt::Display for MergeError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            MergeError::Git(error) => write!(formatter, "{error}"),
            MergeError::Io(error) => write!(formatter, "{error}"),
        }
    }
}

impl std::error::Error for MergeError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            MergeError::Git(error) => Some(error),
            MergeError::Io(error) => Some(error),
        }
    }
}

impl From<git2::Error> for MergeError {
    fn from(error: git2::Error) -> Self {
        MergeError::Git(error)
    }
}

impl From<std::io::Error> for MergeError {
    fn from(error: std::io::Error) -> Self {
        MergeError::Io(error)
    }
}

/// Resolution chosen for one conflict hunk.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ConflictResolution {
    #[default]
    Unresolved,
    Ours,
    Theirs,
    BothOursFirst,
    BothTheirsFirst,
    Base,
    Custom,
}

impl ConflictResolution {
    /// Human-readable label for status panes.
    pub const fn label(self) -> &'static str {
        match self {
            ConflictResolution::Unresolved => "unresolved",
            ConflictResolution::Ours => "ours",
            ConflictResolution::Theirs => "theirs",
            ConflictResolution::BothOursFirst => "both (ours first)",
            ConflictResolution::BothTheirsFirst => "both (theirs first)",
            ConflictResolution::Base => "base",
            ConflictResolution::Custom => "custom",
        }
    }
}

/// One conflict hunk with its current anchor in the live result document.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConflictHunk {
    pub id: usize,
    /// Current line range in the live result document.
    pub result_range: Range<usize>,
    /// Initial range when the session was loaded.
    pub original_range: Range<usize>,
    pub ours: Vec<String>,
    pub base: Vec<String>,
    pub has_base: bool,
    pub theirs: Vec<String>,
    pub resolution: ConflictResolution,
    /// Original block lines (marker block for parsed conflicts, initial file
    /// slice for synthesized conflicts), used by `Unresolved` restoration.
    pub original_lines: Vec<String>,
}

impl ConflictHunk {
    /// Whether this hunk no longer needs user resolution.
    pub fn is_resolved(&self) -> bool {
        self.resolution != ConflictResolution::Unresolved
    }

    /// Replacement lines for a fixed resolution variant. `Custom` and
    /// `Unresolved` are handled by [`MergeSession::resolve`].
    pub fn replacement_lines(&self, resolution: ConflictResolution) -> Vec<String> {
        match resolution {
            ConflictResolution::Ours => self.ours.clone(),
            ConflictResolution::Theirs => self.theirs.clone(),
            ConflictResolution::BothOursFirst => {
                let mut lines = self.ours.clone();
                lines.extend(self.theirs.iter().cloned());
                lines
            }
            ConflictResolution::BothTheirsFirst => {
                let mut lines = self.theirs.clone();
                lines.extend(self.ours.iter().cloned());
                lines
            }
            ConflictResolution::Base => self.base.clone(),
            ConflictResolution::Unresolved => self.original_lines.clone(),
            ConflictResolution::Custom => Vec::new(),
        }
    }
}

/// Edit to apply to the live result buffer for a resolution pick.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResultEdit {
    pub range: Range<usize>,
    pub lines: Vec<String>,
}

/// Live three-way merge model.
#[derive(Debug, Clone)]
pub struct MergeSession {
    pub stages: MergeStages,
    pub result_lines: Vec<String>,
    pub result_line_ending: LineEnding,
    pub conflicts: Vec<ConflictHunk>,
}

impl MergeSession {
    /// Builds a merge session from loaded stages and current result text,
    /// parsing standard/diff3/zdiff3 conflict markers in the result.
    pub fn from_result(stages: MergeStages, result_text: &str) -> Self {
        let result_line_ending = detect_line_ending(result_text);
        let result_lines = split_text_lines(result_text);
        let blocks = parse_conflict_markers(&result_lines).unwrap_or_default();
        let mut conflicts: Vec<ConflictHunk> = blocks
            .into_iter()
            .enumerate()
            .map(|(id, block)| ConflictHunk {
                id,
                result_range: block.start_line..block.end_line,
                original_range: block.start_line..block.end_line,
                ours: block.ours,
                base: block.base,
                has_base: block.has_base,
                theirs: block.theirs,
                resolution: ConflictResolution::Unresolved,
                original_lines: block.marker_lines,
            })
            .collect();
        if conflicts.is_empty() && stages.has_conflict_entries() {
            conflicts.push(ConflictHunk {
                id: 0,
                result_range: 0..result_lines.len(),
                original_range: 0..result_lines.len(),
                ours: stages.ours.as_ref().map(|side| side.lines.clone()).unwrap_or_default(),
                base: stages.base.as_ref().map(|side| side.lines.clone()).unwrap_or_default(),
                has_base: stages.base.is_some(),
                theirs: stages.theirs.as_ref().map(|side| side.lines.clone()).unwrap_or_default(),
                resolution: ConflictResolution::Unresolved,
                original_lines: result_lines.clone(),
            });
        }
        Self { stages, result_lines, result_line_ending, conflicts }
    }

    /// Parses a conflicted file into a session without Git stages.
    pub fn from_text(result_text: &str) -> Self {
        Self::from_result(MergeStages::default(), result_text)
    }

    /// Loads a conflicted path's Git index stage 1/2/3 blobs and its worktree
    /// result. Missing stages are preserved as `None` for add/add and
    /// delete/modify conflicts.
    pub fn from_git_index(repo_root: &Path, file_path: &Path) -> Result<Self, MergeError> {
        let repository = Repository::discover(repo_root)?;
        let workdir = repository
            .workdir()
            .ok_or_else(|| git2::Error::from_str("cannot merge in a bare repository"))?
            .to_path_buf();
        let relative = if file_path.is_absolute() {
            let canonical_root = workdir.canonicalize().unwrap_or_else(|_| workdir.clone());
            let canonical_file =
                file_path.canonicalize().unwrap_or_else(|_| file_path.to_path_buf());
            canonical_file
                .strip_prefix(&canonical_root)
                .or_else(|_| file_path.strip_prefix(&workdir))
                .map(Path::to_path_buf)
                .map_err(|_| git2::Error::from_str("merge path is outside repository root"))?
        } else {
            file_path.to_path_buf()
        };
        let stages = load_git_stages(&repository, &relative)?;
        let worktree_path = workdir.join(&relative);
        let result_text = match std::fs::read(&worktree_path) {
            Ok(bytes) => String::from_utf8_lossy(&bytes).into_owned(),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => stages
                .ours
                .as_ref()
                .or(stages.theirs.as_ref())
                .or(stages.base.as_ref())
                .map(MergeSide::text)
                .unwrap_or_default(),
            Err(error) => return Err(MergeError::Io(error)),
        };
        Ok(Self::from_result(stages, &result_text))
    }

    /// Loads stage 1/2/3 entries for `relative_path` from an open repository.
    pub fn from_repository(
        repository: &Repository,
        relative_path: &Path,
        result_text: &str,
    ) -> Result<Self, git2::Error> {
        let stages = load_git_stages(repository, relative_path)?;
        Ok(Self::from_result(stages, result_text))
    }

    /// Current result text assembled with the preserved line ending.
    pub fn result_text(&self) -> String {
        join_lines(&self.result_lines, self.result_line_ending)
    }

    /// Number of still-unresolved conflict hunks.
    pub fn unresolved_count(&self) -> usize {
        self.conflicts.iter().filter(|hunk| !hunk.is_resolved()).count()
    }

    /// Whether all conflict hunks have a resolution.
    pub fn all_resolved(&self) -> bool {
        self.conflicts.iter().all(ConflictHunk::is_resolved)
    }

    /// Stray conflict marker lines remaining in the result.
    pub fn stray_markers(&self) -> Vec<StrayConflictMarker> {
        scan_conflict_markers(&self.result_lines)
    }

    /// Whether unresolved hunks or stray markers block saving.
    pub fn has_pending_conflicts(&self) -> bool {
        !self.all_resolved() || !self.stray_markers().is_empty()
    }

    /// Index of the conflict hunk containing `line`, if any. An empty hunk
    /// (e.g. resolved to an empty side) still owns its anchor line so the
    /// cursor can resolve it again.
    pub fn conflict_at_line(&self, line: usize) -> Option<usize> {
        self.conflicts.iter().position(|hunk| {
            if hunk.result_range.is_empty() {
                hunk.result_range.start == line
            } else {
                line >= hunk.result_range.start && line < hunk.result_range.end
            }
        })
    }

    /// Applies a resolution pick to hunk `index`, mutating `result_lines` and
    /// shifting later hunk anchors. Returns the line edit for the live buffer.
    pub fn resolve(&mut self, index: usize, resolution: ConflictResolution) -> Option<ResultEdit> {
        let hunk = self.conflicts.get(index)?.clone();
        if resolution == ConflictResolution::Custom {
            if let Some(target) = self.conflicts.get_mut(index) {
                target.resolution = ConflictResolution::Custom;
            }
            let range = hunk.result_range.clone();
            let lines =
                self.result_lines.get(range.clone()).map(<[String]>::to_vec).unwrap_or_default();
            return Some(ResultEdit { range, lines });
        }
        let replacement = hunk.replacement_lines(resolution);
        let range = hunk.result_range.clone();
        let old_len = range.end.saturating_sub(range.start);
        let delta = replacement.len() as isize - old_len as isize;
        self.result_lines.splice(range.start..range.end, replacement.iter().cloned());
        let new_end = range.start + replacement.len();
        for (hunk_index, conflict) in self.conflicts.iter_mut().enumerate() {
            if hunk_index == index {
                conflict.result_range = range.start..new_end;
                conflict.resolution = resolution;
            } else if conflict.result_range.start >= range.end {
                conflict.result_range.start = shift_pos(conflict.result_range.start, delta);
                conflict.result_range.end = shift_pos(conflict.result_range.end, delta);
            }
        }
        Some(ResultEdit { range, lines: replacement })
    }

    /// Replaces a line range in the result and tracks all hunk anchors.
    pub fn apply_result_edit(&mut self, start: usize, end: usize, replacement: &[String]) -> bool {
        if start > end || end > self.result_lines.len() {
            return false;
        }
        let mut new_lines = self.result_lines.clone();
        new_lines.splice(start..end, replacement.iter().cloned());
        self.sync_result_lines(&new_lines)
    }

    /// Synchronizes `result_lines` with an externally edited snapshot and
    /// shifts conflict anchors through the line delta. Any edit touching a
    /// hunk marks that hunk `Custom`.
    pub fn sync_result_lines(&mut self, new_lines: &[String]) -> bool {
        if self.result_lines == new_lines {
            return false;
        }
        let old_lines = self.result_lines.clone();
        let ops = capture_diff_slices(Algorithm::Myers, &old_lines, new_lines);
        let old_len = old_lines.len();
        let new_len = new_lines.len();
        for hunk in &mut self.conflicts {
            let old_range = hunk.result_range.clone();
            let start = map_position(&ops, old_range.start, Bias::Start, old_len, new_len);
            let end = map_position(&ops, old_range.end, Bias::End, old_len, new_len);
            let start = start.min(new_len);
            let end = end.max(start).min(new_len);
            let touched = ops.iter().any(|op| edit_touches_hunk(op, &old_range));
            let mut mapped_start = start;
            let mut mapped_end = end;
            if touched {
                let new_slice = new_lines.get(mapped_start..mapped_end).unwrap_or(&[]);
                if new_slice == hunk.original_lines.as_slice() {
                    hunk.resolution = ConflictResolution::Unresolved;
                } else if let Some(range) =
                    snap_original_range(new_lines, &hunk.original_lines, mapped_start..mapped_end)
                {
                    // Undo can restore a marker block where the resolved
                    // content shares a line with the original; snap back to
                    // the full original block instead of the ambiguous diff
                    // position.
                    mapped_start = range.start;
                    mapped_end = range.end;
                    hunk.resolution = ConflictResolution::Unresolved;
                } else {
                    hunk.resolution = infer_resolution(hunk, new_slice);
                }
            }
            hunk.result_range = mapped_start..mapped_end;
        }
        self.result_lines = new_lines.to_vec();
        true
    }
}

/// Loads Git index stage 1/2/3 blobs for `relative_path`.
pub fn load_git_stages(
    repository: &Repository,
    relative_path: &Path,
) -> Result<MergeStages, git2::Error> {
    let index = repository.index()?;
    let load = |stage: i32| -> Result<Option<MergeSide>, git2::Error> {
        let Some(entry) = index.get_path(relative_path, stage) else {
            return Ok(None);
        };
        let blob = repository.find_blob(entry.id)?;
        Ok(Some(MergeSide::from_bytes(blob.content())))
    };
    Ok(MergeStages { base: load(1)?, ours: load(2)?, theirs: load(3)? })
}

fn shift_pos(position: usize, delta: isize) -> usize {
    position.saturating_add_signed(delta)
}

#[derive(Clone, Copy)]
enum Bias {
    Start,
    End,
}

fn map_position(
    ops: &[DiffOp],
    position: usize,
    bias: Bias,
    old_len: usize,
    new_len: usize,
) -> usize {
    for op in ops {
        let old_range = op.old_range();
        let new_range = op.new_range();
        match op {
            DiffOp::Equal { .. } => {
                if position >= old_range.start && position < old_range.end {
                    return new_range.start + (position - old_range.start);
                }
            }
            DiffOp::Delete { .. } | DiffOp::Replace { .. } => {
                if position >= old_range.start && position < old_range.end {
                    return match bias {
                        Bias::Start => new_range.start,
                        Bias::End => new_range.end,
                    };
                }
            }
            DiffOp::Insert { .. } => {
                if old_range.start == old_range.end && position == old_range.start {
                    return match bias {
                        Bias::Start => new_range.end,
                        Bias::End => new_range.start,
                    };
                }
            }
        }
    }
    if position == old_len {
        return new_len;
    }
    let delta = new_len as isize - old_len as isize;
    (position as isize + delta).max(0) as usize
}

fn edit_touches_hunk(op: &DiffOp, hunk: &Range<usize>) -> bool {
    match op {
        DiffOp::Equal { .. } => false,
        DiffOp::Delete { .. } | DiffOp::Replace { .. } => {
            let old_range = op.old_range();
            old_range.start < hunk.end && old_range.end > hunk.start
        }
        DiffOp::Insert { .. } => {
            let position = op.old_range().start;
            (position >= hunk.start && position < hunk.end)
                || (hunk.is_empty() && position == hunk.start)
        }
    }
}

fn snap_original_range(
    new_lines: &[String],
    original: &[String],
    mapped: Range<usize>,
) -> Option<Range<usize>> {
    if original.is_empty() {
        return None;
    }
    let max_start = new_lines.len().checked_sub(original.len())?;
    let window = original.len().saturating_add(1);
    let low = mapped.start.saturating_sub(window);
    let high = mapped.start.saturating_add(window).min(max_start);
    let mut best: Option<(usize, Range<usize>)> = None;
    for start in low..=high {
        if new_lines.get(start..start + original.len()) == Some(original) {
            let distance = start.abs_diff(mapped.start);
            if best.as_ref().is_none_or(|(best_distance, _)| distance < *best_distance) {
                best = Some((distance, start..start + original.len()));
            }
        }
    }
    best.map(|(_, range)| range)
}

fn infer_resolution(hunk: &ConflictHunk, new_slice: &[String]) -> ConflictResolution {
    if new_slice == hunk.original_lines.as_slice() {
        return ConflictResolution::Unresolved;
    }
    for resolution in [
        ConflictResolution::Ours,
        ConflictResolution::Theirs,
        ConflictResolution::BothOursFirst,
        ConflictResolution::BothTheirsFirst,
        ConflictResolution::Base,
    ] {
        if hunk.replacement_lines(resolution).as_slice() == new_slice {
            return resolution;
        }
    }
    ConflictResolution::Custom
}
