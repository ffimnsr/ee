use std::collections::HashMap;
use std::path::{Path, PathBuf};

use crate::text::split_frontend_lines;
use crate::worktree::{
    DiffLine, DiffLineKind, GitBufferStatus, GitHunk, GitSign, render_diff,
    split_blob_lines_for_test,
};

#[test]
fn diff_hunks_detect_add_modify_delete() {
    let old_lines = vec![String::from("one"), String::from("two"), String::from("three")];
    let new_lines = vec![
        String::from("one"),
        String::from("deux"),
        String::from("three"),
        String::from("four"),
    ];

    let (hunks, signs) = crate::worktree::diff_hunks(&old_lines, &new_lines);

    assert_eq!(hunks.len(), 1);
    assert_eq!(hunks[0].sign, GitSign::Modified);
    assert_eq!(hunks[0].display_line, 1);
    assert_eq!(signs.get(&1), Some(&GitSign::Modified));
    assert_eq!(signs.get(&3), Some(&GitSign::Modified));
}

#[test]
fn render_diff_includes_unified_headers() {
    let status = GitBufferStatus {
        repo_root: PathBuf::from("/tmp/repo"),
        repo_name: String::from("repo"),
        repo_relative: String::from("src/main.rs"),
        branch: String::from("main"),
        tracked: true,
        dirty: true,
        hunks: vec![GitHunk {
            old_start: 1,
            old_count: 1,
            new_start: 1,
            new_count: 1,
            display_line: 1,
            sign: GitSign::Modified,
            lines: vec![
                DiffLine { kind: DiffLineKind::Removed, text: String::from("old") },
                DiffLine { kind: DiffLineKind::Added, text: String::from("new") },
            ],
        }],
        line_signs: HashMap::from([(1, GitSign::Modified)]),
    };

    let rendered = render_diff(&status, None);

    assert!(rendered.contains("diff --git a/src/main.rs b/src/main.rs"));
    assert!(rendered.contains("@@ -2 +2 @@"));
    assert!(rendered.contains("-old"));
    assert!(rendered.contains("+new"));
}

#[test]
fn split_blob_lines_matches_frontend_buffer_model() {
    // A file ending in `\n` produces a trailing empty line in the buffer
    // (like vim's extra line); `str::lines()` drops it, which made clean
    // files diff against their own HEAD blob.
    assert_eq!(split_frontend_lines("a\nb\n"), vec!["a", "b", ""]);
    assert_eq!(split_frontend_lines("a\nb"), vec!["a", "b"]);
    // CRLF is normalized the same way `normalize_line_text` strips `\r`.
    assert_eq!(split_frontend_lines("a\r\nb\r\n"), vec!["a", "b", ""]);
    assert_eq!(split_frontend_lines("a"), vec!["a"]);
    assert_eq!(split_blob_lines_for_test("a\n"), vec!["a", ""]);
}

#[test]
fn lexical_normalize_drops_dot_resolves_double_dot_and_clamps_at_root() {
    use crate::worktree::lexical_normalize_for_test as lexical_normalize;

    assert_eq!(lexical_normalize(Path::new("a/./b")), PathBuf::from("a/b"));
    assert_eq!(lexical_normalize(Path::new("/a/../b")), PathBuf::from("/b"));
    assert_eq!(lexical_normalize(Path::new("/a/b/../../..")), PathBuf::from("/"));
    assert_eq!(lexical_normalize(Path::new("nested/../ghost.txt")), PathBuf::from("ghost.txt"));
    assert_eq!(
        lexical_normalize(Path::new("../pending-relative.txt")),
        PathBuf::from("../pending-relative.txt")
    );
}
