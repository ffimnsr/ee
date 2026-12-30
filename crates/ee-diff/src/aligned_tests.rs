use crate::aligned::{
    AlignedDiff, AlignedRow, DiffAlgorithm, DiffOptions, HunkKind, InlineSpanKind,
    MAX_INLINE_DIFF_BYTES, WhitespaceMode, inline_diff,
};
use crate::text::{LineEnding, detect_line_ending, join_lines, split_text_lines};

fn lines(values: &[&str]) -> Vec<String> {
    values.iter().map(|value| (*value).to_owned()).collect()
}

fn covered_text(line: &str, spans: &[crate::aligned::InlineSpan]) -> String {
    spans.iter().map(|span| &line[span.start..span.end]).collect()
}

#[test]
fn aligned_rows_emit_virtual_fillers_and_hunks() {
    let left = lines(&["a", "b", "c", "d"]);
    let right = lines(&["a", "B", "c", "d", "e"]);
    let diff = AlignedDiff::new(&left, &right, DiffOptions::default());

    assert_eq!(
        diff.rows(),
        &[
            AlignedRow::Pair { left_line: 0, right_line: 0, modified: false },
            AlignedRow::Pair { left_line: 1, right_line: 1, modified: true },
            AlignedRow::Pair { left_line: 2, right_line: 2, modified: false },
            AlignedRow::Pair { left_line: 3, right_line: 3, modified: false },
            AlignedRow::RightOnly { left_line: 4, right_line: 4 },
        ]
    );
    assert_eq!(diff.hunks().len(), 2);
    let hunk = &diff.hunks()[0];
    assert_eq!(hunk.kind, HunkKind::Modified);
    assert_eq!((hunk.old_start, hunk.old_len), (1, 1));
    assert_eq!((hunk.new_start, hunk.new_len), (1, 1));
    assert_eq!((hunk.row_start, hunk.row_end), (1, 2));
    assert!(hunk.contains_row(1));
    assert!(!hunk.contains_row(2));
    let added = &diff.hunks()[1];
    assert_eq!(added.kind, HunkKind::Added);
    assert_eq!((added.old_start, added.old_len), (4, 0));
    assert_eq!((added.new_start, added.new_len), (4, 1));
    assert_eq!((added.row_start, added.row_end), (4, 5));

    let deleted = AlignedDiff::new(&left, &lines(&["a", "c", "d"]), DiffOptions::default());
    assert_eq!(deleted.rows()[1], AlignedRow::LeftOnly { left_line: 1, right_line: 1 });
    assert_eq!(deleted.hunks()[0].kind, HunkKind::Deleted);
    assert_eq!(deleted.hunks()[0].old_len, 1);
    assert_eq!(deleted.hunks()[0].new_len, 0);
}

#[test]
fn context_folds_expand_collapse_and_toggle() {
    let left: Vec<String> = (0..20).map(|index| format!("line {index}")).collect();
    let mut right = left.clone();
    right[10] = String::from("changed 10");
    let options = DiffOptions { context_lines: 2, ..DiffOptions::default() };
    let mut diff = AlignedDiff::new(&left, &right, options);

    assert_eq!(
        diff.rows()[0],
        AlignedRow::ContextFold {
            left_start: 0,
            left_end: 8,
            right_start: 0,
            right_end: 8,
            hidden_lines: 8,
        }
    );
    assert_eq!(
        diff.rows().last().copied(),
        Some(AlignedRow::ContextFold {
            left_start: 13,
            left_end: 20,
            right_start: 13,
            right_end: 20,
            hidden_lines: 7,
        })
    );
    assert_eq!(diff.rows().len(), 7);

    assert!(diff.expand_fold(0));
    assert_eq!(diff.rows().len(), 14);
    assert_eq!(diff.rows()[0], AlignedRow::Pair { left_line: 0, right_line: 0, modified: false });
    assert!(diff.expand_fold(13), "trailing fold index shifted after first expansion");

    assert!(diff.collapse_all_folds());
    assert_eq!(diff.rows().len(), 7);

    assert!(diff.toggle_fold(0));
    assert_eq!(diff.rows()[0], AlignedRow::Pair { left_line: 0, right_line: 0, modified: false });
    assert!(diff.toggle_fold(0) || diff.toggle_fold(8));

    assert!(diff.expand_all_folds());
    assert_eq!(diff.rows().len(), 20);
    assert_eq!(diff.hunks()[0].row_start, 10);
    assert!(!diff.expand_all_folds());
}

#[test]
fn algorithms_and_whitespace_modes_change_matching() {
    let left = lines(&["a  b", "  indent"]);
    let right = lines(&["a\tb", "    indent"]);

    for algorithm in [DiffAlgorithm::Histogram, DiffAlgorithm::Patience, DiffAlgorithm::Myers] {
        let exact = AlignedDiff::new(
            &left,
            &right,
            DiffOptions { algorithm, whitespace: WhitespaceMode::Exact, ..DiffOptions::default() },
        );
        assert_eq!(exact.hunks().len(), 1);
        assert_eq!(exact.hunks()[0].new_len, 2);

        let ignored = AlignedDiff::new(
            &left,
            &right,
            DiffOptions {
                algorithm,
                whitespace: WhitespaceMode::IgnoreChanges,
                ..DiffOptions::default()
            },
        );
        assert!(ignored.hunks().is_empty(), "{algorithm:?} should ignore whitespace amount");

        let all = AlignedDiff::new(
            &left,
            &right,
            DiffOptions {
                algorithm,
                whitespace: WhitespaceMode::IgnoreAll,
                ..DiffOptions::default()
            },
        );
        assert!(all.hunks().is_empty(), "{algorithm:?} should ignore all whitespace");
    }

    let changed = AlignedDiff::from_text(
        "a b\n",
        "ab\n",
        DiffOptions { whitespace: WhitespaceMode::IgnoreChanges, ..DiffOptions::default() },
    );
    assert_eq!(changed.hunks().len(), 1);
    let ignored_all = AlignedDiff::from_text(
        "a b\n",
        "ab\n",
        DiffOptions { whitespace: WhitespaceMode::IgnoreAll, ..DiffOptions::default() },
    );
    assert!(ignored_all.hunks().is_empty());
}

#[test]
fn inline_word_and_char_spans_are_bounded_and_partition_lines() {
    let left = "let answer = 42;";
    let right = "let result = 43;";
    let diff = inline_diff(left, right).expect("short lines get inline spans");

    assert_eq!(covered_text(left, &diff.left), left);
    assert_eq!(covered_text(right, &diff.right), right);
    assert!(diff.left.iter().any(|span| span.kind == InlineSpanKind::Removed));
    assert!(diff.right.iter().any(|span| span.kind == InlineSpanKind::Added));
    assert!(diff.left.iter().any(|span| span.kind == InlineSpanKind::Equal));
    assert!(diff.right.iter().any(|span| span.kind == InlineSpanKind::Equal));
    assert!(diff.left.windows(2).all(|pair| pair[0].end == pair[1].start));
    assert!(diff.right.windows(2).all(|pair| pair[0].end == pair[1].start));

    let too_long = "x".repeat(MAX_INLINE_DIFF_BYTES + 1);
    assert!(inline_diff(&too_long, "y").is_none());
    let boundary = "x".repeat(MAX_INLINE_DIFF_BYTES);
    assert!(inline_diff(&boundary, "y").is_some());

    let aligned =
        AlignedDiff::from_text("let answer = 42;\n", "let result = 43;\n", DiffOptions::default());
    let row = aligned
        .rows()
        .iter()
        .position(|row| matches!(row, AlignedRow::Pair { modified: true, .. }))
        .expect("modified row");
    assert!(aligned.inline_diff_row(row).is_some());
    let disabled = AlignedDiff::from_text(
        "let answer = 42;\n",
        "let result = 43;\n",
        DiffOptions { inline_diff: false, ..DiffOptions::default() },
    );
    let disabled_row = disabled
        .rows()
        .iter()
        .position(|row| matches!(row, AlignedRow::Pair { modified: true, .. }))
        .expect("modified row");
    assert!(disabled.inline_diff_row(disabled_row).is_none());
}

#[test]
fn crlf_lf_and_empty_files_preserve_shape() {
    assert_eq!(split_text_lines("a\r\nb\r\n"), vec!["a", "b", ""]);
    assert_eq!(split_text_lines(""), Vec::<String>::new());
    assert_eq!(detect_line_ending("a\r\nb\r\n"), LineEnding::CrLf);
    assert_eq!(detect_line_ending("a\nb\n"), LineEnding::Lf);
    assert_eq!(detect_line_ending("a\rb"), LineEnding::Cr);
    let joined = join_lines(&lines(&["a", "b", ""]), LineEnding::CrLf);
    assert_eq!(joined, "a\r\nb\r\n");

    let crlf = AlignedDiff::from_text("a\r\nb\r\n", "a\nb\n", DiffOptions::default());
    assert!(crlf.hunks().is_empty());
    assert!(crlf.rows().iter().all(|row| row.is_equal_context()));

    let empty = AlignedDiff::from_text("", "", DiffOptions::default());
    assert!(empty.rows().is_empty());
    assert!(empty.hunks().is_empty());

    let added = AlignedDiff::from_text("", "a\n", DiffOptions::default());
    assert_eq!(
        added.rows(),
        &[
            AlignedRow::RightOnly { left_line: 0, right_line: 0 },
            AlignedRow::RightOnly { left_line: 0, right_line: 1 },
        ]
    );
    assert_eq!(added.hunks().len(), 1);
    assert_eq!(added.hunks()[0].kind, HunkKind::Added);
    assert_eq!(added.hunks()[0].old_len, 0);
    assert_eq!(added.hunks()[0].new_len, 2);
}

#[test]
fn hunk_navigation_and_right_line_lookup_track_rows() {
    let diff = AlignedDiff::from_text(
        "a\nb\nc\nd\ne\nf\n",
        "a\nB\nc\nd\nE\nf\n",
        DiffOptions { context_lines: 0, ..DiffOptions::default() },
    );
    assert_eq!(diff.hunks().len(), 2);
    let first = diff.hunks()[0].row_start;
    let second = diff.hunks()[1].row_start;
    assert_eq!(diff.next_hunk_row(first), Some(second));
    assert_eq!(diff.next_hunk_row(second), Some(first));
    assert_eq!(diff.prev_hunk_row(second), Some(first));
    assert_eq!(diff.prev_hunk_row(first), Some(second));
    assert_eq!(diff.row_for_right_line(1), Some(first));
    assert_eq!(diff.row_for_right_line(4), Some(second));
}
