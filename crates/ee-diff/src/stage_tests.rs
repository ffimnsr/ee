use std::fs;
use std::path::Path;

use git2::{Repository, Signature};

use crate::aligned::{AlignedDiff, AlignedRow, DiffOptions, WhitespaceMode};
use crate::repo::GitRepository;
use crate::stage::{PatchDirection, patch_lines, right_span_for_rows};
use crate::text::split_text_lines;

fn lines(text: &str) -> Vec<String> {
    split_text_lines(text).into_iter().collect()
}

fn index_text(repository: &GitRepository, path: &str) -> Option<String> {
    let repo = Repository::open(repository.root()).expect("open repo");
    let index = repo.index().expect("open index");
    let entry = index.get_path(Path::new(path), 0)?;
    let blob = repo.find_blob(entry.id).expect("find blob");
    Some(String::from_utf8_lossy(blob.content()).into_owned())
}

fn sign_commit(repository: &Repository, message: &str) {
    let mut index = repository.index().expect("index");
    index.write().expect("write index");
    let tree_id = index.write_tree().expect("write tree");
    let tree = repository.find_tree(tree_id).expect("find tree");
    let signature = Signature::now("Test", "test@example.invalid").expect("signature");
    let parent = repository
        .head()
        .ok()
        .and_then(|head| head.target())
        .and_then(|id| repository.find_commit(id).ok());
    let parents: Vec<&git2::Commit<'_>> = parent.iter().collect();
    repository
        .commit(Some("HEAD"), &signature, &signature, message, &tree, &parents)
        .expect("commit");
}

fn init_repo(initial_path: &str, initial_content: &str) -> (tempfile::TempDir, GitRepository) {
    let temp = tempfile::tempdir().expect("temp dir");
    let repo = Repository::init(temp.path()).expect("init");
    fs::write(temp.path().join(initial_path), initial_content).expect("write file");
    let mut index = repo.index().expect("index");
    index.add_path(Path::new(initial_path)).expect("stage initial");
    index.write().expect("write index");
    sign_commit(&repo, "initial");
    let git = GitRepository::discover(temp.path()).expect("discover").expect("repository");
    (temp, git)
}

#[test]
fn patch_lines_stages_only_selected_hunk() {
    let left = lines("a\nb\nc\nd\ne\nf\n");
    let right = lines("a\nB\nc\nd\ne\nF\n");
    let diff = AlignedDiff::new(&left, &right, DiffOptions::default());
    assert_eq!(diff.hunks().len(), 2);

    let first = diff.hunks()[0].clone();
    let span = right_span_for_rows(&diff, first.row_start..first.row_end).expect("span");
    let staged = patch_lines(&diff, &span, PatchDirection::Stage);
    assert_eq!(staged, lines("a\nB\nc\nd\ne\nf\n"));

    let unstaged = patch_lines(&diff, &span, PatchDirection::Unstage);
    assert_eq!(unstaged, lines("a\nb\nc\nd\ne\nF\n"));
}

#[test]
fn patch_lines_stages_insertions_and_deletions() {
    let left = lines("keep\ndrop\nkeep2\n");
    let right = lines("keep\nkeep2\nadded\n");
    let diff = AlignedDiff::new(&left, &right, DiffOptions::default());

    let all_span = 0..right.len().max(left.len()) + 1;
    let staged = patch_lines(&diff, &all_span, PatchDirection::Stage);
    assert_eq!(staged, right);

    let reverted = patch_lines(&diff, &all_span, PatchDirection::Unstage);
    assert_eq!(reverted, left);

    // A deletion-only selection: stage just the removed left line.
    let deletion_row = diff
        .rows()
        .iter()
        .position(|row| matches!(row, AlignedRow::LeftOnly { .. }))
        .expect("left-only row");
    let span = right_span_for_rows(&diff, deletion_row..deletion_row + 1).expect("delete span");
    let staged = patch_lines(&diff, &span, PatchDirection::Stage);
    assert_eq!(staged, lines("keep\nkeep2\n"));
}

#[test]
fn patch_lines_ignores_whitespace_equal_rows() {
    let left = lines("let value = 1;\n");
    let right = lines("let   value = 1;\n");
    let options = DiffOptions { whitespace: WhitespaceMode::IgnoreAll, ..DiffOptions::default() };
    let diff = AlignedDiff::new(&left, &right, options);
    assert!(diff.hunks().is_empty());
    let staged = patch_lines(&diff, &(0..1), PatchDirection::Stage);
    assert_eq!(staged, left, "equal rows keep index text under whitespace-ignore");
}

#[test]
fn stage_file_respects_executable_mode_and_delete() {
    let (temp, git) = init_repo("script.sh", "echo one\n");
    let script = temp.path().join("script.sh");
    fs::write(&script, "echo two\n").expect("rewrite");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut permissions = fs::metadata(&script).expect("meta").permissions();
        permissions.set_mode(0o755);
        fs::set_permissions(&script, permissions).expect("chmod");
    }

    git.stage_file(&script).expect("stage file");
    assert_eq!(index_text(&git, "script.sh").as_deref(), Some("echo two\n"));
    {
        let repo = Repository::open(git.root()).expect("open");
        let index = repo.index().expect("index");
        let entry = index.get_path(Path::new("script.sh"), 0).expect("entry");
        #[cfg(unix)]
        assert_eq!(entry.mode, 0o100755, "executable bit must be preserved");
        #[cfg(not(unix))]
        assert!(entry.mode == 0o100644 || entry.mode == 0o100755);
    }

    git.unstage_file(&script).expect("unstage file");
    assert_eq!(index_text(&git, "script.sh").as_deref(), Some("echo one\n"));

    fs::remove_file(&script).expect("delete worktree file");
    git.stage_file(&script).expect("stage deletion");
    assert!(index_text(&git, "script.sh").is_none());
    git.unstage_file(&script).expect("unstage deletion");
    assert_eq!(index_text(&git, "script.sh").as_deref(), Some("echo one\n"));
}

#[test]
fn stage_untracked_file_then_unstage_removes_entry() {
    let (temp, git) = init_repo("tracked.txt", "base\n");
    let fresh = temp.path().join("fresh.txt");
    fs::write(&fresh, "new\n").expect("write fresh");
    git.stage_file(&fresh).expect("stage fresh");
    assert_eq!(index_text(&git, "fresh.txt").as_deref(), Some("new\n"));
    git.unstage_file(&fresh).expect("unstage fresh");
    assert!(index_text(&git, "fresh.txt").is_none());
}

#[test]
fn stage_right_span_stages_single_hunk_only() {
    let (temp, git) = init_repo("file.txt", "a\nb\nc\nd\ne\nf\ng\nh\n");
    fs::write(temp.path().join("file.txt"), "a\nB\nc\nd\ne\nF\ng\nh\n").expect("modify");
    let options = DiffOptions { context_lines: 1, ..DiffOptions::default() };
    let index_lines = lines("a\nb\nc\nd\ne\nf\ng\nh\n");
    let worktree_lines = lines("a\nB\nc\nd\ne\nF\ng\nh\n");
    let diff = AlignedDiff::new(&index_lines, &worktree_lines, options);
    let hunk = diff.hunks()[0].clone();
    let span = right_span_for_rows(&diff, hunk.row_start..hunk.row_end).expect("span");
    let changed = git.stage_right_span(Path::new("file.txt"), span, options).expect("stage hunk");
    assert!(changed);
    assert_eq!(index_text(&git, "file.txt").as_deref(), Some("a\nB\nc\nd\ne\nf\ng\nh\n"));
}

#[test]
fn unstage_right_span_reverts_selected_hunk() {
    let (temp, git) = init_repo("file.txt", "a\nb\nc\nd\ne\nf\ng\nh\n");
    fs::write(temp.path().join("file.txt"), "a\nB\nc\nd\ne\nF\ng\nh\n").expect("modify");
    git.stage_file(temp.path().join("file.txt").as_path()).expect("stage whole");
    assert_eq!(index_text(&git, "file.txt").as_deref(), Some("a\nB\nc\nd\ne\nF\ng\nh\n"));

    let options = DiffOptions { context_lines: 1, ..DiffOptions::default() };
    let head_lines = lines("a\nb\nc\nd\ne\nf\ng\nh\n");
    let index_lines = lines("a\nB\nc\nd\ne\nF\ng\nh\n");
    let diff = AlignedDiff::new(&head_lines, &index_lines, options);
    let hunk = diff.hunks()[0].clone();
    let span = right_span_for_rows(&diff, hunk.row_start..hunk.row_end).expect("span");
    let changed =
        git.unstage_right_span(Path::new("file.txt"), span, options).expect("unstage hunk");
    assert!(changed);
    assert_eq!(index_text(&git, "file.txt").as_deref(), Some("a\nb\nc\nd\ne\nF\ng\nh\n"));
}

#[test]
fn stage_right_span_preserves_crlf() {
    let (temp, git) = init_repo("win.txt", "one\r\ntwo\r\nthree\r\n");
    fs::write(temp.path().join("win.txt"), "one\r\nTWO\r\nthree\r\n").expect("modify crlf");
    let options = DiffOptions::default();
    let index_lines = lines("one\r\ntwo\r\nthree\r\n");
    let worktree_lines = lines("one\r\nTWO\r\nthree\r\n");
    let diff = AlignedDiff::new(&index_lines, &worktree_lines, options);
    let span = right_span_for_rows(&diff, 0..diff.rows().len()).expect("span");
    git.stage_right_span(Path::new("win.txt"), span, options).expect("stage crlf");
    assert_eq!(index_text(&git, "win.txt").as_deref(), Some("one\r\nTWO\r\nthree\r\n"));
}

#[test]
fn unstage_newly_staged_lines_keeps_untouched_content() {
    let temp = tempfile::tempdir().expect("temp");
    Repository::init(temp.path()).expect("init empty");
    let git = GitRepository::discover(temp.path()).expect("discover").expect("repo");
    fs::write(temp.path().join("added.txt"), "one\ntwo\nthree\n").expect("write");
    git.stage_file(Path::new("added.txt")).expect("stage");
    assert_eq!(index_text(&git, "added.txt").as_deref(), Some("one\ntwo\nthree\n"));

    let options = DiffOptions::default();
    let head_lines: Vec<String> = Vec::new();
    let diff = AlignedDiff::new(&head_lines, &lines("one\ntwo\nthree\n"), options);
    let span = right_span_for_rows(&diff, 1..2).expect("span");
    git.unstage_right_span(Path::new("added.txt"), span, options).expect("unstage line");
    assert_eq!(index_text(&git, "added.txt").as_deref(), Some("one\nthree\n"));
}

#[test]
fn stage_file_and_unstage_roundtrip_line_endings() {
    let (temp, git) = init_repo("crlf.txt", "a\r\nb\r\n");
    fs::write(temp.path().join("crlf.txt"), "a\r\nB\r\n").expect("modify");
    git.stage_file(Path::new("crlf.txt")).expect("stage crlf");
    assert_eq!(index_text(&git, "crlf.txt").as_deref(), Some("a\r\nB\r\n"));
    git.unstage_file(Path::new("crlf.txt")).expect("unstage crlf");
    assert_eq!(index_text(&git, "crlf.txt").as_deref(), Some("a\r\nb\r\n"));
}
