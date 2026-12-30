//! Two-way aligned diff engine with virtual filler rows, context folds, and
//! bounded intra-line word/char spans.

use similar::{Algorithm, DiffOp, capture_diff_slices, capture_diff_slices_by_key};

use crate::text::split_text_lines;

/// Maximum line length (bytes) eligible for intra-line word/char diffing.
pub const MAX_INLINE_DIFF_BYTES: usize = 2048;

/// Line alignment algorithm selection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DiffAlgorithm {
    #[default]
    Histogram,
    Patience,
    Myers,
}

impl DiffAlgorithm {
    fn similar(self) -> Algorithm {
        match self {
            DiffAlgorithm::Histogram => Algorithm::Histogram,
            DiffAlgorithm::Patience => Algorithm::Patience,
            DiffAlgorithm::Myers => Algorithm::Myers,
        }
    }
}

/// Whitespace comparison mode for line matching.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum WhitespaceMode {
    #[default]
    Exact,
    /// Collapse whitespace runs to one space and ignore trailing whitespace.
    IgnoreChanges,
    /// Ignore all whitespace characters.
    IgnoreAll,
}

/// Options controlling line alignment and folding.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DiffOptions {
    pub algorithm: DiffAlgorithm,
    pub whitespace: WhitespaceMode,
    pub context_lines: usize,
    pub inline_diff: bool,
}

impl Default for DiffOptions {
    fn default() -> Self {
        Self {
            algorithm: DiffAlgorithm::default(),
            whitespace: WhitespaceMode::default(),
            context_lines: 3,
            inline_diff: true,
        }
    }
}

/// One virtual row in the aligned diff.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AlignedRow {
    /// Both sides have a line. `modified` is true for a replace pair.
    Pair { left_line: usize, right_line: usize, modified: bool },
    /// Line only on the left; right side renders a filler anchored at `right_line`.
    LeftOnly { left_line: usize, right_line: usize },
    /// Line only on the right; left side renders a filler anchored at `left_line`.
    RightOnly { left_line: usize, right_line: usize },
    /// Collapsed unchanged equal range. Hidden ranges are `[start, end)`.
    ContextFold {
        left_start: usize,
        left_end: usize,
        right_start: usize,
        right_end: usize,
        hidden_lines: usize,
    },
}

impl AlignedRow {
    /// Whether this row represents a change rather than unchanged context/fold.
    pub fn is_changed(self) -> bool {
        match self {
            AlignedRow::Pair { modified, .. } => modified,
            AlignedRow::LeftOnly { .. } | AlignedRow::RightOnly { .. } => true,
            AlignedRow::ContextFold { .. } => false,
        }
    }

    /// Whether this row is an unchanged equal pair.
    pub fn is_equal_context(self) -> bool {
        matches!(self, AlignedRow::Pair { modified: false, .. })
    }
}

/// Kind of change represented by an `AlignedHunk`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HunkKind {
    Added,
    Deleted,
    Modified,
}

/// One contiguous changed region in the aligned row stream.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AlignedHunk {
    pub kind: HunkKind,
    pub old_start: usize,
    pub old_len: usize,
    pub new_start: usize,
    pub new_len: usize,
    /// Inclusive start row in the current aligned rows.
    pub row_start: usize,
    /// Exclusive end row in the current aligned rows.
    pub row_end: usize,
}

impl AlignedHunk {
    /// Whether `row` is within `[row_start, row_end)`.
    pub fn contains_row(&self, row: usize) -> bool {
        row >= self.row_start && row < self.row_end
    }
}

/// Kind of an inline span.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InlineSpanKind {
    Equal,
    Removed,
    Added,
}

/// A byte range within one side of a modified line pair.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InlineSpan {
    pub start: usize,
    pub end: usize,
    pub kind: InlineSpanKind,
}

/// Inline spans for both sides of a modified line pair. Spans partition each
/// line in order, and byte offsets are valid UTF-8 boundaries.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct InlineDiff {
    pub left: Vec<InlineSpan>,
    pub right: Vec<InlineSpan>,
}

/// Computes bounded intra-line word/char spans for a line pair.
///
/// Returns `None` when either line exceeds [`MAX_INLINE_DIFF_BYTES`].
pub fn inline_diff(left: &str, right: &str) -> Option<InlineDiff> {
    if left.len() > MAX_INLINE_DIFF_BYTES || right.len() > MAX_INLINE_DIFF_BYTES {
        return None;
    }
    let left_tokens = tokenize_words(left);
    let right_tokens = tokenize_words(right);
    let left_keys: Vec<&str> = left_tokens.iter().map(|token| token.text).collect();
    let right_keys: Vec<&str> = right_tokens.iter().map(|token| token.text).collect();
    let ops = capture_diff_slices(Algorithm::Myers, &left_keys, &right_keys);

    let mut diff = InlineDiff::default();
    for op in ops {
        match op {
            DiffOp::Equal { old_index, new_index, len } => {
                for offset in 0..len {
                    let left_token = left_tokens[old_index + offset];
                    let right_token = right_tokens[new_index + offset];
                    push_span(
                        &mut diff.left,
                        left_token.start,
                        left_token.end,
                        InlineSpanKind::Equal,
                    );
                    push_span(
                        &mut diff.right,
                        right_token.start,
                        right_token.end,
                        InlineSpanKind::Equal,
                    );
                }
            }
            DiffOp::Delete { old_index, old_len, .. } => {
                for token in &left_tokens[old_index..old_index + old_len] {
                    push_span(&mut diff.left, token.start, token.end, InlineSpanKind::Removed);
                }
            }
            DiffOp::Insert { new_index, new_len, .. } => {
                for token in &right_tokens[new_index..new_index + new_len] {
                    push_span(&mut diff.right, token.start, token.end, InlineSpanKind::Added);
                }
            }
            DiffOp::Replace { old_index, old_len, new_index, new_len } => {
                let left_start = left_tokens.get(old_index).map_or(left.len(), |token| token.start);
                let left_end = old_len
                    .checked_sub(1)
                    .and_then(|last| left_tokens.get(old_index + last))
                    .map_or(left_start, |token| token.end);
                let right_start =
                    right_tokens.get(new_index).map_or(right.len(), |token| token.start);
                let right_end = new_len
                    .checked_sub(1)
                    .and_then(|last| right_tokens.get(new_index + last))
                    .map_or(right_start, |token| token.end);
                refine_chars(left, left_start, left_end, right, right_start, right_end, &mut diff);
            }
        }
    }

    Some(diff)
}

/// A word-like token slice with absolute byte bounds in its source line.
#[derive(Clone, Copy)]
struct WordToken<'a> {
    start: usize,
    end: usize,
    text: &'a str,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TokenKind {
    Whitespace,
    Word,
    Other,
}

fn token_kind(ch: char) -> TokenKind {
    if ch.is_whitespace() {
        TokenKind::Whitespace
    } else if ch.is_alphanumeric() || ch == '_' {
        TokenKind::Word
    } else {
        TokenKind::Other
    }
}

fn tokenize_words(line: &str) -> Vec<WordToken<'_>> {
    let mut tokens = Vec::new();
    let mut iter = line.char_indices().peekable();
    while let Some((start, ch)) = iter.next() {
        let kind = token_kind(ch);
        let mut end = start + ch.len_utf8();
        if kind != TokenKind::Other {
            while let Some(&(next_start, next_ch)) = iter.peek() {
                if token_kind(next_ch) != kind {
                    break;
                }
                end = next_start + next_ch.len_utf8();
                iter.next();
            }
        }
        tokens.push(WordToken { start, end, text: &line[start..end] });
    }
    tokens
}

fn refine_chars(
    left: &str,
    left_start: usize,
    left_end: usize,
    right: &str,
    right_start: usize,
    right_end: usize,
    diff: &mut InlineDiff,
) {
    let left_segment = &left[left_start..left_end];
    let right_segment = &right[right_start..right_end];
    let left_chars = tokenize_chars(left_segment, left_start);
    let right_chars = tokenize_chars(right_segment, right_start);
    let left_keys: Vec<&str> =
        left_chars.iter().map(|token| &left[token.start..token.end]).collect();
    let right_keys: Vec<&str> =
        right_chars.iter().map(|token| &right[token.start..token.end]).collect();
    for op in capture_diff_slices(Algorithm::Myers, &left_keys, &right_keys) {
        match op {
            DiffOp::Equal { old_index, new_index, len } => {
                for offset in 0..len {
                    let left_token = left_chars[old_index + offset];
                    let right_token = right_chars[new_index + offset];
                    push_span(
                        &mut diff.left,
                        left_token.start,
                        left_token.end,
                        InlineSpanKind::Equal,
                    );
                    push_span(
                        &mut diff.right,
                        right_token.start,
                        right_token.end,
                        InlineSpanKind::Equal,
                    );
                }
            }
            DiffOp::Delete { old_index, old_len, .. } => {
                for token in &left_chars[old_index..old_index + old_len] {
                    push_span(&mut diff.left, token.start, token.end, InlineSpanKind::Removed);
                }
            }
            DiffOp::Insert { new_index, new_len, .. } => {
                for token in &right_chars[new_index..new_index + new_len] {
                    push_span(&mut diff.right, token.start, token.end, InlineSpanKind::Added);
                }
            }
            DiffOp::Replace { old_index, old_len, new_index, new_len } => {
                for token in &left_chars[old_index..old_index + old_len] {
                    push_span(&mut diff.left, token.start, token.end, InlineSpanKind::Removed);
                }
                for token in &right_chars[new_index..new_index + new_len] {
                    push_span(&mut diff.right, token.start, token.end, InlineSpanKind::Added);
                }
            }
        }
    }
}

fn tokenize_chars(segment: &str, base: usize) -> Vec<WordToken<'_>> {
    segment
        .char_indices()
        .map(|(start, ch)| {
            let end = start + ch.len_utf8();
            WordToken { start: base + start, end: base + end, text: &segment[start..end] }
        })
        .collect()
}

fn push_span(spans: &mut Vec<InlineSpan>, start: usize, end: usize, kind: InlineSpanKind) {
    if start >= end {
        return;
    }
    if let Some(last) = spans.last_mut()
        && last.kind == kind
        && last.end == start
    {
        last.end = end;
        return;
    }
    spans.push(InlineSpan { start, end, kind });
}

/// Complete aligned two-way diff with rows, hunks, and fold management.
#[derive(Debug, Clone)]
pub struct AlignedDiff {
    left_lines: Vec<String>,
    right_lines: Vec<String>,
    options: DiffOptions,
    full_rows: Vec<AlignedRow>,
    rows: Vec<AlignedRow>,
    hunks: Vec<AlignedHunk>,
}

impl AlignedDiff {
    /// Builds an aligned diff from logical left/right lines.
    pub fn new(left_lines: &[String], right_lines: &[String], options: DiffOptions) -> Self {
        let left_lines = left_lines.to_vec();
        let right_lines = right_lines.to_vec();
        let full_rows =
            build_full_rows(&left_lines, &right_lines, options.algorithm, options.whitespace);
        let rows = fold_context(&full_rows, options.context_lines);
        let mut diff =
            Self { left_lines, right_lines, options, full_rows, rows, hunks: Vec::new() };
        diff.rebuild_hunks();
        diff
    }

    /// Builds an aligned diff from raw text, normalizing CRLF/LF and trailing
    /// newline shapes through the shared splitter.
    pub fn from_text(left: &str, right: &str, options: DiffOptions) -> Self {
        let left_lines = split_text_lines(left);
        let right_lines = split_text_lines(right);
        Self::new(&left_lines, &right_lines, options)
    }

    /// Left-side logical lines.
    pub fn left_lines(&self) -> &[String] {
        &self.left_lines
    }

    /// Right-side logical lines.
    pub fn right_lines(&self) -> &[String] {
        &self.right_lines
    }

    /// Current aligned rows (including any active context folds).
    pub fn rows(&self) -> &[AlignedRow] {
        &self.rows
    }

    /// Current hunks (row ranges reflect active folds/expansions).
    pub fn hunks(&self) -> &[AlignedHunk] {
        &self.hunks
    }

    /// Options used to build this alignment.
    pub fn options(&self) -> DiffOptions {
        self.options
    }

    /// All rows without context folding.
    pub fn full_rows(&self) -> &[AlignedRow] {
        &self.full_rows
    }

    /// Expands the context fold at `row_index`, returning `true` when it changed.
    pub fn expand_fold(&mut self, row_index: usize) -> bool {
        let Some(AlignedRow::ContextFold {
            left_start,
            left_end,
            right_start,
            right_end,
            hidden_lines,
        }) = self.rows.get(row_index).copied()
        else {
            return false;
        };
        let mut replacement = Vec::with_capacity(hidden_lines);
        for offset in 0..hidden_lines {
            replacement.push(AlignedRow::Pair {
                left_line: left_start + offset,
                right_line: right_start + offset,
                modified: false,
            });
        }
        if left_end.saturating_sub(left_start) != hidden_lines
            || right_end.saturating_sub(right_start) != hidden_lines
        {
            return false;
        }
        self.rows.splice(row_index..row_index + 1, replacement);
        self.rebuild_hunks();
        true
    }

    /// Expands every context fold.
    pub fn expand_all_folds(&mut self) -> bool {
        if self.rows == self.full_rows {
            return false;
        }
        self.rows = self.full_rows.clone();
        self.rebuild_hunks();
        true
    }

    /// Collapses all foldable equal runs again using the configured context size.
    pub fn collapse_all_folds(&mut self) -> bool {
        let collapsed = fold_context(&self.full_rows, self.options.context_lines);
        if self.rows == collapsed {
            return false;
        }
        self.rows = collapsed;
        self.rebuild_hunks();
        true
    }

    /// Toggles the fold at `row_index`: expands a fold row, or folds the
    /// expanded equal-context run containing an equal pair row.
    pub fn toggle_fold(&mut self, row_index: usize) -> bool {
        if matches!(self.rows.get(row_index), Some(AlignedRow::ContextFold { .. })) {
            return self.expand_fold(row_index);
        }
        let Some(AlignedRow::Pair { modified: false, .. }) = self.rows.get(row_index).copied()
        else {
            return false;
        };
        let mut start = row_index;
        while start > 0 && self.rows[start - 1].is_equal_context() {
            start -= 1;
        }
        let mut end = row_index + 1;
        while end < self.rows.len() && self.rows[end].is_equal_context() {
            end += 1;
        }
        let before_change = self.rows[..start].iter().any(|row| row.is_changed());
        let after_change = self.rows[end..].iter().any(|row| row.is_changed());
        let folded = fold_one_run(
            &self.rows[start..end],
            self.options.context_lines,
            before_change,
            after_change,
        );
        if folded == self.rows[start..end] {
            return false;
        }
        self.rows.splice(start..end, folded);
        self.rebuild_hunks();
        true
    }

    /// Computes inline spans for one modified `Pair` row.
    pub fn inline_diff_row(&self, row_index: usize) -> Option<InlineDiff> {
        if !self.options.inline_diff {
            return None;
        }
        let AlignedRow::Pair { left_line, right_line, modified: true } =
            *self.rows.get(row_index)?
        else {
            return None;
        };
        let left = self.left_lines.get(left_line)?;
        let right = self.right_lines.get(right_line)?;
        inline_diff(left, right)
    }

    /// Next hunk start row strictly after `cursor_row`, wrapping to the first.
    pub fn next_hunk_row(&self, cursor_row: usize) -> Option<usize> {
        self.hunks
            .iter()
            .find(|hunk| hunk.row_start > cursor_row)
            .map(|hunk| hunk.row_start)
            .or_else(|| self.hunks.first().map(|hunk| hunk.row_start))
    }

    /// Previous hunk start row strictly before `cursor_row`, wrapping to the last.
    pub fn prev_hunk_row(&self, cursor_row: usize) -> Option<usize> {
        self.hunks
            .iter()
            .rev()
            .find(|hunk| hunk.row_start < cursor_row)
            .map(|hunk| hunk.row_start)
            .or_else(|| self.hunks.last().map(|hunk| hunk.row_start))
    }

    /// Finds a row index for a right-side logical line, preferring the first match.
    pub fn row_for_right_line(&self, line: usize) -> Option<usize> {
        self.rows.iter().position(|row| match row {
            AlignedRow::Pair { right_line, .. } => *right_line == line,
            AlignedRow::RightOnly { right_line, .. } => *right_line == line,
            _ => false,
        })
    }

    fn rebuild_hunks(&mut self) {
        let mut hunks = Vec::new();
        let mut index = 0usize;
        while index < self.rows.len() {
            if !self.rows[index].is_changed() {
                index += 1;
                continue;
            }
            let row_start = index;
            let mut old_start = None;
            let mut old_len = 0usize;
            let mut new_start = None;
            let mut new_len = 0usize;
            while index < self.rows.len() && self.rows[index].is_changed() {
                match self.rows[index] {
                    AlignedRow::Pair { left_line, right_line, .. } => {
                        old_start.get_or_insert(left_line);
                        new_start.get_or_insert(right_line);
                        old_len += 1;
                        new_len += 1;
                    }
                    AlignedRow::LeftOnly { left_line, right_line } => {
                        old_start.get_or_insert(left_line);
                        new_start.get_or_insert(right_line);
                        old_len += 1;
                    }
                    AlignedRow::RightOnly { left_line, right_line } => {
                        old_start.get_or_insert(left_line);
                        new_start.get_or_insert(right_line);
                        new_len += 1;
                    }
                    AlignedRow::ContextFold { .. } => break,
                }
                index += 1;
            }
            let row_end = index;
            let kind = match (old_len, new_len) {
                (0, _) => HunkKind::Added,
                (_, 0) => HunkKind::Deleted,
                _ => HunkKind::Modified,
            };
            hunks.push(AlignedHunk {
                kind,
                old_start: old_start.unwrap_or(0),
                old_len,
                new_start: new_start.unwrap_or(0),
                new_len,
                row_start,
                row_end,
            });
        }
        self.hunks = hunks;
    }
}

fn build_full_rows(
    left: &[String],
    right: &[String],
    algorithm: DiffAlgorithm,
    whitespace: WhitespaceMode,
) -> Vec<AlignedRow> {
    let ops = capture_diff_slices_by_key(algorithm.similar(), left, right, |line| {
        whitespace_key(line, whitespace)
    });
    let mut rows = Vec::new();
    for op in ops {
        match op {
            DiffOp::Equal { old_index, new_index, len } => {
                for offset in 0..len {
                    rows.push(AlignedRow::Pair {
                        left_line: old_index + offset,
                        right_line: new_index + offset,
                        modified: false,
                    });
                }
            }
            DiffOp::Delete { old_index, old_len, new_index, .. } => {
                for offset in 0..old_len {
                    rows.push(AlignedRow::LeftOnly {
                        left_line: old_index + offset,
                        right_line: new_index,
                    });
                }
            }
            DiffOp::Insert { old_index, new_index, new_len, .. } => {
                for offset in 0..new_len {
                    rows.push(AlignedRow::RightOnly {
                        left_line: old_index,
                        right_line: new_index + offset,
                    });
                }
            }
            DiffOp::Replace { old_index, old_len, new_index, new_len } => {
                let paired = old_len.min(new_len);
                for offset in 0..paired {
                    rows.push(AlignedRow::Pair {
                        left_line: old_index + offset,
                        right_line: new_index + offset,
                        modified: true,
                    });
                }
                for offset in paired..old_len {
                    rows.push(AlignedRow::LeftOnly {
                        left_line: old_index + offset,
                        right_line: new_index + new_len,
                    });
                }
                for offset in paired..new_len {
                    rows.push(AlignedRow::RightOnly {
                        left_line: old_index + old_len,
                        right_line: new_index + offset,
                    });
                }
            }
        }
    }
    rows
}

fn whitespace_key(line: &str, mode: WhitespaceMode) -> String {
    match mode {
        WhitespaceMode::Exact => line.to_owned(),
        WhitespaceMode::IgnoreChanges => {
            let mut out = String::with_capacity(line.len());
            let mut in_whitespace = false;
            for ch in line.chars() {
                if is_git_whitespace(ch) {
                    if !in_whitespace {
                        out.push(' ');
                        in_whitespace = true;
                    }
                } else {
                    in_whitespace = false;
                    out.push(ch);
                }
            }
            while out.ends_with(' ') {
                out.pop();
            }
            out
        }
        WhitespaceMode::IgnoreAll => line.chars().filter(|ch| !is_git_whitespace(*ch)).collect(),
    }
}

fn is_git_whitespace(ch: char) -> bool {
    matches!(ch, ' ' | '\t' | '\r' | '\n')
}

fn fold_context(full_rows: &[AlignedRow], context_lines: usize) -> Vec<AlignedRow> {
    let mut out = Vec::new();
    let mut index = 0usize;
    while index < full_rows.len() {
        if !full_rows[index].is_equal_context() {
            out.push(full_rows[index]);
            index += 1;
            continue;
        }
        let start = index;
        while index < full_rows.len() && full_rows[index].is_equal_context() {
            index += 1;
        }
        let before_change = full_rows[..start].iter().any(|row| row.is_changed());
        let after_change = full_rows[index..].iter().any(|row| row.is_changed());
        out.extend(fold_one_run(
            &full_rows[start..index],
            context_lines,
            before_change,
            after_change,
        ));
    }
    out
}

fn fold_one_run(
    run: &[AlignedRow],
    context_lines: usize,
    before_change: bool,
    after_change: bool,
) -> Vec<AlignedRow> {
    let run_len = run.len();
    if run_len == 0 {
        return Vec::new();
    }
    if !before_change && after_change {
        let keep = context_lines.min(run_len);
        let fold_len = run_len - keep;
        let mut out = Vec::new();
        if fold_len > 0 {
            push_fold_row(&mut out, &run[..fold_len]);
        }
        out.extend_from_slice(&run[fold_len..]);
        return out;
    }
    if before_change && !after_change {
        let keep = context_lines.min(run_len);
        let mut out = Vec::new();
        out.extend_from_slice(&run[..keep]);
        if run_len > keep {
            push_fold_row(&mut out, &run[keep..]);
        }
        return out;
    }
    let max_open = context_lines.saturating_mul(2);
    if run_len > max_open {
        let keep = context_lines.min(run_len);
        let mut out = Vec::new();
        out.extend_from_slice(&run[..keep]);
        if run_len > keep * 2 {
            push_fold_row(&mut out, &run[keep..run_len - keep]);
        }
        if keep > 0 {
            out.extend_from_slice(&run[run_len - keep..]);
        }
        return out;
    }
    run.to_vec()
}

fn push_fold_row(out: &mut Vec<AlignedRow>, hidden: &[AlignedRow]) {
    let Some(first) = hidden.first().copied() else { return };
    let Some(last) = hidden.last().copied() else { return };
    let (
        AlignedRow::Pair { left_line: left_start, right_line: right_start, .. },
        AlignedRow::Pair { left_line: left_last, right_line: right_last, .. },
    ) = (first, last)
    else {
        return;
    };
    out.push(AlignedRow::ContextFold {
        left_start,
        left_end: left_last + 1,
        right_start,
        right_end: right_last + 1,
        hidden_lines: hidden.len(),
    });
}
