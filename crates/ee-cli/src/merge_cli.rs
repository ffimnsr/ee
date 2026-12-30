//! `ee merge` command planning and explicit-file mergetool loading.
//!
//! Supports repository conflict auto-discovery, a single conflicted file,
//! explicit `--base/--local/--remote/--output` flags, and 4-arg / 3-arg
//! positional mergetool forms (`LOCAL BASE REMOTE MERGED` and
//! `LOCAL REMOTE MERGED`, with Git temporary filename-role detection).

use std::io::IsTerminal;
use std::path::{Path, PathBuf};

use ee_diff::{LineEnding, MergeSession, MergeSide, MergeStages, join_lines};

use crate::app::App;
use crate::args::MergeArgs;
use crate::git_tools::resolve_cli_path;

enum MergePlan {
    Auto,
    Single(PathBuf),
    Explicit { base: Option<PathBuf>, local: PathBuf, remote: PathBuf, output: PathBuf },
}

/// Runs `ee merge` end to end.
pub(crate) fn run(args: MergeArgs) -> std::io::Result<()> {
    if let Err(message) = require_tty("ee merge") {
        eprintln!("{message}");
        std::process::exit(2);
    }
    let plan = match build_plan(&args) {
        Ok(plan) => plan,
        Err(message) => {
            eprintln!("ee merge: {message}");
            std::process::exit(2);
        }
    };
    let mut app = App::from_path(None)?;
    match plan {
        MergePlan::Auto => {
            if !app.open_merge_workspace_for(None) {
                let message = app
                    .backend
                    .status_message
                    .clone()
                    .unwrap_or_else(|| String::from("no conflicted files found"));
                eprintln!("ee merge: {message}");
                std::process::exit(2);
            }
        }
        MergePlan::Single(path) => {
            let arg = path.to_string_lossy().into_owned();
            if !app.open_merge_workspace_for(Some(&arg)) {
                let message = app
                    .backend
                    .status_message
                    .clone()
                    .unwrap_or_else(|| format!("cannot open merge for {}", path.display()));
                eprintln!("ee merge: {message}");
                std::process::exit(2);
            }
        }
        MergePlan::Explicit { base, local, remote, output } => {
            if let Err(message) =
                open_explicit_merge(&mut app, base.as_deref(), &local, &remote, &output)
            {
                eprintln!("ee merge: {message}");
                std::process::exit(2);
            }
        }
    }
    crate::entry::run_command_tui(app)
}

fn require_tty(command: &str) -> Result<(), String> {
    if std::io::stdin().is_terminal() && std::io::stdout().is_terminal() {
        return Ok(());
    }
    Err(format!(
        "{command}: interactive merge view requires a terminal (stdin/stdout must be a TTY)"
    ))
}

fn build_plan(args: &MergeArgs) -> Result<MergePlan, String> {
    let cwd = std::env::current_dir()
        .map_err(|error| format!("cannot resolve current directory: {error}"))?;
    let has_flags = args.base.is_some()
        || args.local.is_some()
        || args.remote.is_some()
        || args.output.is_some();
    if has_flags {
        if !args.args.is_empty() {
            return Err(String::from("cannot mix explicit merge flags with positional paths"));
        }
        let local = require_path(args.local.as_ref(), "--local")?;
        let remote = require_path(args.remote.as_ref(), "--remote")?;
        let output = require_path(args.output.as_ref(), "--output")?;
        let base = args
            .base
            .as_ref()
            .filter(|path| !path.is_empty())
            .map(PathBuf::from)
            .map(|path| resolve_cli_path(&cwd, &path));
        return Ok(MergePlan::Explicit {
            base,
            local: resolve_cli_path(&cwd, &local),
            remote: resolve_cli_path(&cwd, &remote),
            output: resolve_cli_path(&cwd, &output),
        });
    }
    match args.args.as_slice() {
        [] => Ok(MergePlan::Auto),
        [single] => Ok(MergePlan::Single(resolve_cli_path(&cwd, single))),
        [a, b, c] => Ok(map_positional_mergetool(&cwd, [a, b, c], None)),
        [a, b, c, d] => Ok(map_positional_mergetool(&cwd, [a, b, c], Some(d))),
        _ => Err(String::from(
            "usage: ee merge <FILE> | --base <BASE> --local <LOCAL> --remote <REMOTE> --output <MERGED>",
        )),
    }
}

fn require_path(path: Option<&std::ffi::OsString>, flag: &str) -> Result<PathBuf, String> {
    match path {
        Some(path) if !path.is_empty() => Ok(PathBuf::from(path)),
        _ => Err(format!("{flag} is required")),
    }
}

fn map_positional_mergetool(
    cwd: &Path,
    first_three: [&PathBuf; 3],
    fourth: Option<&PathBuf>,
) -> MergePlan {
    let mut local: Option<&PathBuf> = None;
    let mut base: Option<&PathBuf> = None;
    let mut remote: Option<&PathBuf> = None;
    let mut other: Option<&PathBuf> = None;
    for path in first_three {
        let name = path.to_string_lossy();
        if name.contains("_LOCAL_") {
            local = Some(path);
        } else if name.contains("_BASE_") {
            base = Some(path);
        } else if name.contains("_REMOTE_") {
            remote = Some(path);
        } else {
            other = Some(path);
        }
    }
    let (local, base, remote, output) = if let (Some(l), Some(r)) = (local, remote) {
        let output =
            fourth.cloned().or_else(|| other.cloned()).unwrap_or_else(|| first_three[2].clone());
        (l.clone(), base.cloned(), r.clone(), output)
    } else if let Some(fourth) = fourth {
        // Default 4-arg mergetool order: LOCAL BASE REMOTE MERGED.
        (
            first_three[0].clone(),
            Some(first_three[1].clone()),
            first_three[2].clone(),
            fourth.clone(),
        )
    } else {
        // Default 3-arg mergetool order without a base: LOCAL REMOTE MERGED.
        (first_three[0].clone(), None, first_three[1].clone(), first_three[2].clone())
    };
    MergePlan::Explicit {
        base: base.map(|path| resolve_cli_path(cwd, &path)),
        local: resolve_cli_path(cwd, &local),
        remote: resolve_cli_path(cwd, &remote),
        output: resolve_cli_path(cwd, &output),
    }
}

fn open_explicit_merge(
    app: &mut App,
    base: Option<&Path>,
    local: &Path,
    remote: &Path,
    output: &Path,
) -> Result<(), String> {
    let base_side = read_base_side(base)?;
    let local_side = read_side(local, &format!("local {}", local.display()))?;
    let remote_side = read_side(remote, &format!("remote {}", remote.display()))?;
    if local_side.is_none() && remote_side.is_none() {
        return Err(String::from("both local and remote merge sides are missing"));
    }
    let stages = MergeStages { base: base_side, ours: local_side, theirs: remote_side };
    let existing = match std::fs::read(output) {
        Ok(bytes) if !bytes.is_empty() => Some(String::from_utf8_lossy(&bytes).into_owned()),
        Ok(_) => None,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => return Err(format!("cannot read {}: {error}", output.display())),
    };
    let result_text = match existing {
        Some(text) => text,
        None => {
            let text = synthesize_markers(&stages);
            if let Some(parent) = output.parent()
                && !parent.as_os_str().is_empty()
            {
                std::fs::create_dir_all(parent)
                    .map_err(|error| format!("cannot create {}: {error}", parent.display()))?;
            }
            std::fs::write(output, &text)
                .map_err(|error| format!("cannot write {}: {error}", output.display()))?;
            preserve_mode(output, &[local, remote, base.unwrap_or(Path::new(""))]);
            text
        }
    };
    let session = MergeSession::from_result(stages, &result_text);
    let title = output.file_name().and_then(|name| name.to_str()).unwrap_or("merge.txt").to_owned();
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let relative = output.strip_prefix(&cwd).unwrap_or(output).display().to_string();
    if !app.open_merge_session_workspace(session, output.to_path_buf(), relative, title, Vec::new())
    {
        return Err(app
            .backend
            .status_message
            .clone()
            .unwrap_or_else(|| String::from("could not open merge workspace")));
    }
    Ok(())
}

fn read_base_side(path: Option<&Path>) -> Result<Option<MergeSide>, String> {
    let Some(path) = path else { return Ok(None) };
    match std::fs::read(path) {
        Ok(bytes) if bytes.is_empty() => Ok(None),
        Ok(bytes) => Ok(Some(MergeSide::from_bytes(&bytes))),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(format!("cannot read base {}: {error}", path.display())),
    }
}

fn read_side(path: &Path, label: &str) -> Result<Option<MergeSide>, String> {
    match std::fs::read(path) {
        Ok(bytes) => Ok(Some(MergeSide::from_bytes(&bytes))),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(format!("cannot read {label}: {error}")),
    }
}

fn synthesize_markers(stages: &MergeStages) -> String {
    let ending = stages
        .ours
        .as_ref()
        .or(stages.theirs.as_ref())
        .or(stages.base.as_ref())
        .map(|side| side.line_ending)
        .unwrap_or(LineEnding::Lf);
    let mut lines = vec![String::from("<<<<<<< LOCAL")];
    if let Some(ours) = &stages.ours {
        lines.extend(content_lines(ours));
    }
    if let Some(base) = &stages.base {
        lines.push(String::from("||||||| BASE"));
        lines.extend(content_lines(base));
    }
    lines.push(String::from("======="));
    if let Some(theirs) = &stages.theirs {
        lines.extend(content_lines(theirs));
    }
    lines.push(String::from(">>>>>>> REMOTE"));
    lines.push(String::new());
    join_lines(&lines, ending)
}

fn content_lines(side: &MergeSide) -> Vec<String> {
    let mut lines = side.lines.clone();
    if lines.last().is_some_and(String::is_empty) {
        lines.pop();
    }
    lines
}

fn preserve_mode(output: &Path, candidates: &[&Path]) {
    for candidate in candidates {
        if candidate.as_os_str().is_empty() {
            continue;
        }
        let Ok(metadata) = std::fs::metadata(candidate) else { continue };
        if !metadata.is_file() {
            continue;
        }
        let _ = std::fs::set_permissions(output, metadata.permissions());
        return;
    }
}
