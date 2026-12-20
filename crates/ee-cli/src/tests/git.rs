use std::fs;
use std::path::Path;

use git2::{IndexAddOption, Repository, Signature};
use tempfile::TempDir;

use crate::git::{GitReadLimits, GitRepository};
use crate::tests::helpers::{CurrentDirGuard, cwd_test_lock};

fn fixture() -> (TempDir, Repository) {
    let directory = tempfile::tempdir().expect("temporary directory");
    let repository = Repository::init(directory.path()).expect("initialize repository");
    fs::write(directory.path().join("tracked.txt"), "before\n").expect("write tracked file");
    fs::write(directory.path().join("staged.txt"), "base\n").expect("write staged file");
    commit_all(&repository, "initial");
    (directory, repository)
}

fn commit_all(repository: &Repository, message: &str) {
    let mut index = repository.index().expect("repository index");
    index.add_all(["*"].iter(), IndexAddOption::DEFAULT, None).expect("stage files");
    index.write().expect("write index");
    let tree_id = index.write_tree().expect("write tree");
    let tree = repository.find_tree(tree_id).expect("find tree");
    let signature = Signature::now("Test Author", "test@example.invalid").expect("signature");
    let parents = repository
        .head()
        .ok()
        .and_then(|head| head.target())
        .and_then(|id| repository.find_commit(id).ok())
        .into_iter()
        .collect::<Vec<_>>();
    let parent_refs = parents.iter().collect::<Vec<_>>();
    repository
        .commit(Some("HEAD"), &signature, &signature, message, &tree, &parent_refs)
        .expect("commit");
}

fn stage(repository: &Repository, path: &str) {
    let mut index = repository.index().expect("repository index");
    index.add_path(Path::new(path)).expect("stage path");
    index.write().expect("write index");
}

fn modify_fixture(repository: &Repository, root: &Path) {
    fs::write(root.join("tracked.txt"), "worktree\n").expect("modify tracked file");
    fs::write(root.join("staged.txt"), "index\n").expect("write staged version");
    stage(repository, "staged.txt");
    fs::write(root.join("staged.txt"), "index and worktree\n").expect("modify staged file");
    fs::write(root.join("untracked.txt"), "new\n").expect("write untracked file");
}

#[test]
fn git_status_reports_canonical_root_and_status_categories() {
    let (directory, repository) = fixture();
    modify_fixture(&repository, directory.path());
    fs::create_dir(directory.path().join("nested")).expect("create nested directory");
    let git =
        GitRepository::discover(&directory.path().join("nested")).expect("discover repository");
    let git = git.expect("repository found");

    let status = git.status(GitReadLimits::default()).expect("read status");

    assert_eq!(git.root(), directory.path().canonicalize().expect("canonical root"));
    assert!(status.branch.is_some());
    assert!(!status.detached);
    assert!(status.staged.contains(&Path::new("staged.txt").to_path_buf()));
    assert!(status.unstaged.contains(&Path::new("tracked.txt").to_path_buf()));
    assert!(status.unstaged.contains(&Path::new("staged.txt").to_path_buf()));
    assert!(status.untracked.contains(&Path::new("untracked.txt").to_path_buf()));
    assert!(status.conflicts.is_empty());
    assert!(!status.truncated);
}

#[test]
fn git_status_marks_detached_head_and_file_limit_truncation() {
    let (directory, repository) = fixture();
    modify_fixture(&repository, directory.path());
    let head = repository.head().expect("head").target().expect("head target");
    repository.set_head_detached(head).expect("detach head");
    let git = GitRepository::discover(directory.path())
        .expect("discover repository")
        .expect("repository found");

    let status = git
        .status(GitReadLimits { max_status_files: 1, max_diff_bytes: 1024 })
        .expect("read status");

    assert!(status.detached);
    assert_eq!(status.branch, None);
    assert_eq!(status.file_limit, 1);
    assert_eq!(status.returned_file_count, 1);
    assert!(status.total_file_count > status.returned_file_count);
    assert_eq!(status.omitted_file_count, status.total_file_count - status.returned_file_count);
    assert!(status.truncated);
}

#[test]
fn inspect_buffer_untracked_file_has_no_gutter_signs() {
    // Regression: an untracked file used to be diffed against an empty base,
    // which painted every line as an addition (`+`) in the gutter. Files with
    // no HEAD baseline (untracked, gitignored, staged-but-uncommitted) must
    // show no git signs; the statusline `*` still marks them dirty.
    let (directory, _repository) = fixture();
    fs::write(directory.path().join("new.txt"), "alpha\nbeta\n").expect("write new file");

    let status = crate::git::inspect_buffer(
        &directory.path().join("new.txt"),
        &[String::from("alpha"), String::from("beta"), String::new()],
    )
    .expect("inspect_buffer should not error")
    .expect("git status should exist for untracked file");

    assert!(!status.tracked);
    assert!(status.dirty, "untracked file must stay dirty in the statusline");
    assert!(status.line_signs.is_empty(), "untracked file must not paint + on every line");
    assert_eq!(status.sign_for_line(0), None);
    assert_eq!(status.sign_for_line(1), None);
    assert_eq!(status.sign_for_line(2), None);
    // Hunks stay available so `:gdiff` still renders the whole file as added
    // and hunk navigation keeps working once the file exists in HEAD.
    assert!(!status.hunks.is_empty());
}

#[test]
fn inspect_buffer_ignored_file_has_no_gutter_signs() {
    let (directory, repository) = fixture();
    fs::write(directory.path().join(".gitignore"), "ignored.txt\n").expect("write gitignore");
    fs::write(directory.path().join("ignored.txt"), "secret\n").expect("write ignored file");
    commit_all(&repository, "add gitignore");

    let status = crate::git::inspect_buffer(
        &directory.path().join("ignored.txt"),
        &[String::from("secret"), String::new()],
    )
    .expect("inspect_buffer should not error")
    .expect("git status should exist for ignored file");

    assert!(!status.tracked);
    assert!(status.dirty);
    assert!(status.line_signs.is_empty(), "gitignored file must not paint + on every line");
    assert_eq!(status.sign_for_line(0), None);
}

#[test]
fn inspect_buffer_tracked_file_signs_only_changed_lines() {
    // `tracked.txt` is committed as "before\n". Inserting a line must paint
    // exactly one `+` sign, not the whole buffer.
    let (directory, _repository) = fixture();

    let status = crate::git::inspect_buffer(
        &directory.path().join("tracked.txt"),
        &[String::from("before"), String::from("inserted"), String::new()],
    )
    .expect("inspect_buffer should not error")
    .expect("git status should exist for tracked file");

    assert!(status.tracked);
    assert_eq!(status.line_signs.len(), 1, "only the inserted line may carry a sign");
    assert_eq!(status.line_signs.get(&1), Some(&crate::git::GitSign::Added));
    assert_eq!(status.sign_for_line(0), None);
    assert_eq!(status.sign_for_line(2), None);
}

#[test]
fn git_diffs_are_path_scoped_staged_and_byte_bounded() {
    let (directory, repository) = fixture();
    modify_fixture(&repository, directory.path());
    let git = GitRepository::discover(directory.path())
        .expect("discover repository")
        .expect("repository found");
    let limits = GitReadLimits { max_status_files: 8, max_diff_bytes: 8 * 1024 };

    let unstaged = git.unstaged_diff(limits).expect("unstaged diff");
    assert!(unstaged.text.contains("-before"));
    assert!(unstaged.text.contains("+worktree"));
    assert!(!unstaged.truncated);

    let file_diff =
        git.unstaged_diff_for_path(Path::new("tracked.txt"), limits).expect("path-scoped diff");
    assert!(file_diff.text.contains("tracked.txt"));
    assert!(!file_diff.text.contains("staged.txt"));
    assert!(git.unstaged_diff_for_path(Path::new("../outside.txt"), limits).is_err());

    let staged = git.staged_diff(limits).expect("staged diff");
    assert!(staged.text.contains("-base"));
    assert!(staged.text.contains("+index"));

    let bounded = git
        .unstaged_diff(GitReadLimits { max_status_files: 8, max_diff_bytes: 12 })
        .expect("bounded diff");
    assert!(bounded.truncated);
    assert!(bounded.bytes_returned <= bounded.byte_limit);
}

#[test]
fn git_log_returns_bounded_recent_commits_newest_first() {
    let (directory, repository) = fixture();
    commit_all(&repository, "second commit");
    let git = GitRepository::discover(directory.path())
        .expect("discover repository")
        .expect("repository found");

    let latest = git.log(10).expect("git log");
    assert_eq!(latest.entries.len(), 2);
    assert_eq!(latest.entries[0].subject, "second commit");
    assert_eq!(latest.entries[1].subject, "initial");
    assert!(!latest.truncated);
    assert_eq!(latest.entries[0].author, "Test Author <test@example.invalid>");
    assert!(!latest.entries[0].commit.is_empty());
    assert!(!latest.entries[0].date.is_empty());

    let bounded = git.log(1).expect("bounded git log");
    assert_eq!(bounded.entries.len(), 1);
    assert_eq!(bounded.entries[0].subject, "second commit");
    assert!(bounded.truncated);
}

#[test]
fn git_log_unborn_repository_is_empty() {
    let directory = tempfile::tempdir().expect("temporary directory");
    Repository::init(directory.path()).expect("initialize repository");
    let git = GitRepository::discover(directory.path())
        .expect("discover repository")
        .expect("repository found");
    let log = git.log(crate::git::DEFAULT_GIT_LOG_LIMIT).expect("unborn log");
    assert!(log.entries.is_empty());
    assert!(!log.truncated);
}

#[test]
fn inspect_buffer_discovers_repository_for_root_level_relative_path() {
    // Regression: `ee CHANGELOG.md` keeps a bare relative buffer path whose
    // `parent()` is empty. Repository discovery used to start from "" and
    // failed, so `:gdiff`/git gutter signs silently disappeared.
    let _cwd_lock = cwd_test_lock().lock().unwrap();
    let _cwd_guard = CurrentDirGuard::capture();
    let (directory, _repository) = fixture();
    std::env::set_current_dir(directory.path()).unwrap();
    fs::write(directory.path().join("tracked.txt"), "after\n").expect("modify tracked file");

    let discovered = GitRepository::discover(Path::new("tracked.txt"))
        .expect("discover repository")
        .expect("repository found for bare relative path");
    assert_eq!(discovered.root(), directory.path().canonicalize().expect("canonical root"));

    let status = crate::git::inspect_buffer(Path::new("tracked.txt"), &[String::from("after")])
        .expect("inspect_buffer should not error")
        .expect("git status should exist for relative buffer path");
    assert!(status.tracked);
    assert_eq!(status.repo_relative, "tracked.txt");
    assert!(!status.hunks.is_empty());

    let rendered = crate::git::render_diff(&status, None);
    assert!(rendered.contains("--- a/tracked.txt"));
    assert!(rendered.contains("-before"));
    assert!(rendered.contains("+after"));

    // Buffer in a repo but unchanged: clean status, hunks stay empty.
    let clean =
        crate::git::inspect_buffer(Path::new("staged.txt"), &[String::from("base"), String::new()])
            .expect("inspect_buffer should not error")
            .expect("git status should exist");
    assert!(clean.tracked);
    assert!(clean.hunks.is_empty());
    assert!(!clean.dirty);

    // Existing file reached through `..` (e.g. `ee ../file.txt` from a
    // subdirectory): canonicalize resolves it, repo-relative stays clean.
    let nested = directory.path().join("nested");
    fs::create_dir(&nested).expect("create nested directory");
    std::env::set_current_dir(&nested).unwrap();
    let via_parent = crate::git::inspect_buffer(
        Path::new("../tracked.txt"),
        &[String::from("after"), String::new()],
    )
    .expect("inspect_buffer should not error")
    .expect("git status should exist for .. path");
    assert_eq!(via_parent.repo_relative, "tracked.txt");
    assert!(!via_parent.hunks.is_empty());

    // Nonexistent file through `..` (untracked new buffer): fallback joins
    // against cwd and lexically normalizes; discovery still succeeds.
    let ghost = crate::git::inspect_buffer(
        Path::new("../ghost.txt"),
        &[String::from("draft"), String::new()],
    )
    .expect("inspect_buffer should not error")
    .expect("git status should exist for nonexistent .. path");
    assert!(!ghost.tracked);
    assert!(ghost.dirty);
}
