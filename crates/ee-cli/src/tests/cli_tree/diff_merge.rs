use std::path::PathBuf;

use clap::Parser;

use crate::args::{ConfigCommands, DiffArgs, GitToolsArgs, MergeArgs};

#[test]
fn diff_command_parses_plans_and_tool_forms() {
    let cli = crate::Cli::try_parse_from(["ee", "diff"]).unwrap();
    assert!(matches!(
        cli.command,
        Some(crate::Commands::Diff(DiffArgs {
            staged: false,
            no_index: false,
            tool: false,
            unified: false,
            side_by_side: false,
            ..
        }))
    ));

    let cli = crate::Cli::try_parse_from(["ee", "diff", "--staged"]).unwrap();
    assert!(matches!(cli.command, Some(crate::Commands::Diff(DiffArgs { staged: true, .. }))));

    let cli = crate::Cli::try_parse_from(["ee", "diff", "--cached"]).unwrap();
    assert!(matches!(cli.command, Some(crate::Commands::Diff(DiffArgs { staged: true, .. }))));

    let cli =
        crate::Cli::try_parse_from(["ee", "diff", "HEAD~1..HEAD", "--", "src/lib.rs"]).unwrap();
    assert!(matches!(
        cli.command,
        Some(crate::Commands::Diff(DiffArgs { ref args, .. }))
            if args == &[PathBuf::from("HEAD~1..HEAD"), PathBuf::from("src/lib.rs")]
    ));

    let cli = crate::Cli::try_parse_from(["ee", "diff", "--no-index", "left", "right"]).unwrap();
    assert!(matches!(
        cli.command,
        Some(crate::Commands::Diff(DiffArgs {
            no_index: true,
            ref args,
            ..
        })) if args == &[PathBuf::from("left"), PathBuf::from("right")]
    ));

    let cli = crate::Cli::try_parse_from([
        "ee",
        "diff",
        "--tool",
        "--path",
        "/repo/src/lib.rs",
        "/tmp/local",
        "/tmp/remote",
    ])
    .unwrap();
    assert!(matches!(
        cli.command,
        Some(crate::Commands::Diff(DiffArgs {
            tool: true,
            ref path,
            ref args,
            ..
        })) if path.as_deref() == Some(std::ffi::OsStr::new("/repo/src/lib.rs"))
            && args == &[PathBuf::from("/tmp/local"), PathBuf::from("/tmp/remote")]
    ));

    // Git difftool --dir-diff passes an empty `$MERGED` path.
    let cli =
        crate::Cli::try_parse_from(["ee", "diff", "--tool", "--path", "", "leftdir", "rightdir"])
            .unwrap();
    assert!(matches!(
        cli.command,
        Some(crate::Commands::Diff(DiffArgs { tool: true, ref path, .. }))
            if path.as_deref() == Some(std::ffi::OsStr::new(""))
    ));

    let cli = crate::Cli::try_parse_from(["ee", "diff", "--unified", "file.txt"]).unwrap();
    assert!(matches!(
        cli.command,
        Some(crate::Commands::Diff(DiffArgs { unified: true, side_by_side: false, .. }))
    ));

    let cli = crate::Cli::try_parse_from(["ee", "diff", "--side-by-side"]).unwrap();
    assert!(matches!(
        cli.command,
        Some(crate::Commands::Diff(DiffArgs { side_by_side: true, unified: false, .. }))
    ));

    assert!(crate::Cli::try_parse_from(["ee", "diff", "--unified", "--side-by-side"]).is_err());
}

#[test]
fn merge_command_parses_conflicts_flags_and_positional_forms() {
    let cli = crate::Cli::try_parse_from(["ee", "merge"]).unwrap();
    assert!(matches!(
        cli.command,
        Some(crate::Commands::Merge(MergeArgs { base: None, local: None, remote: None, output: None, ref args }))
            if args.is_empty()
    ));

    let cli = crate::Cli::try_parse_from(["ee", "merge", "src/a.rs"]).unwrap();
    assert!(matches!(
        cli.command,
        Some(crate::Commands::Merge(MergeArgs { ref args, .. }))
            if args == &[PathBuf::from("src/a.rs")]
    ));

    let cli = crate::Cli::try_parse_from([
        "ee",
        "merge",
        "--base",
        "",
        "--local",
        "/tmp/local",
        "--remote",
        "/tmp/remote",
        "--output",
        "/tmp/merged",
    ])
    .unwrap();
    assert!(matches!(
        cli.command,
        Some(crate::Commands::Merge(MergeArgs {
            ref base,
            ref local,
            ref remote,
            ref output,
            ..
        })) if base.as_deref() == Some(std::ffi::OsStr::new(""))
            && local.as_deref() == Some(std::ffi::OsStr::new("/tmp/local"))
            && remote.as_deref() == Some(std::ffi::OsStr::new("/tmp/remote"))
            && output.as_deref() == Some(std::ffi::OsStr::new("/tmp/merged"))
    ));

    let cli = crate::Cli::try_parse_from([
        "ee",
        "merge",
        "_LOCAL_123",
        "_BASE_123",
        "_REMOTE_123",
        "merged.txt",
    ])
    .unwrap();
    assert!(matches!(
        cli.command,
        Some(crate::Commands::Merge(MergeArgs { ref args, .. }))
            if args == &[
                PathBuf::from("_LOCAL_123"),
                PathBuf::from("_BASE_123"),
                PathBuf::from("_REMOTE_123"),
                PathBuf::from("merged.txt"),
            ]
    ));
}

#[test]
fn config_git_tools_parses_print_and_install_scopes() {
    let cli = crate::Cli::try_parse_from(["ee", "config", "git-tools", "--print"]).unwrap();
    assert!(matches!(
        cli.command,
        Some(crate::Commands::Config {
            command: ConfigCommands::GitTools(GitToolsArgs { print: true, install: false, .. })
        })
    ));

    let cli =
        crate::Cli::try_parse_from(["ee", "config", "git-tools", "--install", "--global"]).unwrap();
    assert!(matches!(
        cli.command,
        Some(crate::Commands::Config {
            command: ConfigCommands::GitTools(GitToolsArgs {
                print: false,
                install: true,
                global: true,
                local: false
            })
        })
    ));

    let cli =
        crate::Cli::try_parse_from(["ee", "config", "git-tools", "--install", "--local"]).unwrap();
    assert!(matches!(
        cli.command,
        Some(crate::Commands::Config {
            command: ConfigCommands::GitTools(GitToolsArgs {
                print: false,
                install: true,
                global: false,
                local: true
            })
        })
    ));

    assert!(
        crate::Cli::try_parse_from(["ee", "config", "git-tools", "--print", "--install"]).is_err()
    );
    assert!(
        crate::Cli::try_parse_from(["ee", "config", "git-tools", "--global", "--local"]).is_err()
    );
}
