//! CLI subcommand dispatch separated from the editor TUI lifecycle.

use std::io;

use crate::args::{
    Cli, Commands, ConfigCommands, DiffArgs, FileCommands, MergeArgs, PluginCommands,
    RuntimeCommands, SchemaCommands,
};
use crate::config;
use crate::config_cmd::{
    cmd_config_get, cmd_config_git_tools, cmd_config_init, cmd_config_set, cmd_config_show,
};
use crate::doctor::cmd_doctor;
use crate::file_cmd::{cmd_file_head, cmd_file_line_check, cmd_file_tail};
use crate::plugins_cmd::{cmd_plugins_list, cmd_plugins_schema, cmd_plugins_validate};
use crate::runtime_cmd::{
    cmd_runtime, cmd_runtime_build, cmd_runtime_fetch, cmd_runtime_install, cmd_runtime_languages,
};
use crate::schema_cmd::{cmd_completions, cmd_schema_check, cmd_schema_generate, cmd_validate};
use crate::secrets_cmd::cmd_secrets;

/// Result of handling parsed CLI commands before editor startup.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum DispatchOutcome {
    /// The command completed (or reported an error) without opening the editor.
    Exit,
    /// Continue into editor startup and optionally open the agents TUI.
    LaunchEditor { open_agent_shell: bool },
    /// Launch the standalone `ee diff` TUI.
    Diff(DiffArgs),
    /// Launch the standalone `ee merge` TUI.
    Merge(MergeArgs),
}

/// Dispatch one parsed subcommand, returning whether the caller should launch
/// the editor and whether the agents TUI should be opened on startup.
pub(crate) fn run(cli: &Cli, command: Option<Commands>) -> io::Result<DispatchOutcome> {
    #[cfg(feature = "agents")]
    let launch_agent_shell = (cli.agent && command.is_none())
        || matches!(
            &command,
            Some(Commands::Agent(args)) if crate::cli_agent_cmd::opens_shell(args)
        );
    #[cfg(not(feature = "agents"))]
    let launch_agent_shell = cli.agent && command.is_none();

    // Handle subcommands that don't launch the editor.
    match command {
        Some(Commands::Agent(args)) => {
            #[cfg(feature = "agents")]
            match crate::cli_agent_cmd::run_top_level(args)? {
                crate::cli_agent_cmd::Outcome::OpenShell => {
                    Ok(DispatchOutcome::LaunchEditor { open_agent_shell: true })
                }
                crate::cli_agent_cmd::Outcome::Handled => Ok(DispatchOutcome::Exit),
            }
            #[cfg(not(feature = "agents"))]
            {
                let _ = args;
                eprintln!(
                    "error: agents feature is disabled in this build (rebuild ee with `--features agents`)"
                );
                Ok(DispatchOutcome::Exit)
            }
        }
        Some(Commands::Ask(args)) => {
            #[cfg(feature = "agents")]
            {
                crate::ask_cmd::run(args)?;
            }
            #[cfg(not(feature = "agents"))]
            {
                let _ = args;
                eprintln!(
                    "error: agents feature is disabled in this build (rebuild ee with `--features agents`)"
                );
            }
            Ok(DispatchOutcome::Exit)
        }
        Some(Commands::Trust { command, json }) => {
            crate::trust_cmd::run(command, json)?;
            Ok(DispatchOutcome::Exit)
        }
        Some(Commands::Secrets { command }) => {
            cmd_secrets(command);
            Ok(DispatchOutcome::Exit)
        }
        Some(Commands::Config { command }) => {
            match command {
                ConfigCommands::Init { global: _, local } => cmd_config_init(if local {
                    config::ConfigScope::Local
                } else {
                    config::ConfigScope::Global
                }),
                ConfigCommands::Show { json } => cmd_config_show(json),
                ConfigCommands::Get { user, local, key } => {
                    let scope = if local {
                        Some(config::ConfigScope::Local)
                    } else if user {
                        Some(config::ConfigScope::Global)
                    } else {
                        None
                    };
                    cmd_config_get(scope, &key)
                }
                ConfigCommands::Set { user: _, local, key, value } => {
                    let scope = if local {
                        config::ConfigScope::Local
                    } else {
                        config::ConfigScope::Global
                    };
                    cmd_config_set(scope, &key, &value)
                }
                ConfigCommands::Validate { config } => {
                    let config_path = config.as_ref().or(cli.config.as_ref());
                    cmd_validate(config_path);
                }
                ConfigCommands::Schema { command } => match command {
                    SchemaCommands::Generate { output } => cmd_schema_generate(&output),
                    SchemaCommands::Check { schema } => cmd_schema_check(&schema),
                },
                ConfigCommands::GitTools(args) => cmd_config_git_tools(args),
            }
            Ok(DispatchOutcome::Exit)
        }
        Some(Commands::Diff(args)) => Ok(DispatchOutcome::Diff(args)),
        Some(Commands::Merge(args)) => Ok(DispatchOutcome::Merge(args)),
        Some(Commands::Runtime { file, language, injection_language, command }) => {
            match command {
                None => {
                    cmd_runtime(file.as_deref(), language.as_deref(), injection_language.as_deref())
                }
                Some(RuntimeCommands::Languages { dir, file: subcommand_file }) => {
                    let anchor = dir.as_deref().or(subcommand_file.as_deref()).or(file.as_deref());
                    cmd_runtime_languages(anchor)
                }
                Some(RuntimeCommands::Fetch {
                    all,
                    languages,
                    positional_languages,
                    source_root,
                    force,
                    verbose,
                    trust_workspace,
                }) => {
                    let mut languages = languages;
                    languages.extend(positional_languages);
                    cmd_runtime_fetch(
                        &languages,
                        all,
                        source_root.as_deref(),
                        force,
                        verbose,
                        trust_workspace,
                    )
                }
                Some(RuntimeCommands::Build {
                    all,
                    languages,
                    positional_languages,
                    source_root,
                    output_root,
                    force,
                    skip_load,
                    strict,
                    verbose,
                    trust_workspace,
                }) => {
                    let mut languages = languages;
                    languages.extend(positional_languages);
                    cmd_runtime_build(crate::runtime_cmd::RuntimeBuildRequest {
                        languages: &languages,
                        include_all: all,
                        source_root: source_root.as_deref(),
                        output_root: output_root.as_deref(),
                        force,
                        skip_load,
                        strict,
                        verbose,
                        trust_workspace,
                    })
                }
                Some(RuntimeCommands::Install { all, languages, pack, sha256, force, verbose }) => {
                    cmd_runtime_install(
                        &languages,
                        all,
                        pack.as_deref(),
                        sha256.as_deref(),
                        force,
                        verbose,
                    )
                }
            }
            Ok(DispatchOutcome::Exit)
        }
        Some(Commands::Plugins { command }) => {
            match command {
                PluginCommands::List => cmd_plugins_list(),
                PluginCommands::Validate { path } => cmd_plugins_validate(path.as_deref()),
                PluginCommands::Schema { output } => cmd_plugins_schema(&output),
            }
            Ok(DispatchOutcome::Exit)
        }
        Some(Commands::File { command }) => {
            match command {
                FileCommands::LineCheck { file } => cmd_file_line_check(&file),
                FileCommands::Head { lines, file } => cmd_file_head(&file, lines),
                FileCommands::Tail { lines, file } => cmd_file_tail(&file, lines),
            }
            Ok(DispatchOutcome::Exit)
        }
        Some(Commands::Doctor(args)) => {
            cmd_doctor(cli.config.as_ref(), args.json);
            Ok(DispatchOutcome::Exit)
        }
        Some(Commands::Completions { shell, install }) => {
            cmd_completions(shell, install);
            Ok(DispatchOutcome::Exit)
        }
        None => Ok(DispatchOutcome::LaunchEditor { open_agent_shell: launch_agent_shell }),
    }
}

#[cfg(test)]
mod tests {
    use clap::Parser;

    use super::*;

    #[test]
    fn agent_flag_without_command_launches_agent_shell() {
        let cli = Cli::try_parse_from(["ee", "-a"]).expect("parse -a");
        assert!(cli.agent);
        assert!(cli.command.is_none());

        let outcome = run(&cli, None).expect("dispatch");

        assert_eq!(outcome, DispatchOutcome::LaunchEditor { open_agent_shell: true });
    }

    #[test]
    fn plain_file_launch_does_not_open_agent_shell() {
        let cli = Cli::try_parse_from(["ee", "sample.txt"]).expect("parse file");
        assert!(!cli.agent);
        assert_eq!(cli.files, [std::path::PathBuf::from("sample.txt")]);
        assert!(cli.command.is_none());

        let outcome = run(&cli, None).expect("dispatch");

        assert_eq!(outcome, DispatchOutcome::LaunchEditor { open_agent_shell: false });
    }
}
