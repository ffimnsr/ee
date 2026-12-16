use clap::{CommandFactory, Parser};

#[test]
fn canonical_top_level_trust_surface_parses() {
    let cli = crate::Cli::try_parse_from(["ee", "trust"]).unwrap();
    assert!(matches!(cli.command, Some(crate::Commands::Trust { command: None, json: false })));

    let cli = crate::Cli::try_parse_from(["ee", "trust", "--json"]).unwrap();
    assert!(matches!(cli.command, Some(crate::Commands::Trust { command: None, json: true })));

    let cli = crate::Cli::try_parse_from(["ee", "trust", "status"]).unwrap();
    assert!(matches!(
        cli.command,
        Some(crate::Commands::Trust {
            command: Some(crate::args::TrustCommands::Status),
            json: false
        })
    ));
}

#[test]
fn clap_tree_places_trust_at_top_level_and_completions_include_it() {
    let mut cmd = crate::Cli::command();
    let trust = cmd.find_subcommand("trust").expect("root trust command");
    let names = trust.get_subcommands().map(|c| c.get_name()).collect::<Vec<_>>();
    assert_eq!(names, ["status", "workspace", "terminal"]);
    assert!(cmd.find_subcommand("do").is_none(), "do is removed from the root");
    let agent = cmd.find_subcommand("agent").expect("agent command");
    assert!(agent.find_subcommand("trust").is_none(), "trust left the agent tree");

    let mut completions = Vec::new();
    clap_complete::generate(clap_complete::Shell::Bash, &mut cmd, "ee", &mut completions);
    let completions = String::from_utf8(completions).expect("utf-8 completions");
    assert!(completions.contains("trust"), "completions regenerate from the clap tree");
    assert!(completions.contains("workspace"), "trust completions include workspace");
    assert!(completions.contains("terminal"), "trust completions include terminal");
}

#[test]
fn trust_workspace_and_terminal_subcommands_parse() {
    let cli = crate::Cli::try_parse_from(["ee", "trust", "workspace", "grant"]).unwrap();
    assert!(matches!(
        cli.command,
        Some(crate::Commands::Trust {
            command: Some(crate::args::TrustCommands::Workspace {
                command: crate::WorkspaceTrustCommands::Grant
            }),
            json: false
        })
    ));

    let cli = crate::Cli::try_parse_from(["ee", "trust", "workspace", "revoke"]).unwrap();
    assert!(matches!(
        cli.command,
        Some(crate::Commands::Trust {
            command: Some(crate::args::TrustCommands::Workspace {
                command: crate::WorkspaceTrustCommands::Revoke
            }),
            json: false
        })
    ));

    let cli = crate::Cli::try_parse_from(["ee", "trust", "workspace", "status"]).unwrap();
    assert!(matches!(
        cli.command,
        Some(crate::Commands::Trust {
            command: Some(crate::args::TrustCommands::Workspace {
                command: crate::WorkspaceTrustCommands::Status
            }),
            json: false
        })
    ));

    let cli = crate::Cli::try_parse_from(["ee", "trust", "terminal", "grant"]).unwrap();
    assert!(matches!(
        cli.command,
        Some(crate::Commands::Trust {
            command: Some(crate::args::TrustCommands::Terminal {
                command: crate::args::TerminalTrustCommands::Grant { unrestricted: false }
            }),
            json: false
        })
    ));

    let cli =
        crate::Cli::try_parse_from(["ee", "trust", "terminal", "grant", "--unrestricted"]).unwrap();
    assert!(matches!(
        cli.command,
        Some(crate::Commands::Trust {
            command: Some(crate::args::TrustCommands::Terminal {
                command: crate::args::TerminalTrustCommands::Grant { unrestricted: true }
            }),
            json: false
        })
    ));

    let cli = crate::Cli::try_parse_from(["ee", "trust", "terminal", "revoke"]).unwrap();
    assert!(matches!(
        cli.command,
        Some(crate::Commands::Trust {
            command: Some(crate::args::TrustCommands::Terminal {
                command: crate::args::TerminalTrustCommands::Revoke
            }),
            json: false
        })
    ));

    let cli = crate::Cli::try_parse_from(["ee", "trust", "terminal", "status"]).unwrap();
    assert!(matches!(
        cli.command,
        Some(crate::Commands::Trust {
            command: Some(crate::args::TrustCommands::Terminal {
                command: crate::args::TerminalTrustCommands::Status
            }),
            json: false
        })
    ));
}

#[test]
fn trust_json_positions_parse() {
    let cli = crate::Cli::try_parse_from(["ee", "trust", "workspace", "status", "--json"]).unwrap();
    assert!(matches!(
        cli.command,
        Some(crate::Commands::Trust {
            json: true,
            command: Some(crate::args::TrustCommands::Workspace {
                command: crate::WorkspaceTrustCommands::Status
            })
        })
    ));

    let cli = crate::Cli::try_parse_from(["ee", "trust", "--json", "workspace", "status"]).unwrap();
    assert!(matches!(
        cli.command,
        Some(crate::Commands::Trust {
            json: true,
            command: Some(crate::args::TrustCommands::Workspace {
                command: crate::WorkspaceTrustCommands::Status
            })
        })
    ));

    let cli = crate::Cli::try_parse_from(["ee", "trust", "terminal", "status", "--json"]).unwrap();
    assert!(matches!(
        cli.command,
        Some(crate::Commands::Trust {
            json: true,
            command: Some(crate::args::TrustCommands::Terminal {
                command: crate::args::TerminalTrustCommands::Status
            })
        })
    ));

    let cli = crate::Cli::try_parse_from(["ee", "trust", "status", "--json"]).unwrap();
    assert!(matches!(
        cli.command,
        Some(crate::Commands::Trust {
            json: true,
            command: Some(crate::args::TrustCommands::Status)
        })
    ));
}

#[test]
fn removed_trust_mcp_tree_fails_to_parse() {
    for argv in [
        vec!["ee", "trust", "mcp", "status"],
        vec!["ee", "trust", "mcp", "tools", "--server", "atlas"],
        vec!["ee", "trust", "mcp", "grant", "--server", "ee"],
        vec!["ee", "trust", "mcp", "revoke", "--server", "ee"],
    ] {
        assert!(
            crate::Cli::try_parse_from(argv.clone()).is_err(),
            "removed trust mcp tree must fail: {argv:?}"
        );
    }
    assert!(
        crate::Cli::try_parse_from(["ee", "do", "trust", "status"]).is_ok(),
        "removed do tree parses as file args, not a subcommand"
    );
}
