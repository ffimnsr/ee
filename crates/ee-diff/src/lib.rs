//! Pure diff, three-way merge, and Git repository engine for `ee` frontends.
//!
//! This crate owns line alignment, bounded intra-line spans, conflict-marker
//! parsing, merge anchor tracking, `git2` repository reads, and in-memory
//! index-blob staging. It has no terminal/UI dependencies so `ee-cli` and
//! `ee-web-frontend` can share it.

mod aligned;
mod conflict;
mod merge;
mod repo;
mod stage;
mod status;
mod text;
mod worktree;

pub use aligned::{
    AlignedDiff, AlignedHunk, AlignedRow, DiffAlgorithm, DiffOptions, HunkKind, InlineDiff,
    InlineSpan, InlineSpanKind, MAX_INLINE_DIFF_BYTES, WhitespaceMode, inline_diff,
};
pub use conflict::{
    ConflictMarkerKind, ConflictParseError, ParsedConflictBlock, StrayConflictMarker,
    has_stray_conflict_markers, parse_conflict_markers, scan_conflict_markers,
};
pub use merge::{
    ConflictHunk, ConflictResolution, MergeError, MergeSession, MergeSide, MergeStages, ResultEdit,
    load_git_stages,
};
pub use repo::{
    BlobSource, DEFAULT_GIT_DIFF_BYTE_LIMIT, DEFAULT_GIT_LOG_LIMIT, DEFAULT_GIT_STATUS_FILE_LIMIT,
    GitDiff, GitLogEntry, GitLogReport, GitReadLimits, GitRepository, GitStatusReport,
    MAX_GIT_LOG_LIMIT, changed_files,
};
pub use stage::{
    PatchDirection, StageError, left_span_for_right_span, patch_lines, right_span_for_rows,
    write_index_lines,
};
pub use status::{GitChangeKind, GitStatusEntry, GitStatusSummary};
pub use text::{LineEnding, detect_line_ending, join_lines, split_text_lines};
pub use worktree::{
    DiffLine, DiffLineKind, GitBlameInfo, GitBufferCache, GitBufferStatus, GitHunk, GitSign,
    blame_line, buffer_fingerprint, format_blame, inspect_buffer, render_diff,
};

#[cfg(test)]
mod aligned_tests;
#[cfg(test)]
mod merge_tests;
#[cfg(test)]
mod stage_tests;
#[cfg(test)]
mod worktree_tests;
