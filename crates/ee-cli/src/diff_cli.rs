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

/// Runs `ee diff` end to end, returning the TUI outcome or exiting on usage errors.
pub(crate) fn run(args: DiffArgs) -> std::io::Result<()> {
    if let Err(message) = require_tty("ee diff") {
        eprintln!("{message}");
        std::process::exit(2);
    }
    let plan = match build_plan(&args) {
        Ok(plan) => plan,
        Err(message) => {
            eprintln!("ee diff: {message}");
            std::process::exit(2);
        }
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
        eprintln!("ee diff: {message}");
        std::process::exit(2);
    }
    crate::entry::run_command_tui(app)
}

fn require_tty(command: &str) -> Result<(), String> {
    if std::io::stdin().is_terminal() && std::io::stdout().is_terminal() {
        return Ok(());
    }
    Err(format!(
        "{command}: interactive diff view requires a terminal (stdin/stdout must be a TTY)"
    ))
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
        return Err(String::from("expected at most a revision range and optional path"));
    }
    let cwd = current_dir()?;
    let repository = GitRepository::discover(&cwd)
        .map_err(|error| format!("Git repository error: {error}"))?
        .ok_or_else(|| String::from("not inside a Git repository"))?;
    let root = repository.root().to_path_buf();
    let path_hint = args.path.clone().filter(|path| !path.is_empty()).map(PathBuf::from);
    if args.staged {
        let explicit = path_hint.or_else(|| positional_file_path(&cwd, &root, args.args.first()));
        let path = match explicit {
            Some(path) => path,
            None => match first_status_path(&repository, StatusFilter::Staged)? {
                Some(relative) => root.join(relative),
                None => return Ok(DiffPlan::NoChanges(String::from("ee diff: no staged changes"))),
            },
        };
        return Ok(DiffPlan::Open { target: DiffTarget::Staged, path: Some(path), layout });
    }
    match args.args.as_slice() {
        [] => {
            let path = path_hint
                .or_else(|| {
                    first_status_path(&repository, StatusFilter::WorkingTree)
                        .ok()
                        .flatten()
                        .map(|relative| root.join(relative))
                })
                .or_else(|| {
                    first_status_path(&repository, StatusFilter::AllMaybe)
                        .ok()
                        .flatten()
                        .map(|relative| root.join(relative))
                });
            match path {
                Some(path) => {
                    Ok(DiffPlan::Open { target: DiffTarget::AllChanges, path: Some(path), layout })
                }
                None => Ok(DiffPlan::NoChanges(String::from("ee diff: working tree clean"))),
            }
        }
        [only] => {
            if let Some(path) = positional_file_path(&cwd, &root, Some(only)) {
                return Ok(DiffPlan::Open {
                    target: DiffTarget::WorkingTree,
                    path: Some(path),
                    layout,
                });
            }
            let spec = only.to_string_lossy();
            let target = parse_rev_spec(&spec)?;
            let Some(relative) = first_target_path(&root, &target)? else {
                return Ok(DiffPlan::NoChanges(format!("ee diff: no changes for {spec}")));
            };
            Ok(DiffPlan::Open { target, path: Some(root.join(relative)), layout })
        }
        [first, second] => {
            let first_text = first.to_string_lossy();
            if first_text.contains("..") {
                let target = parse_rev_spec(&first_text)?;
                let path = positional_file_path(&cwd, &root, Some(second))
                    .ok_or_else(|| format!("path not found: {}", second.display()))?;
                return Ok(DiffPlan::Open { target, path: Some(path), layout });
            }
            if let Some(path) = positional_file_path(&cwd, &root, Some(second)) {
                let target = parse_rev_spec(&first_text)?;
                return Ok(DiffPlan::Open { target, path: Some(path), layout });
            }
            let left = first_text.into_owned();
            let right = second.to_string_lossy().into_owned();
            let target = DiffTarget::RevRange { left, right: Some(right) };
            let label = target.label();
            let Some(relative) = first_target_path(&root, &target)? else {
                return Ok(DiffPlan::NoChanges(format!("ee diff: no changes for {label}")));
            };
            Ok(DiffPlan::Open { target, path: Some(root.join(relative)), layout })
        }
        _ => Err(String::from("expected at most a revision range and optional path")),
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
            return Err(format!("path not found: {}", arg.display()));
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

fn current_dir() -> Result<PathBuf, String> {
    std::env::current_dir().map_err(|error| format!("cannot resolve current directory: {error}"))
}

fn positional_file_path(cwd: &Path, root: &Path, arg: Option<&PathBuf>) -> Option<PathBuf> {
    let arg = arg?;
    let text = arg.to_string_lossy();
    if text.contains("..") {
        return None;
    }
    let direct = if arg.is_absolute() { arg.clone() } else { cwd.join(arg) };
    if direct.is_file() {
        return Some(direct);
    }
    let from_root = if arg.is_absolute() { arg.clone() } else { root.join(arg) };
    from_root.is_file().then_some(from_root)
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
) -> Result<Option<PathBuf>, String> {
    let summary = repository
        .status_entries(GitReadLimits::default())
        .map_err(|error| format!("git status failed: {error}"))?;
    let mut entries = summary.entries;
    entries.sort_by(|a, b| a.path.cmp(&b.path));
    let pick = |predicate: &dyn Fn(&ee_diff::GitStatusEntry) -> bool| {
        entries.iter().find(|entry| predicate(entry)).map(|entry| entry.path.clone())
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

fn first_target_path(root: &Path, target: &DiffTarget) -> Result<Option<PathBuf>, String> {
    let repo = git2::Repository::open(root)
        .map_err(|error| format!("cannot open Git repository {}: {error}", root.display()))?;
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
            let left_oid = resolve_commit_oid(&repo, branch)?;
            let right_oid = resolve_commit_oid(&repo, head)?;
            let base_oid = repo
                .merge_base(left_oid, right_oid)
                .map_err(|error| format!("cannot resolve merge base: {error}"))?;
            let left_tree = repo
                .find_commit(base_oid)
                .and_then(|commit| commit.tree())
                .map_err(|error| format!("cannot resolve merge base tree: {error}"))?;
            let right_tree = rev_tree(&repo, head)?;
            repo.diff_tree_to_tree(Some(&left_tree), Some(&right_tree), Some(&mut options))
        }
        _ => return Ok(None),
    }
    .map_err(|error| format!("cannot diff revisions: {error}"))?;
    for delta in diff.deltas() {
        let path = delta.new_file().path().or_else(|| delta.old_file().path());
        if let Some(path) = path {
            return Ok(Some(path.to_path_buf()));
        }
    }
    Ok(None)
}

fn resolve_commit_oid(repo: &git2::Repository, rev: &str) -> Result<git2::Oid, String> {
    repo.revparse_single(rev)
        .ok()
        .and_then(|object| object.peel_to_commit().ok())
        .map(|commit| commit.id())
        .ok_or_else(|| format!("unknown revision `{rev}`"))
}

fn rev_tree<'a>(repo: &'a git2::Repository, rev: &str) -> Result<git2::Tree<'a>, String> {
    let object =
        repo.revparse_single(rev).map_err(|error| format!("unknown revision `{rev}`: {error}"))?;
    object.peel_to_tree().map_err(|error| format!("`{rev}` is not a tree-ish: {error}"))
}
