use clap::Parser;

#[test]
fn canonical_top_level_editor_surface_parses() {
    let cli = crate::Cli::try_parse_from(["ee", "doctor"]).unwrap();
    assert!(matches!(
        cli.command,
        Some(crate::Commands::Doctor(crate::DoctorArgs { json: false }))
    ));

    let cli = crate::Cli::try_parse_from(["ee", "doctor", "--json"]).unwrap();
    assert!(matches!(cli.command, Some(crate::Commands::Doctor(crate::DoctorArgs { json: true }))));

    let cli = crate::Cli::try_parse_from(["ee", "completions", "bash"]).unwrap();
    assert!(matches!(
        cli.command,
        Some(crate::Commands::Completions { shell: clap_complete::Shell::Bash, install: false })
    ));

    let cli = crate::Cli::try_parse_from(["ee", "completions", "zsh", "--install"]).unwrap();
    assert!(matches!(
        cli.command,
        Some(crate::Commands::Completions { shell: clap_complete::Shell::Zsh, install: true })
    ));
}

#[test]
fn config_commands_parse_scopes_and_subcommands() {
    let cli = crate::Cli::try_parse_from(["ee", "config", "init"]).unwrap();
    assert!(matches!(
        cli.command,
        Some(crate::Commands::Config {
            command: crate::ConfigCommands::Init { global: false, local: false }
        })
    ));

    let cli = crate::Cli::try_parse_from(["ee", "config", "init", "--local"]).unwrap();
    assert!(matches!(
        cli.command,
        Some(crate::Commands::Config {
            command: crate::ConfigCommands::Init { global: false, local: true }
        })
    ));

    let cli = crate::Cli::try_parse_from(["ee", "config", "init", "--global"]).unwrap();
    assert!(matches!(
        cli.command,
        Some(crate::Commands::Config {
            command: crate::ConfigCommands::Init { global: true, local: false }
        })
    ));

    let cli = crate::Cli::try_parse_from(["ee", "config", "init", "--user"]).unwrap();
    assert!(matches!(
        cli.command,
        Some(crate::Commands::Config {
            command: crate::ConfigCommands::Init { global: true, local: false }
        })
    ));

    let cli = crate::Cli::try_parse_from(["ee", "config", "show"]).unwrap();
    assert!(matches!(
        cli.command,
        Some(crate::Commands::Config { command: crate::ConfigCommands::Show { json: false } })
    ));

    let cli = crate::Cli::try_parse_from(["ee", "config", "show", "--json"]).unwrap();
    assert!(matches!(
        cli.command,
        Some(crate::Commands::Config { command: crate::ConfigCommands::Show { json: true } })
    ));

    let cli = crate::Cli::try_parse_from(["ee", "config", "get", "wrap_lines"]).unwrap();
    assert!(matches!(
        cli.command,
        Some(crate::Commands::Config {
            command: crate::ConfigCommands::Get {
                user: false,
                local: false,
                ref key
            }
        }) if key == "wrap_lines"
    ));

    let cli = crate::Cli::try_parse_from(["ee", "config", "get", "--user", "wrap_lines"]).unwrap();
    assert!(matches!(
        cli.command,
        Some(crate::Commands::Config {
            command: crate::ConfigCommands::Get { user: true, local: false, .. }
        })
    ));

    let cli =
        crate::Cli::try_parse_from(["ee", "config", "get", "--global", "wrap_lines"]).unwrap();
    assert!(matches!(
        cli.command,
        Some(crate::Commands::Config {
            command: crate::ConfigCommands::Get { user: true, local: false, .. }
        })
    ));

    let cli = crate::Cli::try_parse_from(["ee", "config", "get", "--local", "wrap_lines"]).unwrap();
    assert!(matches!(
        cli.command,
        Some(crate::Commands::Config {
            command: crate::ConfigCommands::Get { user: false, local: true, .. }
        })
    ));

    assert!(
        crate::Cli::try_parse_from(["ee", "config", "get", "--user", "--local", "wrap_lines"])
            .is_err(),
        "--user and --local are mutually exclusive"
    );

    let cli = crate::Cli::try_parse_from(["ee", "config", "set", "wrap_lines", "true"]).unwrap();
    assert!(matches!(
        cli.command,
        Some(crate::Commands::Config {
            command: crate::ConfigCommands::Set {
                user: false,
                local: false,
                ref key,
                ref value
            }
        }) if key == "wrap_lines" && value == "true"
    ));

    let cli = crate::Cli::try_parse_from(["ee", "config", "set", "--user", "wrap_lines", "true"])
        .unwrap();
    assert!(matches!(
        cli.command,
        Some(crate::Commands::Config {
            command: crate::ConfigCommands::Set { user: true, local: false, .. }
        })
    ));

    let cli = crate::Cli::try_parse_from(["ee", "config", "set", "--global", "wrap_lines", "true"])
        .unwrap();
    assert!(matches!(
        cli.command,
        Some(crate::Commands::Config {
            command: crate::ConfigCommands::Set { user: true, local: false, .. }
        })
    ));

    let cli = crate::Cli::try_parse_from([
        "ee",
        "config",
        "set",
        "--local",
        "lsp.servers.rust.command",
        "rust-analyzer",
    ])
    .unwrap();
    assert!(matches!(
        cli.command,
        Some(crate::Commands::Config {
            command: crate::ConfigCommands::Set { user: false, local: true, .. }
        })
    ));

    assert!(
        crate::Cli::try_parse_from([
            "ee",
            "config",
            "set",
            "--user",
            "--local",
            "wrap_lines",
            "true",
        ])
        .is_err(),
        "--user and --local are mutually exclusive"
    );

    let cli = crate::Cli::try_parse_from(["ee", "config", "validate"]).unwrap();
    assert!(matches!(
        cli.command,
        Some(crate::Commands::Config { command: crate::ConfigCommands::Validate { config: None } })
    ));

    let cli =
        crate::Cli::try_parse_from(["ee", "config", "validate", "--config", "custom.ee.toml"])
            .unwrap();
    assert!(matches!(
        cli.command,
        Some(crate::Commands::Config {
            command: crate::ConfigCommands::Validate { config: Some(ref path) }
        }) if path == std::path::Path::new("custom.ee.toml")
    ));

    let cli = crate::Cli::try_parse_from(["ee", "config", "schema", "generate"]).unwrap();
    assert!(matches!(
        cli.command,
        Some(crate::Commands::Config {
            command: crate::ConfigCommands::Schema {
                command: crate::args::SchemaCommands::Generate { .. }
            }
        })
    ));

    let cli = crate::Cli::try_parse_from([
        "ee",
        "config",
        "schema",
        "generate",
        "--output",
        "custom.schema.json",
    ])
    .unwrap();
    assert!(matches!(
        cli.command,
        Some(crate::Commands::Config {
            command: crate::ConfigCommands::Schema {
                command: crate::args::SchemaCommands::Generate { ref output }
            }
        }) if output == std::path::Path::new("custom.schema.json")
    ));

    let cli = crate::Cli::try_parse_from(["ee", "config", "schema", "check"]).unwrap();
    assert!(matches!(
        cli.command,
        Some(crate::Commands::Config {
            command: crate::ConfigCommands::Schema {
                command: crate::args::SchemaCommands::Check { .. }
            }
        })
    ));

    let cli = crate::Cli::try_parse_from([
        "ee",
        "config",
        "schema",
        "check",
        "--schema",
        "custom.schema.json",
    ])
    .unwrap();
    assert!(matches!(
        cli.command,
        Some(crate::Commands::Config {
            command: crate::ConfigCommands::Schema {
                command: crate::args::SchemaCommands::Check { ref schema }
            }
        }) if schema == std::path::Path::new("custom.schema.json")
    ));
}

#[test]
fn plugins_runtime_file_and_secrets_commands_parse() {
    for alias in ["list", "ls"] {
        let cli = crate::Cli::try_parse_from(["ee", "plugins", alias]).unwrap();
        assert!(matches!(
            cli.command,
            Some(crate::Commands::Plugins { command: crate::PluginCommands::List })
        ));
    }

    let cli = crate::Cli::try_parse_from(["ee", "plugins", "validate", "plugins/demo"]).unwrap();
    assert!(matches!(
        cli.command,
        Some(crate::Commands::Plugins {
            command: crate::PluginCommands::Validate { path: Some(path) }
        }) if path == std::path::Path::new("plugins/demo")
    ));

    let cli = crate::Cli::try_parse_from(["ee", "plugins", "schema"]).unwrap();
    assert!(matches!(
        cli.command,
        Some(crate::Commands::Plugins { command: crate::PluginCommands::Schema { .. } })
    ));

    for alias in ["languages", "list", "ls"] {
        let cli = crate::Cli::try_parse_from(["ee", "runtime", alias]).unwrap();
        assert!(matches!(
            cli.command,
            Some(crate::Commands::Runtime {
                command: Some(crate::RuntimeCommands::Languages { dir: None, file: None }),
                ..
            })
        ));
    }

    let cli =
        crate::Cli::try_parse_from(["ee", "runtime", "languages", "--dir", "sample"]).unwrap();
    assert!(matches!(
        cli.command,
        Some(crate::Commands::Runtime {
            command: Some(crate::RuntimeCommands::Languages { ref dir, file: None }),
            ..
        }) if dir.as_deref() == Some(std::path::Path::new("sample"))
    ));

    let cli =
        crate::Cli::try_parse_from(["ee", "runtime", "languages", "--file", "sample.rs"]).unwrap();
    assert!(matches!(
        cli.command,
        Some(crate::Commands::Runtime {
            command: Some(crate::RuntimeCommands::Languages { dir: None, ref file }),
            ..
        }) if file.as_deref() == Some(std::path::Path::new("sample.rs"))
    ));

    assert!(
        crate::Cli::try_parse_from([
            "ee",
            "runtime",
            "languages",
            "--dir",
            "sample",
            "--file",
            "sample.rs",
        ])
        .is_err(),
        "--dir and --file are mutually exclusive"
    );

    let cli =
        crate::Cli::try_parse_from(["ee", "runtime", "--file", "parent.rs", "languages"]).unwrap();
    assert!(matches!(
        cli.command,
        Some(crate::Commands::Runtime {
            file: Some(ref parent),
            command: Some(crate::RuntimeCommands::Languages { dir: None, file: None }),
            ..
        }) if parent == std::path::Path::new("parent.rs")
    ));

    let cli = crate::Cli::try_parse_from([
        "ee",
        "runtime",
        "--file",
        "sample.rs",
        "--language",
        "rust",
        "--injection-language",
        "html",
    ])
    .unwrap();

    assert!(matches!(
        cli.command,
        Some(crate::Commands::Runtime {
            file: Some(ref file),
            language: Some(ref language),
            injection_language: Some(ref injection),
            command: None,
        }) if file == std::path::Path::new("sample.rs")
            && language == "rust"
            && injection == "html"
    ));

    let cli = crate::Cli::try_parse_from([
        "ee",
        "runtime",
        "fetch",
        "--all",
        "--source-root",
        "target/runtime-sources",
    ])
    .unwrap();
    assert!(matches!(
        cli.command,
        Some(crate::Commands::Runtime {
            command: Some(crate::RuntimeCommands::Fetch {
                all: true,
                ref languages,
                ref positional_languages,
                trust_workspace: false,
                ..
            }),
            ..
        }) if languages.is_empty() && positional_languages.is_empty()
    ));

    let cli = crate::Cli::try_parse_from(["ee", "runtime", "fetch", "rust", "python"]).unwrap();
    assert!(matches!(
        cli.command,
        Some(crate::Commands::Runtime {
            command: Some(crate::RuntimeCommands::Fetch {
                all: false,
                ref languages,
                ref positional_languages,
                ..
            }),
            ..
        }) if languages.is_empty() && positional_languages == &["rust", "python"]
    ));

    let cli = crate::Cli::try_parse_from([
        "ee",
        "runtime",
        "fetch",
        "--language",
        "rust",
        "--language",
        "python",
    ])
    .unwrap();
    assert!(matches!(
        cli.command,
        Some(crate::Commands::Runtime {
            command: Some(crate::RuntimeCommands::Fetch {
                ref languages,
                ref positional_languages,
                ..
            }),
            ..
        }) if languages == &["rust", "python"] && positional_languages.is_empty()
    ));

    let cli =
        crate::Cli::try_parse_from(["ee", "runtime", "fetch", "rust", "--language", "python"])
            .unwrap();
    assert!(matches!(
        cli.command,
        Some(crate::Commands::Runtime {
            command: Some(crate::RuntimeCommands::Fetch {
                ref languages,
                ref positional_languages,
                ..
            }),
            ..
        }) if languages == &["python"] && positional_languages == &["rust"]
    ));

    assert!(
        crate::Cli::try_parse_from(["ee", "runtime", "fetch", "--all", "rust"]).is_err(),
        "--all cannot be combined with positional languages"
    );
    assert!(
        crate::Cli::try_parse_from(["ee", "runtime", "fetch", "--all", "--language", "rust"])
            .is_err(),
        "--all cannot be combined with --language"
    );

    let cli = crate::Cli::try_parse_from([
        "ee",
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
        Some(crate::Commands::Runtime {
            command: Some(crate::RuntimeCommands::Build {
                skip_load: true,
                trust_workspace: false,
                ref languages,
                ref positional_languages,
                ..
            }),
            ..
        }) if languages == &["rust"] && positional_languages.is_empty()
    ));

    let cli = crate::Cli::try_parse_from([
        "ee",
        "runtime",
        "build",
        "rust",
        "--language",
        "python",
        "--trust-workspace",
    ])
    .unwrap();
    assert!(matches!(
        cli.command,
        Some(crate::Commands::Runtime {
            command: Some(crate::RuntimeCommands::Build {
                trust_workspace: true,
                ref languages,
                ref positional_languages,
                ..
            }),
            ..
        }) if languages == &["python"] && positional_languages == &["rust"]
    ));

    assert!(
        crate::Cli::try_parse_from(["ee", "runtime", "build", "--all", "rust"]).is_err(),
        "--all cannot be combined with positional languages"
    );
    assert!(
        crate::Cli::try_parse_from(["ee", "runtime", "build", "--all", "--language", "rust"])
            .is_err(),
        "--all cannot be combined with --language"
    );

    let cli = crate::Cli::try_parse_from([
        "ee",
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
        Some(crate::Commands::Runtime {
            command: Some(crate::RuntimeCommands::Install {
                all: false,
                force: true,
                ref languages,
                ..
            }),
            ..
        }) if languages == &["python"]
    ));

    let cli = crate::Cli::try_parse_from(["ee", "runtime", "install", "--all"]).unwrap();
    assert!(matches!(
        cli.command,
        Some(crate::Commands::Runtime {
            command: Some(crate::RuntimeCommands::Install { all: true, .. }),
            ..
        })
    ));

    let cli = crate::Cli::try_parse_from(["ee", "file", "line-check", "sample.txt"]).unwrap();
    assert!(matches!(
        cli.command,
        Some(crate::Commands::File { command: crate::FileCommands::LineCheck { .. } })
    ));

    let cli = crate::Cli::try_parse_from(["ee", "file", "head", "-n", "3", "sample.txt"]).unwrap();
    assert!(matches!(
        cli.command,
        Some(crate::Commands::File { command: crate::FileCommands::Head { lines: 3, .. } })
    ));

    let cli = crate::Cli::try_parse_from(["ee", "file", "tail", "sample.txt"]).unwrap();
    assert!(matches!(
        cli.command,
        Some(crate::Commands::File { command: crate::FileCommands::Tail { lines: 10, .. } })
    ));

    let cli = crate::Cli::try_parse_from(["ee", "secrets", "set", "api-key", "--stdin"]).unwrap();
    assert!(matches!(
        cli.command,
        Some(crate::Commands::Secrets { command: crate::SecretsCommands::Set { stdin: true, .. } })
    ));

    let cli = crate::Cli::try_parse_from(["ee", "secrets", "get", "api-key", "--force"]).unwrap();
    assert!(matches!(
        cli.command,
        Some(crate::Commands::Secrets { command: crate::SecretsCommands::Get { force: true, .. } })
    ));

    for alias in ["list", "ls"] {
        let cli = crate::Cli::try_parse_from(["ee", "secrets", alias]).unwrap();
        assert!(matches!(
            cli.command,
            Some(crate::Commands::Secrets { command: crate::SecretsCommands::List })
        ));
    }

    for alias in ["rm", "delete"] {
        let cli = crate::Cli::try_parse_from(["ee", "secrets", alias, "api-key"]).unwrap();
        assert!(matches!(
            cli.command,
            Some(crate::Commands::Secrets { command: crate::SecretsCommands::Rm { .. } })
        ));
    }

    let cli = crate::Cli::try_parse_from(["ee", "secrets", "reset"]).unwrap();
    assert!(matches!(
        cli.command,
        Some(crate::Commands::Secrets { command: crate::SecretsCommands::Reset })
    ));

    let cli = crate::Cli::try_parse_from(["ee", "secrets", "status"]).unwrap();
    assert!(matches!(
        cli.command,
        Some(crate::Commands::Secrets { command: crate::SecretsCommands::Status })
    ));
}

#[test]
fn removed_editor_subcommands_parse_as_files_or_fail() {
    let cli = crate::Cli::try_parse_from(["ee", "do", "config", "show"]).unwrap();
    assert!(cli.command.is_none());
    assert_eq!(
        cli.files,
        ["do", "config", "show"].map(std::path::PathBuf::from),
        "removed `do` parses as file args, not a subcommand"
    );

    let cli = crate::Cli::try_parse_from(["ee", "language", "list"]).unwrap();
    assert!(cli.command.is_none());
    assert_eq!(
        cli.files,
        ["language", "list"].map(std::path::PathBuf::from),
        "removed `language list` parses as file args"
    );

    for argv in [
        vec!["ee", "config", "setup"],
        vec!["ee", "config", "setup", "agent"],
        vec!["ee", "config", "setup", "mcp"],
    ] {
        assert!(
            crate::Cli::try_parse_from(argv.clone()).is_err(),
            "removed config setup must fail to parse: {argv:?}"
        );
    }
}

#[test]
fn config_schema_and_validate_are_under_config_not_root() {
    let cli = crate::Cli::try_parse_from(["ee", "validate"]).unwrap();
    assert!(cli.command.is_none(), "validate is no longer a root command");
    assert_eq!(cli.files, [std::path::PathBuf::from("validate")]);

    let cli = crate::Cli::try_parse_from(["ee", "schema", "generate"]).unwrap();
    assert!(cli.command.is_none(), "schema is no longer a root command");
    assert_eq!(cli.files, ["schema", "generate"].map(std::path::PathBuf::from));
}
