//! `ee diff` command planning and TUI launch.
//!
//! Covers working-tree, `--staged`, revision/range, `--no-index`, and
//! `git difftool` (`--tool`, including `--dir-diff`) invocations.

use std::io::IsTerminal;
use std::path::{Path, PathBuf};

use ee_diff::{GitReadLimits, GitRepository};

use crate::app::App;
use crate::args::DiffArgs;
use crate::config::DiffLayoutSetting;
use crate::diff_target::{DiffTarget, resolve_symlink};

const NO_INDEX_USAGE: &str = "--no-index requires LEFT and RIGHT paths";
const TOOL_USAGE: &str = "--tool requires LOCAL and REMOTE paths";

enum DiffPlan {
    Open { target: DiffTarget, path: Option<PathBuf>, layout: Option<DiffLayoutSetting> },
    NoChanges(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum PathArg {
    File(PathBuf),
    Dir(PathBuf),
}

/// Runs `ee diff` end to end, returning the TUI outcome or exiting on usage errors.
pub(crate) fn run(args: DiffArgs) -> std::io::Result<()> {
    if let Err(message) = require_tty("diff view") {
        fail_usage(&message);
    }
    let plan = match build_plan(&args) {
        Ok(plan) => plan,
        Err(message) => fail_usage(&message),
    };
    let (target, path, layout) = match plan {
        DiffPlan::Open { target, path, layout } => (target, path, layout),
        DiffPlan::NoChanges(message) => {
            println!("{message}");
            return Ok(());
        }
    };
    let mut app = App::from_path(None)?;
    if let Some(layout) = layout {
        app.config.diff.layout = layout;
    }
    app.open_diff_workspace_target(target, path);
    if app.tabs.focused_kind() != crate::window::TabKind::Diff {
        let message = app
            .backend
            .status_message
            .clone()
            .unwrap_or_else(|| String::from("could not open diff workspace"));
        fail_usage(&message);
    }
    crate::entry::run_command_tui(app)
}

fn fail_usage(message: &str) -> ! {
    let detail = message
        .strip_prefix("diff: ")
        .or_else(|| message.strip_prefix("merge: "))
        .unwrap_or(message);
    eprintln!("{}", crate::cli_error::render_cli_error_context("ee diff", &detail));
    std::process::exit(2);
}

fn require_tty(view: &str) -> Result<(), String> {
    if std::io::stdin().is_terminal() && std::io::stdout().is_terminal() {
        return Ok(());
    }
    Err(format!("interactive {view} requires a terminal; stdin and stdout must be TTYs"))
}

fn build_plan(args: &DiffArgs) -> Result<DiffPlan, String> {
    let layout = if args.unified {
        Some(DiffLayoutSetting::Unified)
    } else if args.side_by_side {
        Some(DiffLayoutSetting::SideBySide)
    } else {
        None
    };
    if args.tool {
        return build_tool_plan(args, layout);
    }
    if args.no_index {
        return build_no_index_plan(args, layout);
    }
    if args.args.len() > 2 {
        return Err(String::from("expected a revision and optional path, or a revision range"));
    }
    let cwd = current_dir()?;
    let repository = GitRepository::discover(&cwd)
        .map_err(|error| format!("cannot discover Git repository ({})", git_error_message(&error)))?
        .ok_or_else(|| String::from("not inside a Git repository"))?;
    let root = repository.root().to_path_buf();
    let path_hint = args.path.clone().filter(|path| !path.is_empty()).map(PathBuf::from);
    if args.staged {
        if args.args.len() > 1 {
            return Err(String::from("--staged accepts at most one path"));
        }
        let requested = match args.args.first() {
            Some(only) => match classify_path(&cwd, &root, only) {
                Some(PathArg::File(path)) => Some(path),
                Some(PathArg::Dir(dir)) => {
                    let scope = relative_directory(&root, &dir)?;
                    match first_status_path(&repository, StatusFilter::Staged, Some(&scope))? {
                        Some(relative) => Some(root.join(relative)),
                        None => {
                            return Ok(DiffPlan::NoChanges(no_staged_changes_message(
                                &scope, only,
                            )));
                        }
                    }
                }
                None => {
                    return Err(format!(
                        "--staged expects an existing file or directory path, got '{}'",
                        only.display()
                    ));
                }
            },
            None => match path_hint {
                Some(path) => Some(path),
                None => first_status_path(&repository, StatusFilter::Staged, None)?
                    .map(|relative| root.join(relative)),
            },
        };
        let Some(path) = requested else {
            return Ok(DiffPlan::NoChanges(String::from("ee diff: no staged changes")));
        };
        return Ok(DiffPlan::Open { target: DiffTarget::Staged, path: Some(path), layout });
    }
    match args.args.as_slice() {
        [] => {
            let path = match path_hint {
                Some(path) => Some(path),
                None => match first_status_path(&repository, StatusFilter::WorkingTree, None)? {
                    Some(relative) => Some(root.join(relative)),
                    None => first_status_path(&repository, StatusFilter::AllMaybe, None)?
                        .map(|relative| root.join(relative)),
                },
            };
            match path {
                Some(path) => {
                    Ok(DiffPlan::Open { target: DiffTarget::AllChanges, path: Some(path), layout })
                }
                None => Ok(DiffPlan::NoChanges(String::from("ee diff: working tree clean"))),
            }
        }
        [only] => match classify_path(&cwd, &root, only) {
            Some(PathArg::File(path)) => {
                Ok(DiffPlan::Open { target: DiffTarget::WorkingTree, path: Some(path), layout })
            }
            Some(PathArg::Dir(dir)) => {
                open_working_tree_directory(&repository, &root, &dir, only, layout)
            }
            None => open_revision_plan(&root, only, layout),
        },
        [first, second] => build_two_arg_plan(&cwd, &root, first, second, layout),
        _ => Err(String::from("expected a revision and optional path, or a revision range")),
    }
}

fn build_tool_plan(args: &DiffArgs, layout: Option<DiffLayoutSetting>) -> Result<DiffPlan, String> {
    if args.staged {
        return Err(String::from("--tool cannot be combined with --staged"));
    }
    let [local_arg, remote_arg] = args.args.as_slice() else {
        return Err(String::from(TOOL_USAGE));
    };
    let cwd = current_dir()?;
    let path_hint = args
        .path
        .clone()
        .filter(|path| !path.is_empty())
        .map(PathBuf::from)
        .map(|path| crate::git_tools::resolve_cli_path(&cwd, &path));
    let local = resolve_tool_side(&cwd, local_arg);
    let remote = resolve_tool_side(&cwd, remote_arg);
    if local.as_ref().is_some_and(|path| path.is_dir())
        && remote.as_ref().is_some_and(|path| path.is_dir())
    {
        let left = local.expect("checked dir");
        let right = remote.expect("checked dir");
        return Ok(DiffPlan::Open {
            target: DiffTarget::DirectoryPair { left, right, right_editable: true },
            path: None,
            layout,
        });
    }
    if local.as_ref().is_some_and(|path| path.is_dir())
        || remote.as_ref().is_some_and(|path| path.is_dir())
    {
        return Err(String::from("--tool expects two files or two directories"));
    }
    let title = path_hint
        .as_ref()
        .and_then(|path| path.file_name())
        .or_else(|| remote.as_ref().and_then(|path| path.file_name()))
        .or_else(|| local.as_ref().and_then(|path| path.file_name()))
        .and_then(|name| name.to_str())
        .unwrap_or("diff")
        .to_owned();
    let right_live = match (&remote, &path_hint) {
        (Some(remote), Some(hint)) => same_file(remote, hint),
        (Some(remote), None) => !is_git_temp_blob(remote),
        _ => false,
    };
    let right = remote.map(|path| if right_live { resolve_symlink(&path) } else { path });
    let left_label = if local.is_some() { "LOCAL" } else { "EMPTY" }.to_owned();
    let right_label = match (&right, right_live) {
        (Some(_), true) => "WORKTREE",
        (Some(_), false) => "REMOTE",
        (None, _) => "EMPTY",
    }
    .to_owned();
    let work_path =
        right.clone().or_else(|| local.clone()).unwrap_or_else(|| PathBuf::from(&title));
    Ok(DiffPlan::Open {
        target: DiffTarget::Files {
            left: local,
            right,
            title,
            left_label,
            right_label,
            right_editable: right_live,
        },
        path: Some(work_path),
        layout,
    })
}

fn build_no_index_plan(
    args: &DiffArgs,
    layout: Option<DiffLayoutSetting>,
) -> Result<DiffPlan, String> {
    if args.staged {
        return Err(String::from("--no-index cannot be combined with --staged"));
    }
    let [left_arg, right_arg] = args.args.as_slice() else {
        return Err(String::from(NO_INDEX_USAGE));
    };
    let cwd = current_dir()?;
    let left = resolve_tool_side(&cwd, left_arg);
    let right = resolve_tool_side(&cwd, right_arg);
    if left.is_none() && right.is_none() {
        return Err(String::from("--no-index requires at least one existing path"));
    }
    for (arg, resolved) in [(left_arg, left.as_ref()), (right_arg, right.as_ref())] {
        if resolved.is_none() && !is_dev_null(arg) {
            return Err(format!("path not found '{}'", arg.display()));
        }
    }
    if left.as_ref().is_some_and(|path| path.is_dir())
        && right.as_ref().is_some_and(|path| path.is_dir())
    {
        let left = left.expect("checked dir");
        let right = right.expect("checked dir");
        return Ok(DiffPlan::Open {
            target: DiffTarget::DirectoryPair { left, right, right_editable: true },
            path: None,
            layout,
        });
    }
    if left.as_ref().is_some_and(|path| path.is_dir())
        || right.as_ref().is_some_and(|path| path.is_dir())
    {
        return Err(String::from("--no-index expects two files or two directories"));
    }
    let path_hint = args
        .path
        .clone()
        .filter(|path| !path.is_empty())
        .map(PathBuf::from)
        .map(|path| crate::git_tools::resolve_cli_path(&cwd, &path));
    let title = path_hint
        .as_ref()
        .and_then(|path| path.file_name())
        .or_else(|| right.as_ref().and_then(|path| path.file_name()))
        .or_else(|| left.as_ref().and_then(|path| path.file_name()))
        .and_then(|name| name.to_str())
        .unwrap_or("diff")
        .to_owned();
    let left_label = left
        .as_ref()
        .and_then(|path| path.file_name())
        .and_then(|name| name.to_str())
        .map(str::to_owned)
        .unwrap_or_else(|| String::from("EMPTY"));
    let right_label = right
        .as_ref()
        .and_then(|path| path.file_name())
        .and_then(|name| name.to_str())
        .map(str::to_owned)
        .unwrap_or_else(|| String::from("EMPTY"));
    let work_path = right.clone().or_else(|| left.clone()).unwrap_or_else(|| PathBuf::from(&title));
    Ok(DiffPlan::Open {
        target: DiffTarget::Files {
            left,
            right,
            title,
            left_label,
            right_label,
            right_editable: true,
        },
        path: Some(work_path),
        layout,
    })
}

fn resolve_tool_side(cwd: &Path, path: &Path) -> Option<PathBuf> {
    if is_dev_null(path) || path.as_os_str().is_empty() {
        return None;
    }
    Some(crate::git_tools::resolve_cli_path(cwd, path))
}

fn is_dev_null(path: &Path) -> bool {
    path == Path::new("/dev/null")
}

fn same_file(first: &Path, second: &Path) -> bool {
    let one = std::fs::canonicalize(first).unwrap_or_else(|_| first.to_path_buf());
    let two = std::fs::canonicalize(second).unwrap_or_else(|_| second.to_path_buf());
    one == two
}

fn is_git_temp_blob(path: &Path) -> bool {
    let text = path.to_string_lossy();
    text.contains("git-blob-") || text.contains("git-difftool")
}

fn classify_path(cwd: &Path, root: &Path, arg: &Path) -> Option<PathArg> {
    let candidates = candidate_paths(cwd, root, arg);
    for candidate in &candidates {
        let Ok(metadata) = std::fs::metadata(candidate) else {
            continue;
        };
        let canonical = candidate.canonicalize().unwrap_or_else(|_| candidate.clone());
        return Some(if metadata.is_dir() {
            PathArg::Dir(canonical)
        } else {
            PathArg::File(canonical)
        });
    }
    let relative = repo_relative_lexical(cwd, root, arg)?;
    if !repo_has_tracked_path(root, &relative) {
        return None;
    }
    let path = candidates.into_iter().next().unwrap_or_else(|| root.join(&relative));
    Some(PathArg::File(path))
}

fn candidate_paths(cwd: &Path, root: &Path, arg: &Path) -> Vec<PathBuf> {
    if arg.is_absolute() {
        return vec![arg.to_path_buf()];
    }
    let direct = cwd.join(arg);
    let from_root = root.join(arg);
    if direct == from_root { vec![direct] } else { vec![direct, from_root] }
}

fn repo_relative_lexical(cwd: &Path, root: &Path, arg: &Path) -> Option<PathBuf> {
    let absolute = if arg.is_absolute() { arg.to_path_buf() } else { cwd.join(arg) };
    let normalized = crate::policy::paths::lexical_normalize(&absolute);
    let root = crate::policy::paths::lexical_normalize(root);
    normalized.strip_prefix(&root).ok().map(Path::to_path_buf)
}

fn repo_has_tracked_path(root: &Path, relative: &Path) -> bool {
    if relative.as_os_str().is_empty() {
        return false;
    }
    let Ok(repo) = git2::Repository::open(root) else {
        return false;
    };
    if repo.index().ok().is_some_and(|index| index.get_path(relative, 0).is_some()) {
        return true;
    }
    repo.head()
        .ok()
        .and_then(|head| head.peel_to_tree().ok())
        .is_some_and(|tree| tree.get_path(relative).is_ok())
}

fn relative_directory(root: &Path, dir: &Path) -> Result<PathBuf, String> {
    let root = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    let dir = std::fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
    dir.strip_prefix(&root)
        .map(Path::to_path_buf)
        .map_err(|_| format!("'{}' is outside the repository", dir.display()))
}

fn open_git_repo(root: &Path) -> Result<git2::Repository, String> {
    git2::Repository::open(root).map_err(|error| {
        format!("cannot open Git repository {} ({})", root.display(), git_error_message(&error))
    })
}

fn validate_rev_target(root: &Path, target: &DiffTarget) -> Result<(), String> {
    match target {
        DiffTarget::RevRange { left, right } => {
            let repo = open_git_repo(root)?;
            resolve_treeish(&repo, left)?;
            if let Some(right) = right {
                resolve_treeish(&repo, right)?;
            }
        }
        DiffTarget::MergeBase { branch, head } => {
            let repo = open_git_repo(root)?;
            let branch_oid = resolve_commitish(&repo, branch)?;
            let head_oid = resolve_commitish(&repo, head)?;
            repo.merge_base(branch_oid, head_oid)
                .map_err(|_| format!("no merge base between '{branch}' and '{head}'"))?;
        }
        DiffTarget::Commit { rev } => {
            let repo = open_git_repo(root)?;
            resolve_commitish(&repo, rev)?;
            resolve_commitish(&repo, &format!("{rev}^"))?;
        }
        _ => {}
    }
    Ok(())
}

fn resolve_treeish(repo: &git2::Repository, rev: &str) -> Result<git2::Oid, String> {
    if rev.trim().is_empty() {
        return Err(String::from("empty revision"));
    }
    let object = repo.revparse_single(rev).map_err(|_| unknown_revision(rev))?;
    let tree = object.peel_to_tree().map_err(|_| format!("'{}' is not a commit or tree", rev))?;
    Ok(tree.id())
}

fn resolve_commitish(repo: &git2::Repository, rev: &str) -> Result<git2::Oid, String> {
    if rev.trim().is_empty() {
        return Err(String::from("empty revision"));
    }
    let object = repo.revparse_single(rev).map_err(|_| unknown_revision(rev))?;
    object
        .peel_to_commit()
        .map(|commit| commit.id())
        .map_err(|_| format!("'{}' is not a commit", rev))
}

fn unknown_revision(rev: &str) -> String {
    format!("'{}' is not a file, directory, or known revision", rev)
}

fn git_error_message(error: &git2::Error) -> String {
    let message = error.message().trim();
    if message.is_empty() { String::from("Git operation failed") } else { message.to_owned() }
}

fn current_dir() -> Result<PathBuf, String> {
    std::env::current_dir().map_err(|error| format!("cannot resolve current directory ({error})"))
}

fn open_working_tree_directory(
    repository: &GitRepository,
    root: &Path,
    dir: &Path,
    display: &Path,
    layout: Option<DiffLayoutSetting>,
) -> Result<DiffPlan, String> {
    let scope = relative_directory(root, dir)?;
    let relative = match first_status_path(repository, StatusFilter::WorkingTree, Some(&scope))? {
        Some(relative) => Some(relative),
        None => first_status_path(repository, StatusFilter::AllMaybe, Some(&scope))?,
    };
    match relative {
        Some(relative) => Ok(DiffPlan::Open {
            target: DiffTarget::AllChanges,
            path: Some(root.join(relative)),
            layout,
        }),
        None if scope.as_os_str().is_empty() => {
            Ok(DiffPlan::NoChanges(String::from("ee diff: working tree clean")))
        }
        None => Ok(DiffPlan::NoChanges(format!("ee diff: no changes in {}", display.display()))),
    }
}

fn open_revision_plan(
    root: &Path,
    arg: &Path,
    layout: Option<DiffLayoutSetting>,
) -> Result<DiffPlan, String> {
    let spec = arg.to_string_lossy();
    let target = parse_rev_spec(&spec)?;
    validate_rev_target(root, &target)?;
    let Some(relative) = first_target_path(root, &target, None)? else {
        return Ok(DiffPlan::NoChanges(format!("ee diff: no changes for {spec}")));
    };
    Ok(DiffPlan::Open { target, path: Some(root.join(relative)), layout })
}

fn build_two_arg_plan(
    cwd: &Path,
    root: &Path,
    first: &Path,
    second: &Path,
    layout: Option<DiffLayoutSetting>,
) -> Result<DiffPlan, String> {
    let first_path = classify_path(cwd, root, first);
    match classify_path(cwd, root, second) {
        Some(PathArg::File(path)) => {
            let spec = first.to_string_lossy();
            let target = parse_rev_spec(&spec)?;
            validate_rev_target(root, &target)?;
            Ok(DiffPlan::Open { target, path: Some(path), layout })
        }
        Some(PathArg::Dir(dir)) => {
            let spec = first.to_string_lossy();
            let target = parse_rev_spec(&spec)?;
            validate_rev_target(root, &target)?;
            let scope = relative_directory(root, &dir)?;
            let Some(relative) = first_target_path(root, &target, Some(&scope))? else {
                return Ok(DiffPlan::NoChanges(format!(
                    "ee diff: no changes for {spec} in {}",
                    second.display()
                )));
            };
            Ok(DiffPlan::Open { target, path: Some(root.join(relative)), layout })
        }
        None => {
            if first_path.is_some() {
                return Err(format!(
                    "'{}' is a path; expected a revision followed by a path, or two revisions",
                    first.display()
                ));
            }
            let first_text = first.to_string_lossy();
            if first_text.contains("..") {
                return Err(format!("path not found '{}'", second.display()));
            }
            let target = DiffTarget::RevRange {
                left: first_text.into_owned(),
                right: Some(second.to_string_lossy().into_owned()),
            };
            validate_rev_target(root, &target)?;
            let label = target.label();
            let Some(relative) = first_target_path(root, &target, None)? else {
                return Ok(DiffPlan::NoChanges(format!("ee diff: no changes for {label}")));
            };
            Ok(DiffPlan::Open { target, path: Some(root.join(relative)), layout })
        }
    }
}

fn no_staged_changes_message(scope: &Path, display: &Path) -> String {
    if scope.as_os_str().is_empty() {
        String::from("ee diff: no staged changes")
    } else {
        format!("ee diff: no staged changes in {}", display.display())
    }
}

fn parse_rev_spec(spec: &str) -> Result<DiffTarget, String> {
    if spec.trim().is_empty() {
        return Err(String::from("empty revision spec"));
    }
    if let Some((left, head)) = spec.split_once("...") {
        return Ok(DiffTarget::MergeBase {
            branch: if left.is_empty() { String::from("HEAD") } else { left.to_owned() },
            head: if head.is_empty() { String::from("HEAD") } else { head.to_owned() },
        });
    }
    if let Some((left, right)) = spec.split_once("..") {
        return Ok(DiffTarget::RevRange {
            left: if left.is_empty() { String::from("HEAD") } else { left.to_owned() },
            right: (!right.is_empty()).then(|| right.to_owned()),
        });
    }
    Ok(DiffTarget::RevRange { left: spec.to_owned(), right: None })
}

#[derive(Clone, Copy)]
enum StatusFilter {
    Staged,
    WorkingTree,
    AllMaybe,
}

fn first_status_path(
    repository: &GitRepository,
    filter: StatusFilter,
    scope: Option<&Path>,
) -> Result<Option<PathBuf>, String> {
    let summary = repository
        .status_entries(GitReadLimits::default())
        .map_err(|error| format!("git status failed ({})", git_error_message(&error)))?;
    let mut entries = summary.entries;
    entries.sort_by(|a, b| a.path.cmp(&b.path));
    let scope = scope.filter(|scope| !scope.as_os_str().is_empty());
    let in_scope = |path: &Path| scope.is_none_or(|prefix| path.starts_with(prefix));
    let pick = |predicate: &dyn Fn(&ee_diff::GitStatusEntry) -> bool| {
        entries
            .iter()
            .find(|entry| in_scope(&entry.path) && predicate(entry))
            .map(|entry| entry.path.clone())
    };
    let chosen = match filter {
        StatusFilter::Staged => pick(&|entry| entry.staged.is_some() || entry.conflicted),
        StatusFilter::WorkingTree => {
            pick(&|entry| entry.conflicted || entry.unstaged.is_some() || entry.untracked)
        }
        StatusFilter::AllMaybe => pick(&|entry| {
            entry.conflicted
                || entry.unstaged.is_some()
                || entry.untracked
                || entry.staged.is_some()
        }),
    };
    Ok(chosen)
}

fn first_target_path(
    root: &Path,
    target: &DiffTarget,
    scope: Option<&Path>,
) -> Result<Option<PathBuf>, String> {
    let repo = open_git_repo(root)?;
    let mut options = git2::DiffOptions::new();
    options.include_untracked(true);
    let diff = match target {
        DiffTarget::RevRange { left, right } => {
            let left_tree = rev_tree(&repo, left)?;
            match right {
                Some(right) => {
                    let right_tree = rev_tree(&repo, right)?;
                    repo.diff_tree_to_tree(Some(&left_tree), Some(&right_tree), Some(&mut options))
                }
                None => repo.diff_tree_to_workdir_with_index(Some(&left_tree), Some(&mut options)),
            }
        }
        DiffTarget::MergeBase { branch, head } => {
            let left_oid = resolve_commitish(&repo, branch)?;
            let right_oid = resolve_commitish(&repo, head)?;
            let base_oid = repo
                .merge_base(left_oid, right_oid)
                .map_err(|_| format!("no merge base between '{branch}' and '{head}'"))?;
            let left_tree =
                repo.find_commit(base_oid).and_then(|commit| commit.tree()).map_err(|error| {
                    format!("cannot read merge base tree ({})", git_error_message(&error))
                })?;
            let right_tree = rev_tree(&repo, head)?;
            repo.diff_tree_to_tree(Some(&left_tree), Some(&right_tree), Some(&mut options))
        }
        _ => return Ok(None),
    }
    .map_err(|error| format!("cannot diff revisions ({})", git_error_message(&error)))?;
    let scope = scope.filter(|scope| !scope.as_os_str().is_empty());
    for delta in diff.deltas() {
        let Some(path) = delta.new_file().path().or_else(|| delta.old_file().path()) else {
            continue;
        };
        if let Some(prefix) = scope
            && !path.starts_with(prefix)
        {
            continue;
        }
        return Ok(Some(path.to_path_buf()));
    }
    Ok(None)
}

fn rev_tree<'a>(repo: &'a git2::Repository, rev: &str) -> Result<git2::Tree<'a>, String> {
    let object = repo.revparse_single(rev).map_err(|_| unknown_revision(rev))?;
    object.peel_to_tree().map_err(|_| format!("'{rev}' is not a commit or tree"))
}
