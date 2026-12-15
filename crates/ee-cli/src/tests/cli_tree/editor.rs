use clap::{CommandFactory, Parser};

#[test]
fn canonical_top_level_editor_surface_parses() {
    let cli = crate::Cli::try_parse_from(["ee", "doctor", "--json"]).unwrap();
    assert!(matches!(cli.command, Some(crate::Commands::Doctor(crate::DoctorArgs { json: true }))));

    let cli = crate::Cli::try_parse_from(["ee", "do", "config", "init", "--local"]).unwrap();
    assert!(matches!(
        cli.command,
        Some(crate::Commands::Do {
            command: crate::DoCommands::Config {
                command: crate::ConfigCommands::Init { global: false, local: true }
            }
        })
    ));
}

#[test]
fn cli_editor_utility_commands_live_under_do() {
    let cli = crate::Cli::try_parse_from(["ee", "do", "doctor"]).unwrap();

    assert!(matches!(
        cli.command,
        Some(crate::Commands::Do { command: crate::DoCommands::Doctor { .. } })
    ));

    let cli = crate::Cli::try_parse_from(["ee", "do", "config", "show"]).unwrap();

    assert!(matches!(
        cli.command,
        Some(crate::Commands::Do {
            command: crate::DoCommands::Config { command: crate::ConfigCommands::Show { .. } }
        })
    ));

    let cli = crate::Cli::try_parse_from(["ee", "do", "config", "init"]).unwrap();

    assert!(matches!(
        cli.command,
        Some(crate::Commands::Do {
            command: crate::DoCommands::Config {
                command: crate::ConfigCommands::Init { global: false, .. }
            }
        })
    ));

    let cli = crate::Cli::try_parse_from(["ee", "do", "config", "init", "--global"]).unwrap();

    assert!(matches!(
        cli.command,
        Some(crate::Commands::Do {
            command: crate::DoCommands::Config {
                command: crate::ConfigCommands::Init { global: true, .. }
            }
        })
    ));

    let cli = crate::Cli::try_parse_from(["ee", "do", "config", "get", "--global", "wrap_lines"])
        .unwrap();

    assert!(matches!(
        cli.command,
        Some(crate::Commands::Do {
            command: crate::DoCommands::Config { command: crate::ConfigCommands::Get { .. } }
        })
    ));

    let cli = crate::Cli::try_parse_from([
        "ee",
        "do",
        "config",
        "set",
        "--local",
        "lsp.servers.rust.command",
        "rust-analyzer",
    ])
    .unwrap();

    assert!(matches!(
        cli.command,
        Some(crate::Commands::Do {
            command: crate::DoCommands::Config { command: crate::ConfigCommands::Set { .. } }
        })
    ));

    let cli = crate::Cli::try_parse_from(["ee", "do", "plugins", "list"]).unwrap();

    assert!(matches!(
        cli.command,
        Some(crate::Commands::Do {
            command: crate::DoCommands::Plugins { command: crate::PluginCommands::List }
        })
    ));

    let cli = crate::Cli::try_parse_from(["ee", "do", "plugins", "ls"]).unwrap();

    assert!(matches!(
        cli.command,
        Some(crate::Commands::Do {
            command: crate::DoCommands::Plugins { command: crate::PluginCommands::List }
        })
    ));

    let cli =
        crate::Cli::try_parse_from(["ee", "do", "plugins", "validate", "plugins/demo"]).unwrap();
    assert!(matches!(
        cli.command,
        Some(crate::Commands::Do {
            command: crate::DoCommands::Plugins {
                command: crate::PluginCommands::Validate { path: Some(path) }
            }
        }) if path == std::path::Path::new("plugins/demo")
    ));

    let cli = crate::Cli::try_parse_from(["ee", "do", "plugins", "schema"]).unwrap();
    assert!(matches!(
        cli.command,
        Some(crate::Commands::Do {
            command: crate::DoCommands::Plugins { command: crate::PluginCommands::Schema { .. } }
        })
    ));

    let cli =
        crate::Cli::try_parse_from(["ee", "do", "language", "list", "--dir", "sample"]).unwrap();

    assert!(matches!(
        cli.command,
        Some(crate::Commands::Do {
            command: crate::DoCommands::Language { command: crate::LanguageCommands::List { .. } }
        })
    ));

    let cli = crate::Cli::try_parse_from([
        "ee",
        "do",
        "runtime",
        "--file",
        "sample.rs",
        "--language",
        "rust",
    ])
    .unwrap();

    assert!(matches!(
        cli.command,
        Some(crate::Commands::Do { command: crate::DoCommands::Runtime { command: None, .. } })
    ));

    let cli = crate::Cli::try_parse_from([
        "ee",
        "do",
        "runtime",
        "fetch",
        "--all",
        "--source-root",
        "target/runtime-sources",
    ])
    .unwrap();

    assert!(matches!(
        cli.command,
        Some(crate::Commands::Do {
            command: crate::DoCommands::Runtime {
                command: Some(crate::RuntimeCommands::Fetch {
                    all: true,
                    trust_workspace: false,
                    ..
                }),
                ..
            }
        })
    ));

    let cli =
        crate::Cli::try_parse_from(["ee", "do", "runtime", "fetch", "--all", "--trust-workspace"])
            .unwrap();

    assert!(matches!(
        cli.command,
        Some(crate::Commands::Do {
            command: crate::DoCommands::Runtime {
                command: Some(crate::RuntimeCommands::Fetch {
                    all: true,
                    trust_workspace: true,
                    ..
                }),
                ..
            }
        })
    ));

    let cli = crate::Cli::try_parse_from([
        "ee",
        "do",
        "runtime",
        "build",
        "--language",
        "rust",
        "--output-root",
        "target/runtime",
        "--skip-load",
    ])
    .unwrap();

    assert!(matches!(
        cli.command,
        Some(crate::Commands::Do {
            command: crate::DoCommands::Runtime {
                command: Some(crate::RuntimeCommands::Build {
                    skip_load: true,
                    trust_workspace: false,
                    ..
                }),
                ..
            }
        })
    ));

    let cli = crate::Cli::try_parse_from([
        "ee",
        "do",
        "runtime",
        "build",
        "--language",
        "rust",
        "--trust-workspace",
    ])
    .unwrap();

    assert!(matches!(
        cli.command,
        Some(crate::Commands::Do {
            command: crate::DoCommands::Runtime {
                command: Some(crate::RuntimeCommands::Build { trust_workspace: true, .. }),
                ..
            }
        })
    ));

    let cli = crate::Cli::try_parse_from([
        "ee",
        "do",
        "runtime",
        "install",
        "python",
        "--pack",
        "pack.tar.gz",
        "--sha256",
        "abc",
        "--force",
    ])
    .unwrap();

    assert!(matches!(
        cli.command,
        Some(crate::Commands::Do {
            command: crate::DoCommands::Runtime {
                command: Some(crate::RuntimeCommands::Install {
                    all: false,
                    force: true,
                    ref languages,
                    ..
                }),
                ..
            }
        }) if languages == &[String::from("python")]
    ));

    let cli = crate::Cli::try_parse_from(["ee", "do", "runtime", "install", "--all"]).unwrap();

    assert!(matches!(
        cli.command,
        Some(crate::Commands::Do {
            command: crate::DoCommands::Runtime {
                command: Some(crate::RuntimeCommands::Install { all: true, .. }),
                ..
            }
        })
    ));

    let cli =
        crate::Cli::try_parse_from(["ee", "do", "validate", "--config", "custom.ee.toml"]).unwrap();

    assert!(matches!(
        cli.command,
        Some(crate::Commands::Do { command: crate::DoCommands::Validate { .. } })
    ));

    let cli = crate::Cli::try_parse_from(["ee", "do", "completions", "bash"]).unwrap();

    assert!(matches!(
        cli.command,
        Some(crate::Commands::Do { command: crate::DoCommands::Completions { .. } })
    ));

    let cli = crate::Cli::try_parse_from(["ee", "do", "file", "line-check", "sample.txt"]).unwrap();

    assert!(matches!(
        cli.command,
        Some(crate::Commands::Do {
            command: crate::DoCommands::File { command: crate::FileCommands::LineCheck { .. } }
        })
    ));

    let cli =
        crate::Cli::try_parse_from(["ee", "do", "file", "head", "-n", "3", "sample.txt"]).unwrap();

    assert!(matches!(
        cli.command,
        Some(crate::Commands::Do {
            command: crate::DoCommands::File {
                command: crate::FileCommands::Head { lines: 3, .. }
            }
        })
    ));

    let cli = crate::Cli::try_parse_from(["ee", "do", "file", "tail", "sample.txt"]).unwrap();

    assert!(matches!(
        cli.command,
        Some(crate::Commands::Do {
            command: crate::DoCommands::File {
                command: crate::FileCommands::Tail { lines: 10, .. }
            }
        })
    ));

    let cli =
        crate::Cli::try_parse_from(["ee", "do", "secrets", "set", "api-key", "--stdin"]).unwrap();

    assert!(matches!(
        cli.command,
        Some(crate::Commands::Do {
            command: crate::DoCommands::Secrets {
                command: crate::SecretsCommands::Set { stdin: true, .. }
            }
        })
    ));

    let cli =
        crate::Cli::try_parse_from(["ee", "do", "secrets", "get", "api-key", "--force"]).unwrap();

    assert!(matches!(
        cli.command,
        Some(crate::Commands::Do {
            command: crate::DoCommands::Secrets {
                command: crate::SecretsCommands::Get { force: true, .. }
            }
        })
    ));

    let cli = crate::Cli::try_parse_from(["ee", "do", "secrets", "list"]).unwrap();

    assert!(matches!(
        cli.command,
        Some(crate::Commands::Do {
            command: crate::DoCommands::Secrets { command: crate::SecretsCommands::List }
        })
    ));

    let cli = crate::Cli::try_parse_from(["ee", "do", "secrets", "delete", "api-key"]).unwrap();

    assert!(matches!(
        cli.command,
        Some(crate::Commands::Do {
            command: crate::DoCommands::Secrets { command: crate::SecretsCommands::Delete { .. } }
        })
    ));

    let cli = crate::Cli::try_parse_from(["ee", "do", "secrets", "status"]).unwrap();

    assert!(matches!(
        cli.command,
        Some(crate::Commands::Do {
            command: crate::DoCommands::Secrets { command: crate::SecretsCommands::Status }
        })
    ));
}

#[test]
fn legacy_config_setup_is_hidden() {
    let mut cmd = crate::Cli::command();
    let do_cmd = cmd.find_subcommand_mut("do").expect("do command");
    let config = do_cmd.find_subcommand_mut("config").expect("config command");
    let help = config.render_long_help().to_string();
    assert!(
        !help.lines().any(|line| line.trim_start().starts_with("setup")),
        "hidden setup must not render in `ee do config --help`: {help}"
    );
}
